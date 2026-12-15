use ear::mpv::Mpv;
use ear::session::{self, Manifest, ParaKind, ResumePoint, State};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

pub struct Snapshot {
    pub mpv_up: bool,
    pub pos: i64,
    pub count: i64,
    pub paused: bool,
    /// mpv `idle-active`: the player is running but holds no file.
    pub idle: bool,
    pub time_pos: f64,
    /// Length of the current file in seconds; 0.0 when unknown.
    pub duration: f64,
    pub speed: f64,
    pub volume: f64,
    pub state: State,
}

impl Snapshot {
    /// What the desk sees when no player is running.
    pub fn player_down(state: State) -> Snapshot {
        Snapshot {
            mpv_up: false,
            pos: -1,
            count: 0,
            paused: false,
            idle: true,
            time_pos: 0.0,
            duration: 0.0,
            speed: 1.0,
            volume: 100.0,
            state,
        }
    }
}

pub fn snapshot(base: &Path) -> Snapshot {
    let state = session::load_state(base);
    match Mpv::connect() {
        Ok(mpv) => {
            let gi = |n: &str| mpv.get_prop(n).ok().and_then(|v| v.as_i64());
            let gf = |n: &str| mpv.get_prop(n).ok().and_then(|v| v.as_f64());
            let gb = |n: &str| mpv.get_prop(n).ok().and_then(|v| v.as_bool());
            Snapshot {
                mpv_up: true,
                pos: gi("playlist-pos").unwrap_or(-1),
                count: gi("playlist-count").unwrap_or(0),
                paused: gb("pause").unwrap_or(false),
                idle: gb("idle-active").unwrap_or(false),
                time_pos: gf("time-pos").unwrap_or(0.0),
                duration: gf("duration").unwrap_or(0.0),
                speed: gf("speed").unwrap_or(1.0),
                volume: gf("volume").unwrap_or(100.0),
                state,
            }
        }
        Err(_) => Snapshot::player_down(state),
    }
}

/// A title as people should read it: a bare slug such as `dream_outline` or
/// `deep-research` gets spaces back; any other title is only trimmed.
pub fn display_title(title: &str) -> String {
    let t = title.trim();
    if t.chars().any(char::is_whitespace) {
        t.to_string()
    } else {
        t.replace(['-', '_'], " ")
    }
}

/// A title to set inside a notice's sentence: as `display_title`, without
/// trailing sentence punctuation, so "Notes." does not read "Notes. is on
/// your shelf."
pub fn notice_title(title: &str) -> String {
    display_title(title)
        .trim_end_matches(|c: char| matches!(c, '.' | ':' | ';' | ',') || c.is_whitespace())
        .to_string()
}

/// What kind of thing an item was made from, in words for the reader.
pub fn source_label(source: &str, on_shelf: bool) -> &'static str {
    if on_shelf {
        return "Shelf";
    }
    let lower = source.trim().to_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        "Web page"
    } else if lower.ends_with(".pdf") {
        "PDF file"
    } else if lower.ends_with(".md") || lower.ends_with(".markdown") {
        "Markdown file"
    } else if matches!(lower.as_str(), "desk paste" | "clipboard" | "selection" | "stdin") {
        "Pasted text"
    } else {
        "Text file"
    }
}

#[derive(Clone, PartialEq)]
pub struct RenderJob {
    pub slug: String,
    /// The title from the render's session, or the slug when it cannot be read.
    pub title: String,
    pub done: usize,
    pub total: usize,
    /// Marker exists but no worker process is alive: the render died.
    pub stalled: bool,
    /// Last line of render.log when stalled (the reason, usually).
    pub error: Option<String>,
}

fn worker_alive(session_id: &str) -> bool {
    std::process::Command::new("pgrep")
        .arg("-f")
        .arg(format!("render-shelf {session_id}"))
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[derive(Clone, PartialEq)]
pub struct ShelfItem {
    pub slug: String,
    pub title: String,
    pub resume_secs: Option<f64>,
    pub has_sidecar: bool,
    /// Total length from the sidecar; None for sidecars written before 0.4.2.
    pub duration: Option<f64>,
    /// Epoch seconds the item was made; 0 when the sidecar does not say.
    pub created_at: u64,
    /// Epoch seconds the resume place was saved; 0 when there is none.
    pub resume_at: u64,
}

/// A session with a saved place, as the shelf panel lists it.
#[derive(Clone, PartialEq, Debug)]
pub struct ResumeRow {
    pub session: String,
    pub title: String,
    pub chunk_idx: usize,
    /// Paragraphs in the session; 0 when its manifest cannot be read.
    pub total: usize,
    pub saved_at: u64,
    /// The saved place itself, kept so removing it can be undone.
    pub point: ResumePoint,
}

#[derive(Clone, Default, PartialEq)]
pub struct Library {
    pub rendering: Vec<RenderJob>,
    pub shelf: Vec<ShelfItem>,
    pub resume: Vec<ResumeRow>,
}

fn stem(p: &Path) -> String {
    p.file_stem().and_then(|s| s.to_str()).unwrap_or("?").into()
}

fn count_wavs(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|x| x == "wav"))
                .count()
        })
        .unwrap_or(0)
}

/// What the library list needs from one shelf sidecar.
#[derive(Clone)]
struct SidecarFacts {
    title: Option<String>,
    has_sidecar: bool,
    duration: Option<f64>,
    created_at: u64,
}

fn sidecar_facts(path: &Path) -> SidecarFacts {
    let v: Option<serde_json::Value> = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok());
    let v = v.as_ref();
    SidecarFacts {
        title: v.and_then(|v| v["title"].as_str().map(String::from)),
        has_sidecar: v.map(|v| v["paragraphs"].is_array()).unwrap_or(false),
        duration: v.and_then(|v| v["duration"].as_f64()),
        created_at: v.and_then(|v| v["created_at"].as_u64()).unwrap_or(0),
    }
}

/// Sidecars already read, keyed by path and checked against size and
/// modification time, so a library scan parses only files that changed.
/// Some sidecars hold whole books, and the poller scans every second.
/// Also keeps the paragraph count of each session with a saved place: a
/// session's paragraphs never change once it is made.
#[derive(Default)]
pub struct SidecarCache {
    sidecars: HashMap<PathBuf, (Option<(SystemTime, u64)>, SidecarFacts)>,
    totals: HashMap<String, usize>,
}

impl SidecarCache {
    fn facts(&mut self, path: &Path) -> SidecarFacts {
        let stamp = std::fs::metadata(path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
        match self.sidecars.get(path) {
            Some((seen, facts)) if stamp.is_some() && *seen == stamp => facts.clone(),
            _ => {
                let facts = sidecar_facts(path);
                self.sidecars.insert(path.to_path_buf(), (stamp, facts.clone()));
                facts
            }
        }
    }

    /// Paragraphs in session `id`, read from its manifest the first time;
    /// 0 when the manifest cannot be read (asked again on the next scan).
    fn total(&mut self, base: &Path, id: &str) -> usize {
        if let Some(n) = self.totals.get(id) {
            return *n;
        }
        match session::load_manifest(base, id) {
            Ok(m) => {
                self.totals.insert(id.to_string(), m.chunks.len());
                m.chunks.len()
            }
            Err(_) => 0,
        }
    }
}

/// The library in one look, with a cache of its own. The poller keeps one
/// cache between looks and calls `scan_library_with`.
#[cfg(test)]
pub fn scan_library(base: &Path) -> Library {
    scan_library_with(base, &mut SidecarCache::default())
}

pub fn scan_library_with(base: &Path, cache: &mut SidecarCache) -> Library {
    let st = session::load_state(base);
    let mut seen = Vec::new();
    let mut rendering = Vec::new();
    let mut shelf = Vec::new();
    if let Ok(rd) = std::fs::read_dir(base.join("shelf")) {
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            match p.extension().and_then(|x| x.to_str()) {
                Some("rendering") => {
                    let sid = std::fs::read_to_string(&p).unwrap_or_default();
                    let sid = sid.trim().to_string();
                    let (done, total, log, title) = session::load_manifest(base, &sid)
                        .map(|m| {
                            (
                                count_wavs(&m.dir(base)),
                                m.chunks.len(),
                                m.dir(base).join("render.log"),
                                Some(m.title),
                            )
                        })
                        .unwrap_or((0, 0, PathBuf::new(), None));
                    let stalled = !worker_alive(&sid);
                    let error = if stalled {
                        std::fs::read_to_string(&log).ok().and_then(|t| {
                            t.lines().rev().find(|l| !l.trim().is_empty()).map(String::from)
                        })
                    } else {
                        None
                    };
                    let slug = stem(&p);
                    let title = title.unwrap_or_else(|| slug.clone());
                    rendering.push(RenderJob { slug, title, done, total, stalled, error });
                }
                Some("ogg") => {
                    let slug = stem(&p);
                    let json = p.with_extension("json");
                    let facts = cache.facts(&json);
                    seen.push(json);
                    shelf.push(ShelfItem {
                        resume_secs: st.shelf_resume.get(&slug).copied(),
                        resume_at: st.shelf_resume_at.get(&slug).copied().unwrap_or(0),
                        title: facts.title.unwrap_or_else(|| slug.clone()),
                        slug,
                        has_sidecar: facts.has_sidecar,
                        duration: facts.duration,
                        created_at: facts.created_at,
                    });
                }
                _ => {}
            }
        }
    }
    // Forget sidecars of items that are gone.
    cache.sidecars.retain(|path, _| seen.contains(path));
    rendering.sort_by(|a, b| a.slug.cmp(&b.slug));
    shelf.sort_by(|a, b| a.slug.cmp(&b.slug));
    let resume: Vec<ResumeRow> = st
        .resume
        .into_iter()
        .map(|point| ResumeRow {
            session: point.session.clone(),
            title: point.title.clone(),
            chunk_idx: point.chunk_idx,
            total: cache.total(base, &point.session),
            saved_at: point.saved_at,
            point,
        })
        .collect();
    cache.totals.retain(|id, _| resume.iter().any(|r| &r.session == id));
    Library { rendering, shelf, resume }
}

#[derive(Clone)]
pub struct ReaderDoc {
    pub key: String,
    pub title: String,
    pub session: bool,
    /// Shared so views never copy the text.
    pub texts: Arc<[String]>,
    pub times: Vec<(f64, f64)>, // empty for session docs
    pub kinds: Vec<ParaKind>,
    /// Characters per paragraph.
    pub chars: Vec<usize>,
    /// Spoken length per paragraph where known: sessions fill in as audio
    /// is made, shelf items know every one.
    pub durations: Vec<Option<f64>>,
    /// Whole length from a shelf sidecar; None for sessions and old sidecars.
    pub total_secs: Option<f64>,
    /// Where the text came from (a path, a URL, `desk paste`, ...); may be empty.
    pub source: String,
}

/// The reader document for a session manifest already in hand.
pub fn session_doc(base: &Path, m: &Manifest) -> ReaderDoc {
    ReaderDoc {
        key: m.id.clone(),
        title: m.title.clone(),
        session: true,
        texts: m.chunks.clone().into(),
        times: Vec::new(),
        kinds: (0..m.chunks.len()).map(|i| m.kind(i)).collect(),
        chars: m.chunks.iter().map(|t| t.chars().count()).collect(),
        durations: session::load_durations(base, m),
        total_secs: None,
        source: m.source.clone(),
    }
}

pub fn load_doc(base: &Path, st: &State) -> Option<ReaderDoc> {
    if let Some(id) = &st.active_session {
        let m = session::load_manifest(base, id).ok()?;
        return Some(session_doc(base, &m));
    }
    if let Some(slug) = &st.active_shelf {
        // An item saved by an older version may have no paragraph text, or
        // no sidecar at all: it still gets a document, with no paragraphs,
        // so it has a title and a length.
        let v: serde_json::Value = std::fs::read_to_string(base.join("shelf").join(format!("{slug}.json")))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let none = Vec::new();
        let paras = v["paragraphs"].as_array().unwrap_or(&none);
        let mut texts = Vec::with_capacity(paras.len());
        let mut times = Vec::with_capacity(paras.len());
        let mut kinds = Vec::with_capacity(paras.len());
        for p in paras {
            let text = p["text"].as_str()?.to_string();
            let (start, end) = (p["start"].as_f64()?, p["end"].as_f64()?);
            texts.push(text);
            times.push((start, end));
            kinds.push(serde_json::from_value(p["kind"].clone()).unwrap_or_default());
        }
        return Some(ReaderDoc {
            key: slug.clone(),
            title: v["title"].as_str().unwrap_or(slug).to_string(),
            session: false,
            chars: texts.iter().map(|t: &String| t.chars().count()).collect(),
            durations: times.iter().map(|(s, e)| Some(e - s)).collect(),
            texts: texts.into(),
            times,
            kinds,
            total_secs: v["duration"].as_f64(),
            source: v["source"].as_str().unwrap_or_default().to_string(),
        });
    }
    None
}

pub fn current_paragraph(snap: &Snapshot, doc: &ReaderDoc) -> Option<usize> {
    if doc.session {
        if snap.pos < 0 {
            return None;
        }
        let idx = snap.state.active_offset + snap.pos as usize;
        (idx < doc.texts.len()).then_some(idx)
    } else {
        // An idle player reads as time 0: that is no place in the item.
        if snap.pos < 0 {
            return None;
        }
        let t = snap.time_pos;
        doc.times.iter().position(|(s, e)| t >= *s && t < *e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ear::session::new_session;

    #[test]
    fn scan_library_reads_all_three_groups() {
        crate::testing::no_real_player();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("shelf")).unwrap();
        std::fs::write(base.join("shelf/book.ogg"), b"x").unwrap();
        std::fs::write(
            base.join("shelf/book.json"),
            r#"{"title":"Book","paragraphs":[{"start":0.0,"end":1.0,"text":"hi"}]}"#,
        )
        .unwrap();
        let m = new_session(base, "Cooking", "s", "kokoro", "v",
            &["a".into(), "b".into(), "c".into(), "d".into()]).unwrap();
        ear::engine::write_silence_wav(&m.chunk_path(base, 0), 0.05).unwrap();
        std::fs::write(base.join("shelf/cooking.rendering"), &m.id).unwrap();
        let mut st = session::load_state(base);
        st.resume.push(ResumePoint {
            session: m.id.clone(), chunk_idx: 1, secs: 0.0, title: "Cooking".into(), saved_at: 0,
        });
        st.shelf_resume.insert("book".into(), 42.0);
        session::save_state(base, &st).unwrap();
        std::fs::write(base.join("shelf/long.ogg"), b"x").unwrap();
        std::fs::write(
            base.join("shelf/long.json"),
            r#"{"title":"Long","duration":54321.0,"created_at":9,"paragraphs":[]}"#,
        )
        .unwrap();

        let lib = scan_library(base);
        assert_eq!(lib.shelf.len(), 2);
        assert_eq!(lib.shelf[0].title, "Book");
        assert!(lib.shelf[0].has_sidecar);
        assert_eq!(lib.shelf[0].resume_secs, Some(42.0));
        assert_eq!(lib.shelf[0].duration, None);
        assert_eq!(lib.shelf[1].title, "Long");
        assert_eq!(lib.shelf[1].duration, Some(54321.0));
        assert_eq!(lib.shelf[1].created_at, 9);
        assert_eq!(lib.rendering.len(), 1);
        assert_eq!(lib.rendering[0].done, 1);
        assert_eq!(lib.rendering[0].total, 4);
        assert_eq!(lib.rendering[0].title, "Cooking");
        assert_eq!(lib.resume.len(), 1);
        assert_eq!(lib.resume[0].total, 4, "the session's paragraph count");
        assert_eq!(lib.resume[0].chunk_idx, 1);
        assert_eq!(lib.resume[0].point.session, m.id);
    }

    #[test]
    fn current_paragraph_session_and_shelf() {
        crate::testing::no_real_player();
        let dir = tempfile::tempdir().unwrap();
        let mut snap = Snapshot::player_down(session::load_state(dir.path()));
        snap.pos = 2;
        snap.state.active_offset = 10;
        let sdoc = ReaderDoc {
            key: "k".into(), title: "t".into(), session: true,
            texts: (0..20).map(|i| i.to_string()).collect(), times: Vec::new(),
            kinds: Vec::new(), chars: Vec::new(), durations: Vec::new(),
            total_secs: None, source: String::new(),
        };
        assert_eq!(current_paragraph(&snap, &sdoc), Some(12));
        let shdoc = ReaderDoc {
            key: "k".into(), title: "t".into(), session: false,
            texts: vec!["a".to_string(), "b".to_string()].into(),
            times: vec![(0.0, 2.0), (2.0, 4.0)],
            kinds: Vec::new(), chars: Vec::new(), durations: Vec::new(),
            total_secs: None, source: String::new(),
        };
        snap.time_pos = 3.0;
        assert_eq!(current_paragraph(&snap, &shdoc), Some(1));
    }

    #[test]
    fn a_shelf_item_has_no_current_paragraph_while_the_player_holds_nothing() {
        let shdoc = ReaderDoc {
            key: "k".into(), title: "t".into(), session: false,
            texts: vec!["a".to_string(), "b".to_string()].into(),
            times: vec![(0.0, 2.0), (2.0, 4.0)],
            kinds: Vec::new(), chars: Vec::new(), durations: Vec::new(),
            total_secs: None, source: String::new(),
        };
        let mut snap = Snapshot::player_down(State::default());
        snap.mpv_up = true;
        snap.pos = -1;
        snap.time_pos = 0.0;
        assert_eq!(current_paragraph(&snap, &shdoc), None);
        snap.pos = 0;
        assert_eq!(current_paragraph(&snap, &shdoc), Some(0));
    }

    #[test]
    fn a_cached_scan_sees_a_changed_sidecar() {
        crate::testing::no_real_player();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("shelf")).unwrap();
        std::fs::write(base.join("shelf/a.ogg"), b"x").unwrap();
        std::fs::write(base.join("shelf/a.json"), r#"{"title":"One","paragraphs":[]}"#).unwrap();
        let mut cache = SidecarCache::default();
        assert_eq!(scan_library_with(base, &mut cache).shelf[0].title, "One");
        std::fs::write(base.join("shelf/a.json"), r#"{"title":"Second","paragraphs":[]}"#).unwrap();
        assert_eq!(scan_library_with(base, &mut cache).shelf[0].title, "Second");
        std::fs::remove_file(base.join("shelf/a.ogg")).unwrap();
        assert!(scan_library_with(base, &mut cache).shelf.is_empty());
        assert!(cache.sidecars.is_empty());
    }

    #[test]
    fn titles_never_show_as_slugs() {
        assert_eq!(display_title("trng-consciousness-deep-research"), "trng consciousness deep research");
        assert_eq!(display_title("dream_outline"), "dream outline");
        assert_eq!(display_title("Machines of Loving Grace - an essay"), "Machines of Loving Grace - an essay");
        assert_eq!(display_title("  Padded  "), "Padded");
    }

    #[test]
    fn titles_in_notices_drop_trailing_punctuation() {
        assert_eq!(notice_title("Another short note for the shelf."), "Another short note for the shelf");
        assert_eq!(notice_title("Chapter one: ;, "), "Chapter one");
        assert_eq!(notice_title("deep_dive"), "deep dive");
        assert_eq!(notice_title("What now?"), "What now?");
        assert_eq!(notice_title("v1.2 notes"), "v1.2 notes");
    }

    #[test]
    fn source_labels() {
        assert_eq!(source_label("/home/x/Book.PDF", false), "PDF file");
        assert_eq!(source_label("notes.md", false), "Markdown file");
        assert_eq!(source_label("https://example.org/a", false), "Web page");
        assert_eq!(source_label("desk paste", false), "Pasted text");
        assert_eq!(source_label("/tmp/a.txt", false), "Text file");
        assert_eq!(source_label("anything", true), "Shelf");
    }

    #[test]
    fn a_sidecar_from_0_4_1_loads_with_defaults() {
        crate::testing::no_real_player();
        // no "kind" on paragraphs, no "duration": must load, all Body, total unknown
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("shelf")).unwrap();
        std::fs::write(dir.path().join("shelf/old.ogg"), b"x").unwrap();
        std::fs::write(dir.path().join("shelf/old.json"),
            r#"{"title":"Old","paragraphs":[{"start":0.0,"end":2.0,"text":"hello there"}]}"#).unwrap();
        let mut st = ear::session::State::default();
        st.active_shelf = Some("old".into());
        let doc = load_doc(dir.path(), &st).unwrap();
        assert_eq!(doc.kinds, vec![ear::session::ParaKind::Body]);
        assert_eq!(doc.chars, vec![11]);
        assert_eq!(doc.durations, vec![Some(2.0)]);
        assert_eq!(doc.total_secs, None);
    }

    #[test]
    fn a_shelf_item_without_paragraph_text_still_has_a_document() {
        crate::testing::no_real_player();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("shelf")).unwrap();
        std::fs::write(dir.path().join("shelf/old.ogg"), b"x").unwrap();
        std::fs::write(dir.path().join("shelf/old.json"), r#"{"title":"Old talk","duration":90.0}"#).unwrap();
        let mut st = ear::session::State::default();
        st.active_shelf = Some("old".into());
        let doc = load_doc(dir.path(), &st).unwrap();
        assert!(doc.texts.is_empty());
        assert_eq!(doc.title, "Old talk");
        assert_eq!(doc.total_secs, Some(90.0));
        // no sidecar at all: the slug stands in for the title
        st.active_shelf = Some("bare".into());
        let doc = load_doc(dir.path(), &st).unwrap();
        assert!(doc.texts.is_empty());
        assert_eq!(doc.title, "bare");
    }
}
