use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// What a paragraph is, so players can style or skip it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParaKind {
    #[default]
    Body,
    Heading,
    Code,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub title: String,
    pub source: String,
    pub engine: String,
    pub voice: String,
    pub chunks: Vec<String>,
    pub created_at: u64,
    /// One kind per chunk; may be empty or short for older sessions.
    #[serde(default)]
    pub kinds: Vec<ParaKind>,
}

impl Manifest {
    pub fn kind(&self, i: usize) -> ParaKind {
        self.kinds.get(i).copied().unwrap_or_default()
    }
    pub fn dir(&self, base: &Path) -> PathBuf {
        base.join("sessions").join(&self.id)
    }
    pub fn chunk_path(&self, base: &Path, idx: usize) -> PathBuf {
        self.dir(base).join(format!("chunk-{idx:04}.wav"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResumePoint {
    pub session: String,
    pub chunk_idx: usize,
    pub secs: f64,
    pub title: String,
    /// Epoch seconds when this place was saved; 0 for points saved before
    /// timestamps existed.
    #[serde(default)]
    pub saved_at: u64,
}

/// Where a shelf item opens the first time it is played: a paragraph and
/// the seconds into it. The item's own timings turn it into a time then.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StartAt {
    pub chunk_idx: usize,
    pub secs: f64,
}

/// The shelf item a session was saved as.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShelfCopy {
    pub slug: String,
    /// Both are spoken by the same voice, so seconds into a paragraph mean
    /// the same in either.
    pub same_voice: bool,
    /// The item is in the shelf's trash, waiting for its Undo to go.
    #[serde(default)]
    pub in_trash: bool,
}

impl ShelfCopy {
    /// Where the copy opens for a place in the session: the same spot when
    /// that can be exact, else the start of the same paragraph.
    pub fn start_at(&self, chunk_idx: usize, secs: f64) -> StartAt {
        StartAt { chunk_idx, secs: if self.same_voice { secs } else { 0.0 } }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub active_session: Option<String>,
    /// Chunk index of mpv playlist position 0 for the active session.
    /// 0 for fresh sessions; the resume start index after a resume, where
    /// the playlist holds only the session's tail.
    #[serde(default)]
    pub active_offset: usize,
    /// Slug of the shelf item currently playing (mutually exclusive with
    /// active_session in practice).
    #[serde(default)]
    pub active_shelf: Option<String>,
    /// Saved listening positions per shelf slug, in seconds.
    #[serde(default)]
    pub shelf_resume: std::collections::BTreeMap<String, f64>,
    /// Epoch seconds each shelf position was saved, per slug.
    #[serde(default)]
    pub shelf_resume_at: std::collections::BTreeMap<String, u64>,
    #[serde(default)]
    pub resume: Vec<ResumePoint>,
    /// Goes up by one every time the active item changes (or is cleared), so a
    /// synthesis loop can tell that the item it was started for was replaced,
    /// even by a new start of the same session.
    #[serde(default)]
    pub activation: u64,
    /// Where shelf items not played yet open, per slug: the place reached in
    /// the session each was saved from. Playing the item uses it up.
    #[serde(default)]
    pub shelf_start: std::collections::BTreeMap<String, StartAt>,
    /// The shelf item each session was saved as, by session id.
    #[serde(default)]
    pub on_shelf: std::collections::BTreeMap<String, ShelfCopy>,
    /// Sessions taken out of Continue that can still be put back; pruning
    /// leaves their files.
    #[serde(default)]
    pub undoable: Vec<String>,
    /// Epoch seconds expiry first met a place saved before timestamps
    /// existed; 0 when it has not. Such places count as touched then.
    #[serde(default)]
    pub untimed_since: u64,
}

/// Make `session` / `shelf` the active item (both `None` clears it) and
/// count a new activation. Every change of the active item goes through here.
/// A session that was saved to the shelf while it was loaded hands its place
/// to the shelf item as it is let go, and so leaves Continue.
pub fn activate(st: &mut State, session: Option<String>, shelf: Option<String>) {
    if let Some(old) = st.active_session.take().filter(|old| session.as_ref() != Some(old)) {
        hand_over_place(st, &old);
    }
    st.active_session = session;
    st.active_shelf = shelf;
    st.activation = st.activation.wrapping_add(1);
}

/// Moves the saved place of session `id` to the shelf item it was saved as.
/// Nothing happens unless there is such an item and it has no place of its own.
fn hand_over_place(st: &mut State, id: &str) {
    let Some(copy) = st.on_shelf.get(id).filter(|c| !c.in_trash).cloned() else { return };
    if st.shelf_resume.contains_key(&copy.slug) {
        return;
    }
    if let Some(i) = st.resume.iter().position(|r| r.session == id) {
        let r = st.resume.remove(i);
        st.shelf_start.insert(copy.slug.clone(), copy.start_at(r.chunk_idx, r.secs));
    }
}

/// Forgets what the state holds about shelf item `slug`: it is gone.
pub(crate) fn forget_shelf_item(st: &mut State, slug: &str) {
    st.shelf_resume.remove(slug);
    st.shelf_resume_at.remove(slug);
    st.shelf_start.remove(slug);
    st.on_shelf.retain(|_, c| c.slug != slug);
}

/// Gives a session a new title, kept from then on: in its manifest, and in
/// its saved place if it has one. Its id and folder stay.
pub fn rename_session(base: &Path, id: &str, new_title: &str) -> Result<()> {
    let title = checked_title(new_title)?;
    let path = base.join("sessions").join(id).join("manifest.json");
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let mut m: serde_json::Value = serde_json::from_str(&text).context("parsing manifest")?;
    m["title"] = title.into();
    write_replacing(&path, serde_json::to_string_pretty(&m)?.as_bytes())?;
    update_state(base, |st| {
        for r in st.resume.iter_mut().filter(|r| r.session == id) {
            r.title = title.to_string();
        }
    })
}

/// A new title without the space around it; an empty one is refused.
pub(crate) fn checked_title(title: &str) -> Result<&str> {
    let title = title.trim();
    if title.is_empty() {
        bail!("a title can't be empty");
    }
    Ok(title)
}

pub(crate) fn now_epoch() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn slug(s: &str) -> String {
    let mut out: String = s
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    out.truncate(24);
    out.trim_matches('-').to_string()
}

pub fn new_session(
    base: &Path,
    title: &str,
    source: &str,
    engine: &str,
    voice: &str,
    chunks: &[String],
) -> Result<Manifest> {
    new_session_kinds(base, title, source, engine, voice, chunks, &[])
}

pub fn new_session_kinds(
    base: &Path,
    title: &str,
    source: &str,
    engine: &str,
    voice: &str,
    chunks: &[String],
    kinds: &[ParaKind],
) -> Result<Manifest> {
    let created_at = now_epoch();
    let id = claim_session_dir(base, &format!("{created_at}-{}", slug(title)))?;
    let m = Manifest {
        id,
        title: title.into(),
        source: source.into(),
        engine: engine.into(),
        voice: voice.into(),
        chunks: chunks.to_vec(),
        created_at,
        kinds: kinds.to_vec(),
    };
    let dir = m.dir(base);
    let json = serde_json::to_string_pretty(&m)?;
    std::fs::write(dir.join("manifest.json"), json).context("writing manifest")?;
    Ok(m)
}

/// Creates a new session folder named `id`, or `id-2`, `id-3` and so on
/// when that name is taken (two sessions started in the same second whose
/// titles begin alike), and returns the name it got. The folder is claimed
/// with one create, so two starts can never share it.
fn claim_session_dir(base: &Path, id: &str) -> Result<String> {
    let sessions = base.join("sessions");
    std::fs::create_dir_all(&sessions).with_context(|| format!("creating {}", sessions.display()))?;
    for n in 1..=1000 {
        let name = if n == 1 { id.to_string() } else { format!("{id}-{n}") };
        let dir = sessions.join(&name);
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(name),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {}", dir.display())),
        }
    }
    bail!("no free session folder for {id}")
}

pub fn load_manifest(base: &Path, id: &str) -> Result<Manifest> {
    let p = base.join("sessions").join(id).join("manifest.json");
    let text =
        std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
    serde_json::from_str(&text).context("parsing manifest")
}

pub fn load_state(base: &Path) -> State {
    let p = base.join("state.json");
    std::fs::read_to_string(&p)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// How long `update_state` waits for another writer before giving up.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Load the state, let `f` change it, and save it if `f` changed anything,
/// all while holding an exclusive lock on `<base>/state.lock`. Every change
/// to the state goes through here, so two writers (the CLI, the desk's
/// poller, a desk job) can never interleave and quietly throw away each
/// other's change. Returns what `f` returns.
///
/// Keep `f` short: no player calls, no synthesis, no processes, no large
/// files, and never a call back into `update_state` (that is a logic error;
/// debug builds panic on it). Readers need no lock: `load_state` always sees
/// a whole file, because `save_state` replaces it with a rename.
///
/// The lock is an advisory file lock, which the kernel releases when its
/// holder exits, so a crashed process cannot leave it held. It is also
/// released if `f` panics. Waiting for it is bounded (a few seconds), so a
/// stuck writer gives an error instead of freezing the caller.
///
/// If the lock file cannot be created or locked (the data folder is missing
/// or read-only, or its file system has no lock support), `f` runs on a
/// freshly loaded state without the lock. If it changed nothing, that is a
/// success and nothing is created or written, so a call with nothing to do
/// works on any data folder. If it changed something, the lock error is
/// returned and nothing is written: one unlocked writer would undo the
/// changes of every writer that did take the lock. The one exception is a
/// data folder that does not exist yet: it is created and locked, and the
/// change is saved if no other process wrote a state meanwhile.
///
/// Known gaps, left on purpose (each would need the lock held across a
/// player call):
/// - a chunk can still reach the player between a synthesis loop's
///   "still current" check and its `loadfile`;
/// - two seeks in one activation can interleave their playlist rebuilds;
/// - a Remove can stop an item that started in the same instant.
pub fn update_state<R>(base: &Path, f: impl FnOnce(&mut State) -> R) -> Result<R> {
    let _not_nested = NotNested::enter();
    let lock_error = match lock_state(base) {
        Ok(_lock) => {
            let mut st = load_state(base);
            let before = st.clone();
            let out = f(&mut st);
            if st != before {
                save_state(base, &st)?;
            }
            return Ok(out);
        }
        Err(LockFailure::Busy(e)) => return Err(e),
        Err(LockFailure::Unavailable(e)) => e,
    };
    let mut st = load_state(base);
    let before = st.clone();
    let out = f(&mut st);
    if st == before {
        return Ok(out);
    }
    if base.exists() {
        return Err(lock_error);
    }
    std::fs::create_dir_all(base).context("creating data dir")?;
    let _lock = lock_state(base).map_err(LockFailure::into_error)?;
    if load_state(base) != before {
        anyhow::bail!("another ear process saved its state at the same moment; nothing was changed, try again");
    }
    save_state(base, &st)?;
    Ok(out)
}

/// Why the state lock could not be taken.
enum LockFailure {
    /// Another writer held it for longer than `LOCK_WAIT`.
    Busy(anyhow::Error),
    /// The lock file could not be created, opened or locked at all.
    Unavailable(anyhow::Error),
}

impl LockFailure {
    fn into_error(self) -> anyhow::Error {
        match self {
            LockFailure::Busy(e) | LockFailure::Unavailable(e) => e,
        }
    }
}

/// Open (creating it if missing, but never the folder) and exclusively lock
/// `<base>/state.lock`, waiting at most `LOCK_WAIT`. The lock lasts as long
/// as the returned file is open.
fn lock_state(base: &Path) -> std::result::Result<std::fs::File, LockFailure> {
    use std::fs::TryLockError;
    let path = base.join("state.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("could not create the state lock {}; the state is not changed without it", path.display()))
        .map_err(LockFailure::Unavailable)?;
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if started.elapsed() < LOCK_WAIT => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(LockFailure::Busy(anyhow::anyhow!(
                    "the saved state stayed locked by another ear process for over {} s ({}); nothing was changed",
                    LOCK_WAIT.as_secs(),
                    path.display()
                )))
            }
            Err(TryLockError::Error(e)) => {
                return Err(LockFailure::Unavailable(anyhow::Error::new(e).context(format!(
                    "could not lock {} (the file system may not support file locks); \
                     the state is not changed without the lock",
                    path.display()
                ))))
            }
        }
    }
}

/// Marks this thread as inside `update_state` for as long as it lives, and
/// in debug builds panics if the thread enters again, which would wait on a
/// lock the thread itself holds.
struct NotNested;

thread_local! {
    static IN_UPDATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl NotNested {
    fn enter() -> NotNested {
        if cfg!(debug_assertions) && IN_UPDATE.with(|f| f.get()) {
            panic!("update_state called from inside its own closure");
        }
        IN_UPDATE.with(|f| f.set(true));
        NotNested
    }
}

impl Drop for NotNested {
    fn drop(&mut self) {
        IN_UPDATE.with(|f| f.set(false));
    }
}

/// Write `state.json` through a temporary file and a rename, so a reader in
/// another process never sees a half-written file. Changes to an existing
/// state go through `update_state`, which calls this under the lock.
pub fn save_state(base: &Path, st: &State) -> Result<()> {
    std::fs::create_dir_all(base).context("creating data dir")?;
    let json = serde_json::to_string_pretty(st)?;
    write_replacing(&base.join("state.json"), json.as_bytes())
}

/// Replace `path` with `contents` via a temporary file beside it, named for
/// this process and call so concurrent writers never share one.
pub(crate) fn write_replacing(path: &Path, contents: &[u8]) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&tmp, contents).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
        .with_context(|| format!("replacing {}", path.display()))
}

/// Record how long chunk `idx` plays for, in `durations.json` (a JSON array of
/// `number | null`, one entry per chunk). Written via a temporary file and a
/// rename so a concurrent reader never sees a partial file.
pub fn record_duration(base: &Path, m: &Manifest, idx: usize, secs: f64) -> Result<()> {
    if idx >= m.chunks.len() {
        anyhow::bail!("chunk index {idx} out of range");
    }
    let mut durs = load_durations(base, m);
    durs[idx] = Some(secs);
    let dir = m.dir(base);
    let tmp = dir.join("durations.json.tmp");
    std::fs::write(&tmp, serde_json::to_string(&durs)?).context("writing durations")?;
    std::fs::rename(&tmp, dir.join("durations.json")).context("replacing durations.json")
}

/// Known chunk durations, always `m.chunks.len()` long. A missing or unreadable
/// file means every duration is unknown.
pub fn load_durations(base: &Path, m: &Manifest) -> Vec<Option<f64>> {
    let mut durs: Vec<Option<f64>> =
        std::fs::read_to_string(m.dir(base).join("durations.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
    durs.resize(m.chunks.len(), None);
    durs
}

pub fn prune_sessions(base: &Path, keep: usize) -> Result<()> {
    let sessions_dir = base.join("sessions");
    if !sessions_dir.exists() {
        return Ok(());
    }
    let st = load_state(base);
    let mut protected: Vec<String> = st.resume.iter().map(|r| r.session.clone()).collect();
    if let Some(a) = &st.active_session {
        protected.push(a.clone());
    }
    protected.extend(st.undoable.iter().cloned());
    protected.extend(crate::shelf::sessions_being_rendered(base, &st));
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&sessions_dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort(); // ids start with epoch secs -> lexicographic == chronological
    let n = dirs.len();
    if n <= keep {
        return Ok(());
    }
    for d in dirs.into_iter().take(n - keep) {
        let name = d.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
        if protected.iter().any(|p| p == &name) {
            continue;
        }
        std::fs::remove_dir_all(&d).with_context(|| format!("pruning {}", d.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn old_manifest_without_kinds_loads_as_body() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("sessions/s1");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("manifest.json"),
            r#"{"id":"s1","title":"T","source":"x","engine":"kokoro","voice":"v","chunks":["a","b"],"created_at":1}"#).unwrap();
        let m = load_manifest(dir.path(), "s1").unwrap();
        assert!(m.kinds.is_empty());
        assert_eq!(m.kind(1), ParaKind::Body);
    }

    #[test]
    fn two_sessions_started_together_with_like_titles_get_their_own_folders() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (
            "2026-12-14-desk-redesign-design",
            "2026-12-14-desk-redesign-3-desk-complete",
        );
        // Both in the same second, so their plain ids would be the same.
        let (ma, mb) = loop {
            let ma = new_session(dir.path(), a, "a.md", "kokoro", "v", &["one".into()]).unwrap();
            let mb = new_session(dir.path(), b, "b.md", "kokoro", "v", &["two".into()]).unwrap();
            if ma.created_at == mb.created_at {
                break (ma, mb);
            }
        };
        assert_ne!(ma.id, mb.id);
        assert_eq!(load_manifest(dir.path(), &ma.id).unwrap().title, a);
        assert_eq!(load_manifest(dir.path(), &mb.id).unwrap().title, b);
        assert_eq!(load_manifest(dir.path(), &mb.id).unwrap().chunks, vec!["two".to_string()]);
    }

    #[test]
    fn new_session_kinds_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let m = new_session_kinds(dir.path(), "T", "s", "kokoro", "v",
            &["H".into(), "b".into()], &[ParaKind::Heading, ParaKind::Body]).unwrap();
        let back = load_manifest(dir.path(), &m.id).unwrap();
        assert_eq!(back.kind(0), ParaKind::Heading);
        assert_eq!(back.kind(1), ParaKind::Body);
    }

    use super::*;

    #[test]
    fn durations_round_trip_and_default_to_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let m = new_session(dir.path(), "T", "s", "kokoro", "v",
            &["a".into(), "b".into(), "c".into()]).unwrap();
        assert_eq!(load_durations(dir.path(), &m), vec![None, None, None]);
        record_duration(dir.path(), &m, 1, 2.5).unwrap();
        record_duration(dir.path(), &m, 0, 1.0).unwrap();
        assert_eq!(load_durations(dir.path(), &m), vec![Some(1.0), Some(2.5), None]);
        std::fs::write(m.dir(dir.path()).join("durations.json"), "not json").unwrap();
        assert_eq!(load_durations(dir.path(), &m), vec![None, None, None]);
    }

    #[test]
    fn session_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let m = new_session(dir.path(), "My Title", "src", "piper", "v", &["a".into(), "b".into()])
            .unwrap();
        assert!(m.id.contains("my-title"));
        let loaded = load_manifest(dir.path(), &m.id).unwrap();
        assert_eq!(loaded.chunks.len(), 2);
        assert!(m.chunk_path(dir.path(), 3).to_string_lossy().ends_with("chunk-0003.wav"));
    }

    #[test]
    fn old_state_without_timestamps_loads() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("state.json"),
            r#"{"active_session":null,"shelf_resume":{"book":42.0},
                "resume":[{"session":"s1","chunk_idx":3,"secs":1.5,"title":"T"}]}"#).unwrap();
        let st = load_state(dir.path());
        assert_eq!(st.resume[0].saved_at, 0);
        assert!(st.shelf_resume_at.is_empty());
        assert_eq!(st.shelf_resume["book"], 42.0);
    }

    #[test]
    fn state_roundtrip_and_default() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_state(dir.path()).active_session.is_none());
        let st = State {
            active_session: Some("x".into()),
            active_offset: 0,
            active_shelf: None,
            shelf_resume: Default::default(),
            shelf_resume_at: Default::default(),
            activation: 0,
            shelf_start: Default::default(),
            on_shelf: Default::default(),
            undoable: Vec::new(),
            untimed_since: 0,
            resume: vec![ResumePoint {
                session: "x".into(),
                chunk_idx: 2,
                secs: 1.5,
                title: "t".into(),
                saved_at: 0,
            }],
        };
        save_state(dir.path(), &st).unwrap();
        let back = load_state(dir.path());
        assert_eq!(back.active_session.as_deref(), Some("x"));
        assert_eq!(back.resume[0].chunk_idx, 2);
    }

    #[test]
    fn save_state_round_trips_and_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::default();
        activate(&mut st, Some("s1".into()), None);
        st.resume.push(ResumePoint { session: "s1".into(), chunk_idx: 4, secs: 2.0,
            title: "T".into(), saved_at: 9 });
        save_state(dir.path(), &st).unwrap();
        save_state(dir.path(), &st).unwrap(); // replacing an existing file too
        let back = load_state(dir.path());
        assert_eq!(back.active_session.as_deref(), Some("s1"));
        assert_eq!(back.activation, st.activation);
        assert_eq!(back.resume, st.resume);
        let names: Vec<String> = std::fs::read_dir(dir.path()).unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["state.json"]);
    }

    #[test]
    fn activate_sets_the_item_and_counts_every_change() {
        let mut st = State::default();
        activate(&mut st, Some("s1".into()), None);
        assert_eq!((st.active_session.as_deref(), st.activation), (Some("s1"), 1));
        activate(&mut st, Some("s1".into()), None); // same session again still counts
        assert_eq!(st.activation, 2);
        activate(&mut st, None, Some("book".into()));
        assert_eq!((st.active_session.as_deref(), st.active_shelf.as_deref()), (None, Some("book")));
        activate(&mut st, None, None);
        assert!(st.active_session.is_none() && st.active_shelf.is_none());
        assert_eq!(st.activation, 4);
        st.activation = u64::MAX;
        activate(&mut st, None, None);
        assert_eq!(st.activation, 0, "wraps instead of overflowing");
    }

    #[test]
    fn renaming_a_session_changes_its_title_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let m = new_session_kinds(base, "Old", "s", "kokoro", "v", &["a".into()], &[ParaKind::Heading]).unwrap();
        let point = |title: &str| ResumePoint { session: m.id.clone(), chunk_idx: 0, secs: 2.0, title: title.into(), saved_at: 9 };
        update_state(base, |st| st.resume.push(point("Old"))).unwrap();
        rename_session(base, &m.id, "  A better name ").unwrap();
        let back = load_manifest(base, &m.id).unwrap();
        assert_eq!((back.title.as_str(), &back.id, &back.chunks, back.kind(0)), ("A better name", &m.id, &m.chunks, ParaKind::Heading));
        assert_eq!(load_state(base).resume, vec![point("A better name")], "its place keeps its time");
        assert_eq!(crate::shelf::ingested_from_session(base, &m.id).unwrap().title, "A better name", "saved to the shelf under it");
        assert!(rename_session(base, &m.id, "   ").is_err());
        assert!(rename_session(base, "missing", "X").is_err());
        assert_eq!(load_manifest(base, &m.id).unwrap().title, "A better name");
    }

    #[test]
    fn prune_keeps_protected_and_newest() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        for i in 0..5 {
            std::fs::create_dir_all(base.join("sessions").join(format!("{i:010}-s"))).unwrap();
        }
        let st = State {
            active_session: None,
            active_offset: 0,
            active_shelf: None,
            shelf_resume: Default::default(),
            shelf_resume_at: Default::default(),
            activation: 0,
            shelf_start: Default::default(),
            on_shelf: Default::default(),
            undoable: Vec::new(),
            untimed_since: 0,
            resume: vec![ResumePoint {
                session: "0000000000-s".into(),
                chunk_idx: 0,
                secs: 0.0,
                title: "t".into(),
                saved_at: 0,
            }],
        };
        save_state(base, &st).unwrap();
        prune_sessions(base, 2).unwrap();
        let left: Vec<String> = std::fs::read_dir(base.join("sessions"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(left.contains(&"0000000000-s".to_string())); // protected survives
        assert!(left.contains(&"0000000004-s".to_string())); // newest survives
        assert!(left.len() >= 3); // 2 kept by count + 1 protected
    }

    /// Two threads each add 1 to the activation `n` times through `bump`.
    fn race(base: &Path, n: u64, bump: fn(&Path)) -> u64 {
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let base = base.to_path_buf();
                std::thread::spawn(move || (0..n).for_each(|_| bump(&base)))
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        load_state(base).activation
    }

    #[test]
    fn concurrent_updates_are_never_lost() {
        let dir = tempfile::tempdir().unwrap();
        let total = race(dir.path(), 300, |base| {
            update_state(base, |st| st.activation += 1).unwrap();
        });
        assert_eq!(total, 600);
    }

    /// The same race written as a plain load, change and save: it loses
    /// updates, which is what `update_state` exists to stop. Ignored because
    /// it demonstrates the problem rather than testing the fix.
    #[test]
    #[ignore]
    fn plain_load_and_save_loses_updates() {
        let dir = tempfile::tempdir().unwrap();
        let total = race(dir.path(), 300, |base| {
            let mut st = load_state(base);
            st.activation += 1;
            save_state(base, &st).unwrap();
        });
        assert_eq!(total, 600, "lost {} of 600 updates", 600 - total);
    }

    #[test]
    fn update_state_returns_the_result_and_saves_the_change() {
        let dir = tempfile::tempdir().unwrap();
        let got = update_state(dir.path(), |st| {
            activate(st, Some("s1".into()), None);
            st.activation
        })
        .unwrap();
        assert_eq!(got, 1);
        assert_eq!(load_state(dir.path()).active_session.as_deref(), Some("s1"));
    }

    #[test]
    fn a_panicking_update_leaves_the_lock_free() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let caught = std::panic::catch_unwind(|| {
            let _ = update_state(&base, |st| {
                st.activation = 99;
                panic!("in the middle of an update");
            });
        });
        assert!(caught.is_err());
        assert_eq!(load_state(dir.path()).activation, 0, "the panicking change was not saved");
        update_state(dir.path(), |st| st.activation = 5).unwrap();
        assert_eq!(load_state(dir.path()).activation, 5);
    }

    #[test]
    fn an_update_that_changes_nothing_writes_nothing() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        update_state(dir.path(), |st| activate(st, Some("s1".into()), None)).unwrap();
        let path = dir.path().join("state.json");
        let before = std::fs::metadata(&path).unwrap();
        update_state(dir.path(), |st| {
            st.activation += 1;
            st.activation -= 1;
        })
        .unwrap();
        let after = std::fs::metadata(&path).unwrap();
        assert_eq!(before.ino(), after.ino(), "the file was not replaced");
        assert_eq!(before.mtime_nsec(), after.mtime_nsec());
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "update_state called from inside its own closure")]
    fn update_state_inside_update_state_panics() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let _ = update_state(&base, |_| {
            let _ = update_state(&base, |st| st.activation += 1);
        });
    }

    #[test]
    fn a_read_only_data_folder_allows_updates_that_change_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("data");
        std::fs::create_dir(&base).unwrap();
        let mut st = State::default();
        activate(&mut st, Some("s1".into()), None);
        save_state(&base, &st).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o555)).unwrap();
        let unchanged = update_state(&base, |st| st.active_session.clone());
        let changed = update_state(&base, |st| activate(st, None, None));
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(unchanged.unwrap().as_deref(), Some("s1"));
        assert!(changed.is_err(), "a change without the lock is refused");
        assert_eq!(load_state(&base), st, "nothing was written");
        assert!(!base.join("state.lock").exists());
    }

    #[test]
    fn a_missing_data_folder_is_created_only_for_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("not-yet");
        assert_eq!(update_state(&base, |st| st.activation).unwrap(), 0);
        assert!(!base.exists(), "nothing was created for an update that changed nothing");
        update_state(&base, |st| activate(st, Some("s1".into()), None)).unwrap();
        assert_eq!(load_state(&base).active_session.as_deref(), Some("s1"));
    }

    #[test]
    fn after_a_reentry_panic_the_thread_can_update_again() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let _ = std::panic::catch_unwind(|| {
            let _ = update_state(&base, |_| {
                let _ = update_state(&base, |_| ());
                panic!("release builds reach here instead");
            });
        });
        update_state(&base, |st| st.activation = 3).unwrap();
        assert_eq!(load_state(&base).activation, 3);
    }
}
