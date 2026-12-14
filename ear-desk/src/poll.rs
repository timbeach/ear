//! Reads the player and the data folder on a background thread, so painting
//! never waits on either. The window is woken only when something it draws
//! has changed; an idle desk draws no frames.

use crate::data::{
    current_paragraph, load_doc, scan_library_with, session_doc, snapshot, Library, ReaderDoc,
    SidecarCache, Snapshot,
};
use ear::session::{self, Manifest};
use eframe::egui;
use std::path::{Path, PathBuf};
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
    let doc_key = |w: &World| w.doc.as_ref().map(|d| d.key.clone());
    let durations = |w: &World| w.doc.as_ref().map(|d| d.durations.clone());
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
        || durations(a) != durations(b)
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
    wake: Mutex<Wake>,
    cv: Condvar,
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
    pub fn spawn(base: PathBuf, ctx: egui::Context) -> Poller {
        let mut looker = Looker::new(base);
        let first = looker.look(&World::empty());
        let shared = Arc::new(Shared {
            world: Mutex::new(Arc::new(first)),
            wake: Mutex::new(Wake { nudged: false, stop: false }),
            cv: Condvar::new(),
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
    loop {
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
        let next = looker.look(&prev);
        let repaint = worth_a_repaint(&prev, &next);
        *lock(&shared.world) = Arc::new(next);
        if repaint {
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

    fn look(&mut self, prev: &World) -> World {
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
        let fresh = self.manifest.as_ref().is_some_and(|m| {
            now_secs().saturating_sub(m.created_at) < FRESH_FOR_SECS
        }) && !(same_item && was == Phase::Ended);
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

    #[test]
    fn polls_fast_only_when_something_is_moving() {
        assert_eq!(interval(Phase::Playing).as_millis(), 250);
        assert_eq!(interval(Phase::Preparing).as_millis(), 250);
        assert_eq!(interval(Phase::Paused).as_millis(), 1000);
        assert_eq!(interval(Phase::Nothing).as_millis(), 1000);
    }
}
