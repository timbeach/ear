use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub title: String,
    pub source: String,
    pub engine: String,
    pub voice: String,
    pub chunks: Vec<String>,
    pub created_at: u64,
}

impl Manifest {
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
    #[serde(default)]
    pub resume: Vec<ResumePoint>,
}

fn now_epoch() -> u64 {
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
    let id = format!("{}-{}", now_epoch(), slug(title));
    let m = Manifest {
        id,
        title: title.into(),
        source: source.into(),
        engine: engine.into(),
        voice: voice.into(),
        chunks: chunks.to_vec(),
        created_at: now_epoch(),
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

pub fn save_state(base: &Path, st: &State) -> Result<()> {
    std::fs::create_dir_all(base).context("creating data dir")?;
    let json = serde_json::to_string_pretty(st)?;
    std::fs::write(base.join("state.json"), json).context("writing state.json")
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
    use super::*;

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
    fn state_roundtrip_and_default() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_state(dir.path()).active_session.is_none());
        let st = State {
            active_session: Some("x".into()),
            active_offset: 0,
            active_shelf: None,
            shelf_resume: Default::default(),
            resume: vec![ResumePoint {
                session: "x".into(),
                chunk_idx: 2,
                secs: 1.5,
                title: "t".into(),
            }],
        };
        save_state(dir.path(), &st).unwrap();
        let back = load_state(dir.path());
        assert_eq!(back.active_session.as_deref(), Some("x"));
        assert_eq!(back.resume[0].chunk_idx, 2);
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
            resume: vec![ResumePoint {
                session: "0000000000-s".into(),
                chunk_idx: 0,
                secs: 0.0,
                title: "t".into(),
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
