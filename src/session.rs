use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
}

/// Make `session` / `shelf` the active item (both `None` clears it) and
/// count a new activation. Every change of the active item goes through here.
pub fn activate(st: &mut State, session: Option<String>, shelf: Option<String>) {
    st.active_session = session;
    st.active_shelf = shelf;
    st.activation = st.activation.wrapping_add(1);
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
    let id = format!("{}-{}", now_epoch(), slug(title));
    let m = Manifest {
        id,
        title: title.into(),
        source: source.into(),
        engine: engine.into(),
        voice: voice.into(),
        chunks: chunks.to_vec(),
        created_at: now_epoch(),
        kinds: kinds.to_vec(),
    };
    let dir = m.dir(base);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let json = serde_json::to_string_pretty(&m)?;
    std::fs::write(dir.join("manifest.json"), json).context("writing manifest")?;
    Ok(m)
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

/// Write `state.json` through a temporary file and a rename, so a reader in
/// another process never sees a half-written file.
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
}
