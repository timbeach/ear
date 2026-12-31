//! Reads the player and the data folder on a background thread, so painting
//! never waits on either. The window is woken only when something it draws
//! has changed; an idle desk draws no frames.

use crate::data::{
    current_paragraph, load_doc, notice_title, scan_library_with, session_doc, snapshot, Library, ReaderDoc,
    SidecarCache, Snapshot,
};
use ear::mpv::Mpv;
use ear::session::{self, Manifest, State};
use eframe::egui;
use std::os::unix::fs::MetadataExt;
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

/// What `phase` decides from. Everything here is about the item the state
/// names as active now; when another item takes over, what was known about
/// the old one is dropped.
#[derive(Clone, Copy)]
pub struct PhaseIn {
    /// The state names an item as active.
    pub has_active: bool,
    pub mpv_up: bool,
    /// The player is running and holds no file (it is not merely between files).
    pub idle: bool,
    pub pos: i64,
    pub paused: bool,
    /// The phase of the previous look.
    pub was: Phase,
    /// The previous look's current paragraph was the last one.
    pub was_last_para: bool,
    /// A session: every paragraph has audio and the player's playlist held
    /// them all.
    pub all_loaded: bool,
    /// A shelf item: the previous look's time was within 2 seconds of its end.
    pub was_near_end: bool,
    /// A session: a synthesis job for it is known to be running (see `synthesizing`).
    pub synthesizing: bool,
}

/// Where the active item stands. It has ended when the player went idle
/// after it was heard to its end: seen on the last paragraph, or (a last
/// paragraph shorter than one look) the whole playlist was there and played
/// out, or (a shelf item) last seen within 2 seconds of its end. An active
/// item with nothing loaded is getting ready only while its audio is being
/// made; otherwise nothing is playing.
pub fn phase(i: &PhaseIn) -> Phase {
    use Phase::*;
    if !i.has_active {
        return if i.was == Ended { Ended } else { Nothing };
    }
    if i.mpv_up && i.pos >= 0 {
        return if i.paused { Paused } else { Playing };
    }
    let heard = matches!(i.was, Playing | Paused);
    let ran_out = i.was_last_para || (heard && i.all_loaded) || i.was_near_end;
    if i.mpv_up && i.idle && ran_out {
        Ended
    } else if i.was == Ended && i.mpv_up && i.idle {
        // Until the end is written down the state still names the item.
        Ended
    } else if i.synthesizing {
        Preparing
    } else {
        Nothing
    }
}

/// What is known about the making of an active session's audio.
#[derive(Clone, Copy)]
pub struct Synthesis {
    /// A listen or resume the desk started is under way.
    pub listen_in_flight: bool,
    /// Seconds since the session's recorded durations last grew, as seen
    /// by the poller; `None` when they have not grown while it watched.
    pub secs_since_growth: Option<f32>,
    /// Seconds since the session was made.
    pub age_secs: u64,
    /// Any of its paragraphs has audio.
    pub has_audio: bool,
}

/// How long after a session's durations last grew its synthesis still
/// counts as running. A paragraph can take this long to make, so without
/// it a slow paragraph would flicker between getting ready and nothing.
pub const GROWTH_GRACE_SECS: f32 = 30.0;
/// A session made this recently and with no audio yet is waiting for its
/// first paragraph.
const FIRST_AUDIO_WITHIN_SECS: u64 = 180;

/// Whether a synthesis job for the active session is known to be running.
pub fn synthesizing(s: &Synthesis) -> bool {
    s.listen_in_flight
        || s.secs_since_growth.is_some_and(|t| t <= GROWTH_GRACE_SECS)
        || (s.age_secs < FIRST_AUDIO_WITHIN_SECS && !s.has_audio)
}

/// How often the place in a playing item is saved.
const AUTOSAVE_EVERY_SECS: f32 = 10.0;

/// Whether to save the place now: only while playing, and at most every
/// 10 seconds.
pub fn autosave_due(phase: Phase, secs_since_last: f32) -> bool {
    phase == Phase::Playing && secs_since_last >= AUTOSAVE_EVERY_SECS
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

/// How long the poller sleeps between looks: briefly while something moves
/// or while a start the desk made is under way (`starting`), so the reader
/// takes over promptly once the player has the item.
pub fn interval(phase: Phase, starting: bool) -> Duration {
    match phase {
        Phase::Playing | Phase::Preparing => Duration::from_millis(250),
        _ if starting => Duration::from_millis(250),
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
    /// An engine can really speak: a program and a voice model are both there.
    pub voices_ok: bool,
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
        || a.voices_ok != b.voices_ok
        || a.current != b.current
        || doc_key(a) != doc_key(b)
        || a.doc.as_ref().map(|d| &d.title) != b.doc.as_ref().map(|d| &d.title)
        || sa.mpv_up != sb.mpv_up
        || sa.pos != sb.pos
        || sa.count != sb.count
        || sa.paused != sb.paused
        || sa.idle != sb.idle
        || sa.speed != sb.speed
        || sa.volume != sb.volume
        || sa.time_pos.floor() != sb.time_pos.floor()
        || sa.duration.floor() != sb.duration.floor()
        || lib_drawn_differs(a, b)
        || !same_durations
}

/// True when the libraries differ in anything drawn. While the player holds
/// the same item in both, its own saved place is not drawn (its row shows
/// the player's place), so saving it is not a change on screen.
fn lib_drawn_differs(a: &World, b: &World) -> bool {
    if a.lib == b.lib {
        return false;
    }
    let holding = |w: &World| matches!(w.phase, Phase::Playing | Phase::Paused);
    let held = match (&a.doc, &b.doc) {
        (Some(x), Some(y)) if x.key == y.key && holding(a) && holding(b) => y,
        _ => return true,
    };
    without_place(&a.lib, held) != without_place(&b.lib, held)
}

/// `lib` with the saved place of item `d` left out.
fn without_place(lib: &Library, d: &ReaderDoc) -> Library {
    let mut l = lib.clone();
    if d.session {
        l.resume.retain(|r| r.session != d.key);
    } else if let Some(s) = l.shelf.iter_mut().find(|s| s.slug == d.key) {
        s.resume_secs = None;
        s.resume_at = 0;
    }
    l
}

/// The library is read at most this often.
const LIBRARY_EVERY: Duration = Duration::from_secs(1);

/// Voices are looked for at most this often, while they are missing.
const VOICES_EVERY: Duration = Duration::from_secs(1);

/// Whether to look for the voices now: only while they are missing, never
/// while the download runs (half a download can look like voices), and at
/// most once a second, since looking reads the config and starts a shell.
/// `since_last` is `None` before the first look.
pub fn voices_check_due(voices_ok: bool, setup_running: bool, since_last: Option<Duration>) -> bool {
    !voices_ok && !setup_running && since_last.is_none_or(|d| d >= VOICES_EVERY)
}

/// Whether a look for voices may be believed: no download this desk started
/// was running when it began, and none started or ended while it ran.
/// `before` and `after` are the download era read around the look; it is
/// odd while a download runs and steps by one at each start and end.
pub fn voices_look_counts(before: u64, after: u64) -> bool {
    before == after && before % 2 == 0
}

/// What the desk tells the poller about the voices.
#[derive(Default)]
struct VoicesFlags {
    /// Odd while a download this desk started runs; steps at each start and end.
    era: AtomicU64,
    /// The engine said it has no voices: look again even if they were found.
    lost: AtomicBool,
}

struct Wake {
    nudged: bool,
    stop: bool,
}

struct Shared {
    world: Mutex<Arc<World>>,
    /// A listen the desk started is under way.
    listen_in_flight: AtomicBool,
    /// Any start the desk made (a listen, a continue, a shelf item) is under way.
    start_in_flight: AtomicBool,
    /// The row key of an item just removed; the next look lets go of it.
    let_go: Mutex<Option<String>>,
    /// What the desk says about the voices; the looker holds it too.
    voices: Arc<VoicesFlags>,
    /// The desk is closing: write nothing more to the state.
    writes_off: AtomicBool,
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
        let voices = Arc::new(VoicesFlags::default());
        let mut looker = Looker::new(base, Arc::clone(&voices));
        let first = looker.look(&World::empty(), false, None);
        let shared = Arc::new(Shared {
            world: Mutex::new(Arc::new(first)),
            listen_in_flight: AtomicBool::new(false),
            start_in_flight: AtomicBool::new(false),
            let_go: Mutex::new(None),
            voices,
            writes_off: AtomicBool::new(false),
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

    /// Tells the poller a start the desk made is under way (or none is), so
    /// it looks often until the player has the item.
    pub fn set_start_in_flight(&self, on: bool) {
        self.shared.start_in_flight.store(on, Ordering::Relaxed);
    }

    /// The item with this row key was removed. An item heard to its end
    /// stays on screen after the state has let go of it; this takes it off.
    pub fn let_go(&self, key: String) {
        *lock(&self.shared.let_go) = Some(key);
        self.nudge();
    }

    /// Tells the poller the voices are being downloaded (or no longer are).
    /// Call `nudge` after it ends, so the voices are looked for at once.
    /// A look that overlapped a start or an end is not believed.
    pub fn set_setup_running(&self, on: bool) {
        // A compare-exchange loop rather than `fetch_update` (deprecated in
        // newer Rust) or `try_update` (newer than the declared 1.89).
        let era = &self.shared.voices.era;
        let mut e = era.load(Ordering::SeqCst);
        while on == e.is_multiple_of(2) {
            match era.compare_exchange_weak(e, e + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break,
                Err(now) => e = now,
            }
        }
    }

    /// The engine said it has no voices: look for them again at the next
    /// look, even if they were found before.
    pub fn voices_lost(&self) {
        self.shared.voices.lost.store(true, Ordering::SeqCst);
        self.nudge();
    }

    /// From now on the poller saves no place and marks nothing finished.
    /// Called as the desk closes, before it stops the player.
    pub fn stop_writing(&self) {
        self.shared.writes_off.store(true, Ordering::SeqCst);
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
    // Since when the place was last saved (or playing began).
    let mut save_clock: Option<Instant> = None;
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
        let deadline = looker.next_look(prev.phase, shared.start_in_flight.load(Ordering::Relaxed));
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
        let next = looker.look(&prev, shared.listen_in_flight.load(Ordering::Relaxed), lock(&shared.let_go).take());
        // Once the desk is closing, the poller writes nothing more: closing
        // stops the player and clears the active item itself.
        let may_write = !shared.writes_off.load(Ordering::SeqCst);
        if may_write && next.phase == Phase::Ended && prev.phase != Phase::Ended {
            // Only for the item this look saw end; the engine checks that
            // under the state lock, so an item started meanwhile is untouched.
            let seen = &next.snap.state;
            let ended = ear::play::mark_finished_if(
                &looker.base,
                seen.activation,
                seen.active_session.as_deref(),
                seen.active_shelf.as_deref(),
            );
            if let Err(e) = ended {
                eprintln!("ear: could not mark the item finished: {e:#}");
            }
        }
        // The place is saved here, on this thread, with no lock held: the
        // window never waits on it, and the next look sees it like any
        // other change to the state.
        match next.phase {
            Phase::Playing => {
                let since = *save_clock.get_or_insert_with(Instant::now);
                if autosave_due(next.phase, since.elapsed().as_secs_f32()) {
                    save_clock = Some(Instant::now());
                    // Only for the item this look saw; the engine checks
                    // again after reading the player.
                    if may_write && still_current(&looker.base, &next.snap.state) {
                        if let Err(e) = Mpv::connect().and_then(|m| ear::play::save_position(&looker.base, &m)) {
                            eprintln!("ear: could not save the place: {e:#}");
                        }
                    }
                }
            }
            _ => save_clock = None,
        }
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
            voices_ok: false,
        }
    }
}

/// Whether the state on disk still names the item of `seen`, in the same
/// activation: the poller writes about an item only then, so an item started
/// a moment ago is never ended or given another item's place.
fn still_current(base: &Path, seen: &State) -> bool {
    let now = session::load_state(base);
    now.activation == seen.activation && item_key(&now) == item_key(seen)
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
    /// The session manifest whose title the document last took: whose it is,
    /// which file, and when that was written. A rename replaces the file, so
    /// it is noticed for the cost of a stat.
    titled: Option<(String, u64, SystemTime)>,
    /// The item the last look was about, as `session:<id>` or
    /// `shelf:<slug>`. Kept while an ended item stays on screen after the
    /// state has let go of it.
    key: Option<String>,
    /// When the active session's recorded durations last grew.
    grew_at: Option<Instant>,
    /// An engine could speak at the last look for voices; once it can, the
    /// poller stops looking.
    voices_ok: bool,
    /// When voices were last looked for.
    voices_checked: Option<Instant>,
    /// What the desk says about the voices.
    flags: Arc<VoicesFlags>,
}

impl Looker {
    fn new(base: PathBuf, flags: Arc<VoicesFlags>) -> Looker {
        Looker {
            base,
            last_library: None,
            library_due: false,
            sidecars: SidecarCache::default(),
            manifest: None,
            titled: None,
            key: None,
            grew_at: None,
            voices_ok: false,
            voices_checked: None,
            flags,
        }
    }

    /// When to look next: the phase's interval, or sooner when a nudged
    /// library scan becomes allowed.
    fn next_look(&self, phase: Phase, starting: bool) -> Instant {
        let tick = Instant::now() + interval(phase, starting);
        match (self.library_due, self.last_library) {
            (true, Some(at)) => tick.min(at + LIBRARY_EVERY),
            _ => tick,
        }
    }

    fn look(&mut self, prev: &World, listen_in_flight: bool, let_go: Option<String>) -> World {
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
        let key = item_key(st);
        let prev_key = self.key.clone();
        let before = Before {
            key: prev_key.as_deref(),
            phase: phase_before(prev.phase, prev_key.as_deref(), key.as_deref(), let_go.as_deref()),
            current: prev.current,
            paragraphs: prev.doc.as_ref().map_or(0, |d| d.texts.len()),
            near_end: near_end(&prev.snap),
        };
        let (same_item, keep_ended) = follow_item(&before, key.as_deref());
        let mut doc = if same_item || keep_ended {
            prev.doc.clone()
        } else if key.is_some() {
            self.load(&base, &snap)
        } else {
            None
        };
        doc = self.session_retitled(retitled(doc, &lib));
        if !keep_ended {
            if !same_item {
                self.grew_at = None;
            }
            self.key = key.clone();
        }
        if st.active_session.is_none() {
            self.manifest = None;
        }
        let current = doc.as_ref().and_then(|d| current_paragraph(&snap, d));

        // A session's paragraph lengths fill in as its audio is made; they
        // also say whether its audio is still being made.
        let live = snap.mpv_up && snap.pos >= 0;
        let mut session_now = None;
        if let (Some(id), Some(m)) = (&st.active_session, &self.manifest) {
            let durations = match &doc {
                Some(d) if !reread_durations(same_item, live, prev.phase) => d.durations.clone(),
                _ => session::load_durations(&base, m),
            };
            if let Some(d) = &doc {
                if grew(same_item, &d.durations, &durations) {
                    self.grew_at = Some(Instant::now());
                }
                if durations != d.durations {
                    let mut fresher = ReaderDoc::clone(d);
                    fresher.durations = durations.clone();
                    doc = Some(Arc::new(fresher));
                }
            }
            if !live && &m.id == id {
                let has_audio =
                    |i: usize| durations.get(i).is_some_and(Option::is_some) || m.chunk_path(&base, i).exists();
                session_now = Some(SessionNow {
                    paragraphs: m.chunks.len(),
                    offset: st.active_offset,
                    all_audio: (0..m.chunks.len()).all(has_audio),
                    synthesizing: synthesizing(&Synthesis {
                        listen_in_flight,
                        secs_since_growth: self.grew_at.map(|t| t.elapsed().as_secs_f32()),
                        age_secs: now_secs().saturating_sub(m.created_at),
                        has_audio: durations.iter().any(Option::is_some) || has_audio(st.active_offset),
                    }),
                });
            }
        }

        let phase = phase(&phase_inputs(
            &before,
            &Now {
                key: key.as_deref(),
                shelf: st.active_shelf.is_some(),
                mpv_up: snap.mpv_up,
                idle: snap.idle,
                pos: snap.pos,
                paused: snap.paused,
                count: snap.count,
                session: session_now,
            },
        ));

        self.look_for_voices(&base);

        World { snap, lib, doc, current, phase, voices_ok: self.voices_ok }
    }

    /// Looks for voices while they are missing, at most once a second and
    /// never during a download this desk started. A look that overlapped a
    /// download's start or end is thrown away, so half a download cannot
    /// latch `voices_ok`; the desk nudges after a download ends, so the
    /// next look comes at once.
    fn look_for_voices(&mut self, base: &Path) {
        if self.flags.lost.swap(false, Ordering::SeqCst) {
            self.voices_ok = false;
            self.voices_checked = None;
        }
        let before = self.flags.era.load(Ordering::SeqCst);
        let running = before % 2 == 1;
        if !voices_check_due(self.voices_ok, running, self.voices_checked.map(|t| t.elapsed())) {
            return;
        }
        self.voices_checked = Some(Instant::now());
        let found = ear::engine::engine_available(base);
        if voices_look_counts(before, self.flags.era.load(Ordering::SeqCst)) {
            self.voices_ok = found;
        } else {
            self.voices_checked = None;
        }
    }

    /// A session's document under the title its manifest now has, as
    /// `retitled` does for a shelf item. Not every session has a saved place
    /// in the library, so the manifest itself is asked, when it has changed.
    fn session_retitled(&mut self, doc: Option<Arc<ReaderDoc>>) -> Option<Arc<ReaderDoc>> {
        let d = doc?;
        if !d.session {
            return Some(d);
        }
        let path = self.base.join("sessions").join(&d.key).join("manifest.json");
        let Ok((file, written)) = std::fs::metadata(&path).and_then(|m| Ok((m.ino(), m.modified()?))) else {
            return Some(d);
        };
        let stamp = Some((d.key.clone(), file, written));
        if self.titled == stamp {
            return Some(d);
        }
        self.titled = stamp;
        match session::load_manifest(&self.base, &d.key) {
            Ok(m) if m.title != d.title => {
                let mut renamed = ReaderDoc::clone(&d);
                renamed.title = m.title;
                Some(Arc::new(renamed))
            }
            _ => Some(d),
        }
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

/// A shelf item's document under the title the shelf now gives it, so a
/// rename of the loaded item reaches the reader, the player, the window
/// title and the end card. Otherwise the same document comes back.
fn retitled(doc: Option<Arc<ReaderDoc>>, lib: &Library) -> Option<Arc<ReaderDoc>> {
    let d = doc?;
    match lib.shelf.iter().find(|i| !d.session && i.slug == d.key) {
        Some(item) if item.title != d.title => {
            let mut renamed = ReaderDoc::clone(&d);
            renamed.title = item.title.clone();
            Some(Arc::new(renamed))
        }
        _ => Some(d),
    }
}

/// The active item as `session:<id>` or `shelf:<slug>`, if there is one.
fn item_key(st: &State) -> Option<String> {
    st.active_session
        .as_ref()
        .map(|id| format!("session:{id}"))
        .or_else(|| st.active_shelf.as_ref().map(|s| format!("shelf:{s}")))
}

/// The previous look's phase, as far as this look may lean on it: an item
/// the desk removed (`let_go`) and the state no longer names leaves nothing
/// behind, not even its end card.
fn phase_before(was: Phase, prev_key: Option<&str>, key: Option<&str>, let_go: Option<&str>) -> Phase {
    if let_go.is_some() && let_go == prev_key && key != prev_key {
        Phase::Nothing
    } else {
        was
    }
}

/// What the previous look knew, in plain values.
pub struct Before<'a> {
    /// The item it was about (`session:<id>` or `shelf:<slug>`); an ended
    /// item keeps this after the state lets go of it.
    pub key: Option<&'a str>,
    pub phase: Phase,
    pub current: Option<usize>,
    /// Paragraphs in its document; 0 with none.
    pub paragraphs: usize,
    /// The player held a file and was within 2 seconds of its end.
    pub near_end: bool,
}

/// What this look sees, in plain values.
pub struct Now<'a> {
    pub key: Option<&'a str>,
    /// The active item is a shelf item.
    pub shelf: bool,
    pub mpv_up: bool,
    pub idle: bool,
    pub pos: i64,
    pub paused: bool,
    pub count: i64,
    /// The active session, while the player holds none of it.
    pub session: Option<SessionNow>,
}

/// What is known of an active session the player holds none of.
#[derive(Clone, Copy)]
pub struct SessionNow {
    pub paragraphs: usize,
    pub offset: usize,
    /// Every paragraph has audio.
    pub all_audio: bool,
    /// See `synthesizing`.
    pub synthesizing: bool,
}

/// Whether this look is about the same item as the previous one, and
/// whether an ended item stays on screen after the state let go of it.
pub fn follow_item(before: &Before, key: Option<&str>) -> (bool, bool) {
    let same_item = key.is_some() && key == before.key;
    let keep_ended = key.is_none() && before.phase == Phase::Ended;
    (same_item, keep_ended)
}

/// The inputs to `phase` from the previous look and this one. What was
/// seen last time speaks only about the same item: when another item takes
/// over, the old one's ending says nothing.
pub fn phase_inputs(before: &Before, now: &Now) -> PhaseIn {
    let (same_item, _) = follow_item(before, now.key);
    let known = same_item || now.key.is_none();
    let was_last_para = known
        && before.paragraphs > 0
        && before.current == Some(before.paragraphs - 1);
    let all_loaded = now.session.is_some_and(|s| {
        let left = s.paragraphs.saturating_sub(s.offset);
        now.idle && left > 0 && now.count == left as i64 && s.all_audio
    });
    PhaseIn {
        has_active: now.key.is_some(),
        mpv_up: now.mpv_up,
        idle: now.idle,
        pos: now.pos,
        paused: now.paused,
        was: if known { before.phase } else { Phase::Nothing },
        was_last_para,
        all_loaded,
        was_near_end: known && now.shelf && before.near_end,
        synthesizing: now.session.is_some_and(|s| s.synthesizing),
    }
}

/// Whether to read a session's durations again this look: for a new item
/// they were just read with it; while it plays on after a pause they cannot
/// have changed; otherwise (playing, getting ready, nothing loaded) they may
/// be growing.
pub fn reread_durations(same_item: bool, live: bool, was: Phase) -> bool {
    same_item && !(live && !matches!(was, Phase::Preparing | Phase::Playing))
}

/// Whether more paragraph lengths are known than before, for the same item.
pub fn grew(same_item: bool, had: &[Option<f64>], has: &[Option<f64>]) -> bool {
    same_item && has.iter().flatten().count() > had.iter().flatten().count()
}

/// Was the player within 2 seconds of the end of the file it held? Only a
/// shelf item is one file from start to end.
fn near_end(snap: &Snapshot) -> bool {
    snap.mpv_up && snap.pos >= 0 && snap.duration > 0.0 && snap.time_pos >= snap.duration - 2.0
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The inputs with nothing loaded and nothing known; each row changes
    /// what it is about.
    fn base_in() -> PhaseIn {
        PhaseIn {
            has_active: true, mpv_up: true, idle: true, pos: -1, paused: false, was: Phase::Nothing,
            was_last_para: false, all_loaded: false, was_near_end: false, synthesizing: false,
        }
    }

    #[test]
    fn phase_table() {
        use Phase::*;
        let p = |f: &dyn Fn(&mut PhaseIn)| {
            let mut i = base_in();
            f(&mut i);
            phase(&i)
        };
        assert_eq!(p(&|i| i.has_active = false), Nothing);
        assert_eq!(p(&|i| { i.pos = 3; i.idle = false; }), Playing);
        assert_eq!(p(&|i| { i.pos = 3; i.idle = false; i.paused = true; i.was = Playing; }), Paused);
        // a new item whose first audio is not ready yet
        assert_eq!(p(&|i| i.synthesizing = true), Preparing);
        // played to the end
        assert_eq!(p(&|i| { i.was = Playing; i.was_last_para = true; }), Ended);
        assert_eq!(p(&|i| { i.has_active = false; i.was = Ended; }), Ended);
        // playback caught up with synthesis mid-document: not the end
        assert_eq!(p(&|i| { i.was = Playing; i.synthesizing = true; }), Preparing);
        // state names an item from a previous run and the player holds nothing
        assert_eq!(p(&|_| {}), Nothing);
        // mpv not running at all, or it died mid-item
        assert_eq!(p(&|i| { i.mpv_up = false; }), Nothing);
        assert_eq!(p(&|i| { i.mpv_up = false; i.was = Playing; }), Nothing);

        // New with the reworked rule.
        // The last paragraph was shorter than one look: never seen as
        // current, but every paragraph had audio and the playlist ran out.
        assert_eq!(p(&|i| { i.was = Playing; i.all_loaded = true; }), Ended);
        // A full playlist that was never seen playing is not an ending.
        assert_eq!(p(&|i| i.all_loaded = true), Nothing);
        // A shelf item last seen within 2 seconds of its end.
        assert_eq!(p(&|i| { i.was = Playing; i.was_near_end = true; }), Ended);
        // Caught up with synthesis that is no longer running: stalled, not
        // getting ready and not finished.
        assert_eq!(p(&|i| i.was = Playing), Nothing);
        assert_eq!(p(&|i| i.was = Preparing), Nothing);
        // Ended stays ended while the state still names the item, until
        // the end is written down, and a synthesis job cannot outrank it.
        assert_eq!(p(&|i| i.was = Ended), Ended);
        assert_eq!(p(&|i| { i.was = Playing; i.was_last_para = true; i.synthesizing = true; }), Ended);
        // The player went away on the last paragraph: it did not finish.
        assert_eq!(p(&|i| { i.mpv_up = false; i.was = Playing; i.was_last_para = true; }), Nothing);
        // Loaded but not started yet is not idle: still playing.
        assert_eq!(p(&|i| { i.pos = 0; i.idle = true; i.was = Ended; }), Playing);
    }

    /// One look, in plain values, for walking a sequence of looks.
    #[derive(Clone, Copy)]
    struct L {
        key: Option<&'static str>,
        shelf: bool,
        mpv_up: bool,
        idle: bool,
        pos: i64,
        count: i64,
        session: Option<SessionNow>,
        /// What this look shows as the current paragraph, of how many.
        current: Option<usize>,
        paragraphs: usize,
        near_end: bool,
    }

    const S: &str = "session:s";
    const B: &str = "shelf:b";

    fn session(paragraphs: usize, all_audio: bool, synthesizing: bool) -> Option<SessionNow> {
        Some(SessionNow { paragraphs, offset: 0, all_audio, synthesizing })
    }
    /// A session of `n` paragraphs playing paragraph `i`.
    fn s_playing(n: usize, i: usize, count: i64) -> L {
        L { key: Some(S), shelf: false, mpv_up: true, idle: false, pos: i as i64, count, session: None,
            current: Some(i), paragraphs: n, near_end: false }
    }
    /// The session, with the player idle and holding `count` files.
    fn s_idle(n: usize, count: i64, all_audio: bool, synth: bool) -> L {
        L { key: Some(S), shelf: false, mpv_up: true, idle: true, pos: -1, count,
            session: session(n, all_audio, synth), current: None, paragraphs: n, near_end: false }
    }
    /// A shelf item of `n` paragraphs playing paragraph `i`.
    fn b_playing(n: usize, i: Option<usize>, near_end: bool) -> L {
        L { key: Some(B), shelf: true, mpv_up: true, idle: false, pos: 0, count: 1, session: None,
            current: i, paragraphs: n, near_end }
    }
    fn b_idle(n: usize) -> L {
        L { key: Some(B), shelf: true, mpv_up: true, idle: true, pos: -1, count: 1, session: None,
            current: None, paragraphs: n, near_end: false }
    }
    /// The state names nothing (after the end was written down).
    fn let_go(n: usize) -> L {
        L { key: None, shelf: false, mpv_up: true, idle: true, pos: -1, count: 0, session: None,
            current: None, paragraphs: n, near_end: false }
    }

    /// The phase of each look in turn, carrying what the Looker carries.
    fn walk(looks: &[L]) -> Vec<Phase> {
        let (mut key, mut phase_was, mut current, mut paragraphs, mut near) = (None, Phase::Nothing, None, 0, false);
        let mut out = Vec::new();
        for l in looks {
            let before = Before { key, phase: phase_was, current, paragraphs, near_end: near };
            let (_, keep_ended) = follow_item(&before, l.key);
            let p = phase(&phase_inputs(&before, &Now {
                key: l.key, shelf: l.shelf, mpv_up: l.mpv_up, idle: l.idle, pos: l.pos, paused: false,
                count: l.count, session: l.session,
            }));
            out.push(p);
            if !keep_ended {
                key = l.key;
                paragraphs = l.paragraphs;
            }
            (phase_was, current, near) = (p, l.current, l.near_end);
        }
        out
    }

    #[test]
    fn walking_through_looks() {
        use Phase::*;
        // natural end: seen on the last paragraph, then the end is written down
        assert_eq!(walk(&[s_playing(3, 1, 3), s_playing(3, 2, 3), s_idle(3, 3, true, false), let_go(3)]),
            [Playing, Playing, Ended, Ended]);
        // a last paragraph shorter than one look: never seen, but the whole
        // playlist was there and ran out
        assert_eq!(walk(&[s_playing(3, 0, 3), s_playing(3, 1, 3), s_idle(3, 3, true, false)]),
            [Playing, Playing, Ended]);
        // the same for a shelf item: last seen within 2 seconds of its end
        assert_eq!(walk(&[b_playing(4, Some(2), false), b_playing(4, Some(2), true), b_idle(4)]),
            [Playing, Playing, Ended]);
        // caught up with synthesis still running, then the next paragraph comes
        assert_eq!(walk(&[s_playing(5, 1, 2), s_idle(5, 2, false, true), s_playing(5, 2, 3)]),
            [Playing, Preparing, Playing]);
        // caught up with synthesis dead for more than 30 seconds
        assert_eq!(walk(&[s_playing(5, 1, 2), s_idle(5, 2, false, false)]), [Playing, Nothing]);
        // the player quit mid-item
        let gone = L { mpv_up: false, idle: true, count: 0, ..s_idle(5, 0, true, false) };
        assert_eq!(walk(&[s_playing(5, 2, 5), gone]), [Playing, Nothing]);
        // a stale active item at launch, with an empty playlist or a full one
        assert_eq!(walk(&[s_idle(3, 0, true, false)]), [Nothing]);
        assert_eq!(walk(&[s_idle(3, 3, true, false)]), [Nothing], "a full playlist never heard");
        // a no-text shelf item at its end
        assert_eq!(walk(&[b_playing(0, None, false), b_playing(0, None, true), b_idle(0), let_go(0)]),
            [Playing, Playing, Ended, Ended]);
        // Listen again: through the gap between choosing it and its audio, ended
        assert_eq!(walk(&[s_playing(3, 2, 3), s_idle(3, 3, true, false), let_go(3), let_go(3),
            s_idle(3, 0, true, false), s_playing(3, 0, 3)]),
            [Playing, Ended, Ended, Ended, Ended, Playing]);
        // another item after the end starts afresh
        assert_eq!(walk(&[s_playing(3, 2, 3), s_idle(3, 3, true, false), let_go(3), b_idle(4)]),
            [Playing, Ended, Ended, Nothing]);
    }

    #[test]
    fn durations_are_read_again_only_while_they_may_grow() {
        assert!(!reread_durations(false, false, Phase::Nothing), "a new item was just read");
        assert!(reread_durations(true, true, Phase::Playing));
        assert!(reread_durations(true, false, Phase::Preparing));
        assert!(reread_durations(true, false, Phase::Nothing), "nothing loaded: may be on the way");
        assert!(!reread_durations(true, true, Phase::Paused), "playing on after a pause");
        assert!(grew(true, &[None, None], &[Some(1.0), None]));
        assert!(!grew(true, &[Some(1.0)], &[Some(1.0)]));
        assert!(!grew(false, &[None], &[Some(1.0)]), "another item's lengths say nothing");
    }

    #[test]
    fn autosave_only_while_playing_and_not_too_often() {
        assert!(!autosave_due(Phase::Playing, 9.0));
        assert!(autosave_due(Phase::Playing, 10.0));
        assert!(!autosave_due(Phase::Paused, 60.0));
        assert!(!autosave_due(Phase::Preparing, 60.0));
        assert!(!autosave_due(Phase::Nothing, 60.0));
    }

    fn doc(key: &str, title: &str, session: bool) -> Arc<ReaderDoc> {
        Arc::new(ReaderDoc {
            key: key.into(), title: title.into(), session,
            texts: vec!["a".to_string()].into(), times: Vec::new(), kinds: Vec::new(),
            chars: vec![1], durations: vec![None], total_secs: None, source: String::new(),
        })
    }

    fn world(doc: Option<Arc<ReaderDoc>>, phase: Phase, state: ear::session::State) -> World {
        World { snap: Snapshot::player_down(state), lib: Library::default(), doc, current: None, phase, voices_ok: false }
    }

    #[test]
    fn voices_are_looked_for_once_a_second_until_found() {
        let s = |n: u64| Some(Duration::from_millis(n));
        // never looked: look now
        assert!(voices_check_due(false, false, None));
        assert!(!voices_check_due(false, false, s(999)));
        assert!(voices_check_due(false, false, s(1000)));
        // found: never again
        assert!(!voices_check_due(true, false, None));
        assert!(!voices_check_due(true, false, s(60_000)));
        // not while the download runs: half a download can look like voices
        assert!(!voices_check_due(false, true, s(60_000)));
    }

    #[test]
    fn a_look_overlapping_a_download_is_not_believed() {
        assert!(voices_look_counts(0, 0));
        assert!(voices_look_counts(4, 4));
        // a download was running when it began
        assert!(!voices_look_counts(1, 1));
        // one started while it ran, or one ended while it ran
        assert!(!voices_look_counts(0, 1));
        assert!(!voices_look_counts(1, 2));
        assert!(!voices_look_counts(0, 2));
    }

    #[test]
    fn voices_found_is_worth_a_repaint() {
        let a = world(None, Phase::Nothing, ear::session::State::default());
        let b = World { voices_ok: true, ..world(None, Phase::Nothing, ear::session::State::default()) };
        assert!(worth_a_repaint(&a, &b));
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
    fn a_session_is_getting_ready_only_while_its_audio_is_being_made() {
        let none = Synthesis { listen_in_flight: false, secs_since_growth: None, age_secs: 9999, has_audio: true };
        assert!(!synthesizing(&none), "made long ago, nothing growing: not getting ready");
        assert!(synthesizing(&Synthesis { listen_in_flight: true, ..none }));
        // its durations grew a moment ago
        assert!(synthesizing(&Synthesis { secs_since_growth: Some(0.0), ..none }));
        assert!(synthesizing(&Synthesis { secs_since_growth: Some(GROWTH_GRACE_SECS - 1.0), ..none }));
        assert!(!synthesizing(&Synthesis { secs_since_growth: Some(GROWTH_GRACE_SECS + 1.0), ..none }));
        // just made, no audio yet
        assert!(synthesizing(&Synthesis { age_secs: 10, has_audio: false, ..none }));
        assert!(!synthesizing(&Synthesis { age_secs: 10, has_audio: true, ..none }), "audio exists: it is not the first chunk we wait for");
        assert!(!synthesizing(&Synthesis { age_secs: 200, has_audio: false, ..none }), "three minutes on with no audio: given up");
    }

    #[test]
    fn a_rename_of_the_loaded_shelf_item_reaches_its_document() {
        let item = |slug: &str, title: &str| crate::data::ShelfItem {
            slug: slug.into(), title: title.into(), resume_secs: None, has_sidecar: true,
            duration: None, created_at: 0, resume_at: 0,
        };
        let lib = Library { shelf: vec![item("book", "A better name")], ..Library::default() };
        let d = doc("book", "Book", false);
        assert_eq!(retitled(Some(d), &lib).unwrap().title, "A better name");
        // Unchanged, the very same document comes back, so nothing redraws.
        let same = doc("book", "A better name", false);
        assert!(Arc::ptr_eq(&retitled(Some(Arc::clone(&same)), &lib).unwrap(), &same));
        // A session is not a shelf item, whatever its key.
        let s = doc("book", "Book", true);
        assert_eq!(retitled(Some(s), &lib).unwrap().title, "Book");
        assert!(retitled(None, &lib).is_none());
    }

    #[test]
    fn a_rename_of_the_loaded_session_reaches_its_document() {
        crate::testing::no_real_player();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        // A quick session never has a saved place while it plays.
        let m = session::new_session(base, "Old", "s", "piper", "v", &["a".into()]).unwrap();
        let mut looker = Looker::new(base.to_path_buf(), Arc::new(VoicesFlags::default()));
        let d = looker.session_retitled(Some(Arc::new(session_doc(base, &m)))).unwrap();
        assert_eq!(d.title, "Old");
        assert!(Arc::ptr_eq(&looker.session_retitled(Some(Arc::clone(&d))).unwrap(), &d), "nothing redraws");
        session::rename_session(base, &m.id, "New").unwrap();
        assert_eq!(looker.session_retitled(Some(d)).unwrap().title, "New");
    }

    #[test]
    fn a_removed_item_leaves_no_end_card() {
        use Phase::*;
        let k = Some("session:a");
        // Heard to its end, let go by the state, then removed.
        assert_eq!(phase_before(Ended, k, None, k), Nothing);
        let before = Before { key: k, phase: Nothing, current: None, paragraphs: 3, near_end: false };
        assert_eq!(follow_item(&before, None), (false, false));
        assert_eq!(phase_before(Ended, k, None, None), Ended, "not removed: the end card stays");
        assert_eq!(phase_before(Playing, Some("session:b"), Some("session:b"), k), Playing, "another item");
        assert_eq!(phase_before(Playing, k, k, k), Playing, "started again since");
    }

    #[test]
    fn saving_the_place_is_not_a_change_on_screen() {
        let d = doc("book", "Book", false);
        let mut a = world(Some(Arc::clone(&d)), Phase::Playing, ear::session::State::default());
        let item = |secs: Option<f64>, at: u64| crate::data::ShelfItem {
            slug: "book".into(), title: "Book".into(), resume_secs: secs, has_sidecar: true,
            duration: Some(100.0), created_at: 0, resume_at: at,
        };
        a.lib.shelf = vec![item(None, 0)];
        let mut b = world(Some(Arc::clone(&d)), Phase::Playing, ear::session::State::default());
        b.lib.shelf = vec![item(Some(42.0), 7)];
        assert!(!worth_a_repaint(&a, &b), "the loaded item's place is not drawn while it plays");
        // once the player lets go of it, its place shows under Continue
        b.phase = Phase::Nothing;
        assert!(worth_a_repaint(&a, &b));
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
        assert_eq!(interval(Phase::Playing, false).as_millis(), 250);
        assert_eq!(interval(Phase::Preparing, false).as_millis(), 250);
        assert_eq!(interval(Phase::Paused, false).as_millis(), 1000);
        assert_eq!(interval(Phase::Nothing, false).as_millis(), 1000);
        // A start the desk has under way is soon something to show.
        assert_eq!(interval(Phase::Nothing, true).as_millis(), 250);
    }
}
