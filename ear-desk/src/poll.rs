//! Reads the player and the data folder on a background thread, so painting
//! never waits on either. The window is woken only when something it draws
//! has changed; an idle desk draws no frames.

use crate::data::{
    current_paragraph, load_doc, notice_title, scan_library_with, session_doc, snapshot, Library, ReaderDoc,
    SidecarCache, Snapshot,
};
use ear::session::{self, Manifest, State};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Where the active item stands, as the desk shows it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Nothing,
    Preparing,
    Playing,
    Paused,
    Ended,
}

/// What `phase` decides from.
pub struct PhaseIn {
    pub has_active: bool,
    pub mpv_up: bool,
    pub pos: i64,
    pub paused: bool,
    pub was: Phase,
    pub was_last_para: bool,
    pub fresh: bool,
}

pub fn phase(i: &PhaseIn) -> Phase {
    use Phase::*;
    if !i.has_active {
        return if i.was == Ended { Ended } else { Nothing };
    }
    if i.mpv_up && i.pos >= 0 {
        return if i.paused { Paused } else { Playing };
    }
    if matches!(i.was, Playing | Paused) && i.was_last_para {
        Ended
    } else if i.fresh {
        Preparing
    } else if i.was == Ended {
        Ended
    } else {
        Nothing
    }
}

/// Whether an active item with nothing loaded yet is still getting ready:
/// its session was made moments ago, or a listen the desk started is under
/// way. A shelf item has its audio already, and an item seen to the end stays
/// ended.
pub fn fresh(made_recently: bool, listen_in_flight: bool, is_session: bool, same_item: bool, was: Phase) -> bool {
    (made_recently || (listen_in_flight && is_session)) && !(same_item && was == Phase::Ended)
}

/// "Set aside Title. It is under Continue." when the item that was loaded
/// no longer is and a place in it was saved just now: one that `prev` did
/// not have. A place saved long ago says nothing about this change.
pub fn set_aside(prev: &World, cur: &World) -> Option<String> {
    let old = prev.doc.as_ref()?;
    if cur.doc.as_ref().is_some_and(|d| d.key == old.key) {
        return None;
    }
    let place = |st: &State| {
        if old.session {
            st.resume
                .iter()
                .find(|r| r.session == old.key)
                .map(|r| (r.saved_at, r.chunk_idx, r.secs.to_bits()))
        } else {
            let at = st.shelf_resume_at.get(&old.key).copied().unwrap_or(0);
            st.shelf_resume.get(&old.key).map(|s| (at, 0, s.to_bits()))
        }
    };
    let now = place(&cur.snap.state)?;
    (place(&prev.snap.state) != Some(now))
        .then(|| format!("Set aside {}. It is under Continue.", notice_title(&old.title)))
}

/// "Title is on your shelf." for each render that was running and whose
/// item is now on the shelf.
pub fn renders_finished(prev: &Library, cur: &Library) -> Vec<String> {
    prev.rendering
        .iter()
        .filter(|r| !r.stalled && !cur.rendering.iter().any(|c| c.slug == r.slug))
        .filter_map(|r| cur.shelf.iter().find(|s| s.slug == r.slug))
        .map(|s| format!("{} is on your shelf.", notice_title(&s.title)))
        .collect()
}

/// How long the poller sleeps between looks.
pub fn interval(phase: Phase) -> Duration {
    match phase {
        Phase::Playing | Phase::Preparing => Duration::from_millis(250),
        _ => Duration::from_millis(1000),
    }
}

/// Everything the views draw from, as of one poll.
pub struct World {
    pub snap: Snapshot,
    pub lib: Library,
    pub doc: Option<Arc<ReaderDoc>>,
    pub current: Option<usize>,
    pub phase: Phase,
}

/// True when anything a view draws differs between two worlds.
pub fn worth_a_repaint(a: &World, b: &World) -> bool {
    let (sa, sb) = (&a.snap, &b.snap);
    // Borrowed, never copied: a document can hold a whole book.
    fn doc_key(w: &World) -> Option<&str> {
        w.doc.as_ref().map(|d| d.key.as_str())
    }
    let same_durations = match (&a.doc, &b.doc) {
        (Some(x), Some(y)) => Arc::ptr_eq(x, y) || x.durations == y.durations,
        (None, None) => true,
        _ => false,
    };
    a.phase != b.phase
        || a.current != b.current
        || doc_key(a) != doc_key(b)
        || sa.mpv_up != sb.mpv_up
        || sa.pos != sb.pos
        || sa.count != sb.count
        || sa.paused != sb.paused
        || sa.idle != sb.idle
        || sa.speed != sb.speed
        || sa.volume != sb.volume
        || sa.time_pos.floor() != sb.time_pos.floor()
        || sa.duration.floor() != sb.duration.floor()
        || a.lib != b.lib
        || !same_durations
}

/// A new item counts as fresh for this long after its session was made:
/// its first audio may still be on the way.
const FRESH_FOR_SECS: u64 = 180;
/// The library is read at most this often.
const LIBRARY_EVERY: Duration = Duration::from_secs(1);

struct Wake {
    nudged: bool,
    stop: bool,
}

struct Shared {
    world: Mutex<Arc<World>>,
    /// A listen the desk started is under way.
    listen_in_flight: AtomicBool,
    wake: Mutex<Wake>,
    cv: Condvar,
    /// Set when the frame log is on: frames and looks counted for it.
    counts: Option<Counts>,
}

/// What the frame log reports once a second.
#[derive(Default)]
struct Counts {
    frames: AtomicU64,
    /// Microseconds spent building frames.
    frame_us: AtomicU64,
}

/// A poisoned lock only means another thread panicked mid-update; the data
/// inside is still a whole value, so keep going with it.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Owns the polling thread. Dropping it tells the thread to stop; the thread
/// is not joined, so quitting never waits on a slow player.
pub struct Poller {
    shared: Arc<Shared>,
}

impl Poller {
    /// Takes a first look at once (so the first frame has data), then keeps
    /// looking on a thread of its own.
    /// With `framelog`, the thread also prints once a second how many
    /// frames were built and how many looks it took in that second.
    pub fn spawn(base: PathBuf, ctx: egui::Context, framelog: bool) -> Poller {
        let mut looker = Looker::new(base);
        let first = looker.look(&World::empty(), false);
        let shared = Arc::new(Shared {
            world: Mutex::new(Arc::new(first)),
            listen_in_flight: AtomicBool::new(false),
            wake: Mutex::new(Wake { nudged: false, stop: false }),
            cv: Condvar::new(),
            counts: framelog.then(Counts::default),
        });
        let theirs = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("ear-desk-poller".into())
            .spawn(move || run(theirs, looker, ctx));
        if let Err(e) = spawned {
            eprintln!("ear: could not start the poller thread: {e}");
        }
        Poller { shared }
    }

    /// The latest world. Cheap: one lock and one reference count.
    pub fn world(&self) -> Arc<World> {
        Arc::clone(&lock(&self.shared.world))
    }

    /// Tells the poller a listen the desk started is under way (or is over),
    /// so an active session with nothing loaded yet reads as getting ready.
    pub fn set_listen_in_flight(&self, on: bool) {
        self.shared.listen_in_flight.store(on, Ordering::Relaxed);
    }

    /// Counts one frame for the frame log; does nothing when it is off.
    pub fn count_frame(&self, took: Duration) {
        if let Some(c) = &self.shared.counts {
            c.frames.fetch_add(1, Ordering::Relaxed);
            c.frame_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
        }
    }

    /// Look again now instead of at the next tick. Call after any action so
    /// the window reacts at once.
    pub fn nudge(&self) {
        lock(&self.shared.wake).nudged = true;
        self.shared.cv.notify_one();
    }
}

impl Drop for Poller {
    fn drop(&mut self) {
        lock(&self.shared.wake).stop = true;
        self.shared.cv.notify_one();
    }
}

fn run(shared: Arc<Shared>, mut looker: Looker, ctx: egui::Context) {
    // For the frame log: when this second began, its looks, their time, and
    // how many of them woke the window.
    let mut second = Instant::now();
    let (mut looks, mut look_us, mut woke) = (0u64, 0u128, 0u64);
    loop {
        if let Some(c) = &shared.counts {
            if second.elapsed() >= Duration::from_secs(1) {
                let frames = c.frames.swap(0, Ordering::Relaxed);
                let frame_us = c.frame_us.swap(0, Ordering::Relaxed);
                eprintln!(
                    "per second: {frames} frames ({:.1} ms), {looks} looks ({:.1} ms), {woke} wakes",
                    frame_us as f64 / 1000.0,
                    look_us as f64 / 1000.0,
                );
                second = Instant::now();
                (looks, look_us, woke) = (0, 0, 0);
            }
        }
        let prev = Arc::clone(&lock(&shared.world));
        let deadline = looker.next_look(prev.phase);
        {
            let mut wake = lock(&shared.wake);
            while !wake.nudged && !wake.stop {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                wake = shared
                    .cv
                    .wait_timeout(wake, deadline - now)
                    .map(|(g, _)| g)
                    .unwrap_or_else(|e| e.into_inner().0);
            }
            if wake.stop {
                return;
            }
            if wake.nudged {
                wake.nudged = false;
                looker.library_due = true;
            }
        }
        let started = Instant::now();
        let next = looker.look(&prev, shared.listen_in_flight.load(Ordering::Relaxed));
        let repaint = worth_a_repaint(&prev, &next);
        *lock(&shared.world) = Arc::new(next);
        looks += 1;
        look_us += started.elapsed().as_micros();
        if repaint {
            woke += 1;
            ctx.request_repaint();
        }
    }
}

impl World {
    fn empty() -> World {
        World {
            snap: Snapshot::player_down(Default::default()),
            lib: Library::default(),
            doc: None,
            current: None,
            phase: Phase::Nothing,
        }
    }
}

/// The poller thread's own memory between looks.
struct Looker {
    base: PathBuf,
    last_library: Option<Instant>,
    /// A nudge asked for the library as soon as the once a second limit allows.
    library_due: bool,
    sidecars: SidecarCache,
    /// The active session's manifest, kept so its durations can be reread
    /// without reading the whole manifest again.
    manifest: Option<Manifest>,
}

impl Looker {
    fn new(base: PathBuf) -> Looker {
        Looker {
            base,
            last_library: None,
            library_due: false,
            sidecars: SidecarCache::default(),
            manifest: None,
        }
    }

    /// When to look next: the phase's interval, or sooner when a nudged
    /// library scan becomes allowed.
    fn next_look(&self, phase: Phase) -> Instant {
        let tick = Instant::now() + interval(phase);
        match (self.library_due, self.last_library) {
            (true, Some(at)) => tick.min(at + LIBRARY_EVERY),
            _ => tick,
        }
    }

    fn look(&mut self, prev: &World, listen_in_flight: bool) -> World {
        let base = self.base.clone();
        let snap = snapshot(&base);
        let lib = match self.last_library {
            Some(at) if at.elapsed() < LIBRARY_EVERY => prev.lib.clone(),
            _ => {
                self.last_library = Some(Instant::now());
                self.library_due = false;
                scan_library_with(&base, &mut self.sidecars)
            }
        };

        let st = &snap.state;
        let key = st.active_session.clone().or_else(|| st.active_shelf.clone());
        let same_item = key.is_some() && prev.doc.as_ref().map(|d| &d.key) == key.as_ref();
        let mut doc = match &key {
            None => None,
            Some(_) if same_item => prev.doc.clone(),
            Some(_) => self.load(&base, &snap),
        };
        if key.is_none() || st.active_session.is_none() {
            self.manifest = None;
        }

        let current = doc.as_ref().and_then(|d| current_paragraph(&snap, d));
        // `was` and `was_last_para` speak about the item that is active now:
        // when another item takes over, the old one's ending says nothing.
        let (was, was_last_para) = if same_item || key.is_none() {
            (prev.phase, was_on_last_para(prev))
        } else {
            (Phase::Nothing, false)
        };
        let made_recently = self.manifest.as_ref().is_some_and(|m| {
            now_secs().saturating_sub(m.created_at) < FRESH_FOR_SECS
        });
        let is_session = st.active_session.is_some();
        let fresh = fresh(made_recently, listen_in_flight, is_session, same_item, was);
        let phase = phase(&PhaseIn {
            has_active: key.is_some(),
            mpv_up: snap.mpv_up,
            pos: snap.pos,
            paused: snap.paused,
            was,
            was_last_para,
            fresh,
        });

        // A session's paragraph lengths fill in as its audio is made.
        if same_item && matches!(phase, Phase::Preparing | Phase::Playing) {
            if let (Some(d), Some(m)) = (&doc, &self.manifest) {
                let durations = session::load_durations(&base, m);
                if durations != d.durations {
                    let mut fresher = ReaderDoc::clone(d);
                    fresher.durations = durations;
                    doc = Some(Arc::new(fresher));
                }
            }
        }

        World { snap, lib, doc, current, phase }
    }

    /// Loads the active item's document; for a session, keeps its manifest.
    fn load(&mut self, base: &Path, snap: &Snapshot) -> Option<Arc<ReaderDoc>> {
        self.manifest = None;
        if let Some(id) = &snap.state.active_session {
            let m = session::load_manifest(base, id).ok()?;
            let doc = session_doc(base, &m);
            self.manifest = Some(m);
            return Some(Arc::new(doc));
        }
        load_doc(base, &snap.state).map(Arc::new)
    }
}

/// Was the previous look on the item's last paragraph? For an item with no
/// paragraph text: was its time within 2 seconds of its end?
fn was_on_last_para(prev: &World) -> bool {
    match &prev.doc {
        Some(d) if !d.texts.is_empty() => prev.current == Some(d.texts.len() - 1),
        _ => prev.snap.duration > 0.0 && prev.snap.time_pos >= prev.snap.duration - 2.0,
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn i(has_active: bool, mpv_up: bool, pos: i64, paused: bool, was: Phase, last: bool, fresh: bool) -> PhaseIn {
        PhaseIn { has_active, mpv_up, pos, paused, was, was_last_para: last, fresh }
    }

    #[test]
    fn phase_table() {
        use Phase::*;
        assert_eq!(phase(&i(false, true, -1, false, Nothing, false, false)), Nothing);
        assert_eq!(phase(&i(true, true, 3, false, Nothing, false, false)), Playing);
        assert_eq!(phase(&i(true, true, 3, true, Playing, false, false)), Paused);
        // a new item whose first audio is not ready yet
        assert_eq!(phase(&i(true, true, -1, false, Nothing, false, true)), Preparing);
        // played to the end
        assert_eq!(phase(&i(true, true, -1, false, Playing, true, false)), Ended);
        assert_eq!(phase(&i(false, true, -1, false, Ended, false, false)), Ended);
        // playback caught up with synthesis mid-document: not the end
        assert_eq!(phase(&i(true, true, -1, false, Playing, false, true)), Preparing);
        // state names an item from a previous run and the player holds nothing
        assert_eq!(phase(&i(true, true, -1, false, Nothing, false, false)), Nothing);
        // mpv not running at all, or it died mid-item
        assert_eq!(phase(&i(true, false, -1, false, Nothing, false, false)), Nothing);
        assert_eq!(phase(&i(true, false, -1, false, Playing, false, false)), Nothing);
    }

    fn doc(key: &str, title: &str, session: bool) -> Arc<ReaderDoc> {
        Arc::new(ReaderDoc {
            key: key.into(), title: title.into(), session,
            texts: vec!["a".to_string()].into(), times: Vec::new(), kinds: Vec::new(),
            chars: vec![1], durations: vec![None], total_secs: None, source: String::new(),
        })
    }

    fn world(doc: Option<Arc<ReaderDoc>>, phase: Phase, state: ear::session::State) -> World {
        World { snap: Snapshot::player_down(state), lib: Library::default(), doc, current: None, phase }
    }

    #[test]
    fn set_aside_only_when_a_place_was_saved() {
        use ear::session::{ResumePoint, State};
        let old = world(Some(doc("s1", "deep_dive", true)), Phase::Playing, State::default());
        let mut saved = State::default();
        saved.resume.push(ResumePoint {
            session: "s1".into(), chunk_idx: 4, secs: 2.0, title: "deep_dive".into(), saved_at: 1,
        });
        let new = world(Some(doc("s2", "other", true)), Phase::Preparing, saved.clone());
        assert_eq!(set_aside(&old, &new).as_deref(), Some("Set aside deep dive. It is under Continue."));

        let unsaved = world(Some(doc("s2", "other", true)), Phase::Preparing, State::default());
        assert_eq!(set_aside(&old, &unsaved), None, "no saved position, nothing to say");

        let same = world(Some(doc("s1", "deep_dive", true)), Phase::Playing, saved.clone());
        assert_eq!(set_aside(&old, &same), None, "the same item is still loaded");

        // a place saved before this change says nothing about it
        let had = world(Some(doc("s1", "deep_dive", true)), Phase::Nothing, saved.clone());
        let new = world(Some(doc("s2", "other", true)), Phase::Preparing, saved);
        assert_eq!(set_aside(&had, &new), None, "the place was already there");

        // a shelf item keeps its place by slug
        let shelf = world(Some(doc("book", "A Book", false)), Phase::Paused, State::default());
        let mut kept = State::default();
        kept.shelf_resume.insert("book".into(), 63.0);
        let new = world(Some(doc("s3", "x", true)), Phase::Preparing, kept);
        assert_eq!(set_aside(&shelf, &new).as_deref(), Some("Set aside A Book. It is under Continue."));
    }

    #[test]
    fn a_listen_in_flight_keeps_a_session_getting_ready() {
        // made long ago, nothing loaded: Nothing, unless a listen is under way
        assert!(!fresh(false, false, true, false, Phase::Nothing));
        assert!(fresh(false, true, true, false, Phase::Nothing));
        // only a session can be waiting for audio, not a shelf item
        assert!(!fresh(false, true, false, false, Phase::Nothing));
        // an item seen to the end stays ended
        assert!(!fresh(true, true, true, true, Phase::Ended));
        assert!(fresh(true, false, true, false, Phase::Nothing));
    }

    #[test]
    fn renders_finished_once_and_not_for_stalled_renders() {
        use crate::data::{RenderJob, ShelfItem};
        let job = |slug: &str, stalled: bool| RenderJob { slug: slug.into(), title: slug.into(), done: 1, total: 2, stalled, error: None };
        let item = |slug: &str, title: &str| ShelfItem {
            slug: slug.into(), title: title.into(), resume_secs: None, has_sidecar: true,
            duration: None, created_at: 0, resume_at: 0,
        };
        let prev = Library { rendering: vec![job("a-b", false), job("dead", true)], ..Library::default() };
        let cur = Library { shelf: vec![item("a-b", "a_b"), item("dead", "Dead")], ..Library::default() };
        assert_eq!(renders_finished(&prev, &cur), vec!["a b is on your shelf.".to_string()]);
        assert!(renders_finished(&cur, &cur).is_empty(), "said once");
        let gone = Library::default();
        assert!(renders_finished(&Library { rendering: vec![job("dead", true)], ..Library::default() }, &gone).is_empty());
    }

    #[test]
    fn a_look_that_changes_nothing_drawn_is_not_worth_a_repaint() {
        // A book's worth of paragraphs, playing: the next look a quarter of
        // a second later has moved on within the same second.
        let mut book = ReaderDoc::clone(&doc("book", "Book", false));
        book.texts = (0..3900).map(|i| format!("p{i}")).collect::<Vec<_>>().into();
        book.durations = vec![Some(5.0); 3900];
        let book = Arc::new(book);
        let at = |t: f64, doc: Arc<ReaderDoc>| {
            let mut w = world(Some(doc), Phase::Playing, ear::session::State::default());
            w.snap.mpv_up = true;
            w.snap.pos = 0;
            w.snap.time_pos = t;
            w.current = Some(546);
            w
        };
        assert!(!worth_a_repaint(&at(2730.25, Arc::clone(&book)), &at(2730.5, Arc::clone(&book))));
        // The same document read again into a new copy is still the same.
        let copy = Arc::new(ReaderDoc::clone(&book));
        assert!(!worth_a_repaint(&at(2730.25, Arc::clone(&book)), &at(2730.5, copy)));
        // The time shown moves on a second: worth it.
        assert!(worth_a_repaint(&at(2730.75, Arc::clone(&book)), &at(2731.0, Arc::clone(&book))));
        // A paragraph's length filled in: worth it.
        let mut longer = ReaderDoc::clone(&book);
        longer.durations[7] = Some(6.0);
        assert!(worth_a_repaint(&at(2730.25, Arc::clone(&book)), &at(2730.5, Arc::new(longer))));
    }

    #[test]
    fn polls_fast_only_when_something_is_moving() {
        assert_eq!(interval(Phase::Playing).as_millis(), 250);
        assert_eq!(interval(Phase::Preparing).as_millis(), 250);
        assert_eq!(interval(Phase::Paused).as_millis(), 1000);
        assert_eq!(interval(Phase::Nothing).as_millis(), 1000);
    }
}
