use ear::mpv::Mpv;
use ear::session::{self, ResumePoint, State};
use std::path::{Path, PathBuf};

pub struct Snapshot {
    pub mpv_up: bool,
    pub pos: i64,
    pub count: i64,
    pub paused: bool,
    pub time_pos: f64,
    pub speed: f64,
    pub volume: f64,
    pub state: State,
}

pub fn snapshot(base: &Path) -> Snapshot {
    let state = session::load_state(base);
    match Mpv::connect() {
        Ok(mpv) => {
            let gi = |n: &str| mpv.get_prop(n).ok().and_then(|v| v.as_i64());
            let gf = |n: &str| mpv.get_prop(n).ok().and_then(|v| v.as_f64());
            Snapshot {
                mpv_up: true,
                pos: gi("playlist-pos").unwrap_or(-1),
                count: gi("playlist-count").unwrap_or(0),
                paused: mpv.get_prop("pause").ok().and_then(|v| v.as_bool()).unwrap_or(false),
                time_pos: gf("time-pos").unwrap_or(0.0),
                speed: gf("speed").unwrap_or(1.0),
                volume: gf("volume").unwrap_or(100.0),
                state,
            }
        }
        Err(_) => Snapshot {
            mpv_up: false,
            pos: -1,
            count: 0,
            paused: false,
            time_pos: 0.0,
            speed: 1.0,
            volume: 100.0,
            state,
        },
    }
}

pub struct RenderJob {
    pub slug: String,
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

pub struct ShelfItem {
    pub slug: String,
    pub title: String,
    pub resume_secs: Option<f64>,
    pub has_sidecar: bool,
}

pub struct Library {
    pub rendering: Vec<RenderJob>,
    pub shelf: Vec<ShelfItem>,
    pub resume: Vec<ResumePoint>,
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

pub fn scan_library(base: &Path) -> Library {
    let st = session::load_state(base);
    let mut rendering = Vec::new();
    let mut shelf = Vec::new();
    if let Ok(rd) = std::fs::read_dir(base.join("shelf")) {
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            match p.extension().and_then(|x| x.to_str()) {
                Some("rendering") => {
                    let sid = std::fs::read_to_string(&p).unwrap_or_default();
                    let sid = sid.trim().to_string();
                    let (done, total, log) = session::load_manifest(base, &sid)
                        .map(|m| {
                            (
                                count_wavs(&m.dir(base)),
                                m.chunks.len(),
                                m.dir(base).join("render.log"),
                            )
                        })
                        .unwrap_or((0, 0, PathBuf::new()));
                    let stalled = !worker_alive(&sid);
                    let error = if stalled {
                        std::fs::read_to_string(&log).ok().and_then(|t| {
                            t.lines().rev().find(|l| !l.trim().is_empty()).map(String::from)
                        })
                    } else {
                        None
                    };
                    rendering.push(RenderJob { slug: stem(&p), done, total, stalled, error });
                }
                Some("ogg") => {
                    let slug = stem(&p);
                    let sidecar: Option<serde_json::Value> =
                        std::fs::read_to_string(p.with_extension("json"))
                            .ok()
                            .and_then(|t| serde_json::from_str(&t).ok());
                    let title = sidecar
                        .as_ref()
                        .and_then(|v| v["title"].as_str().map(String::from))
                        .unwrap_or_else(|| slug.clone());
                    let has_sidecar =
                        sidecar.as_ref().map(|v| v["paragraphs"].is_array()).unwrap_or(false);
                    shelf.push(ShelfItem {
                        resume_secs: st.shelf_resume.get(&slug).copied(),
                        slug,
                        title,
                        has_sidecar,
                    });
                }
                _ => {}
            }
        }
    }
    rendering.sort_by(|a, b| a.slug.cmp(&b.slug));
    shelf.sort_by(|a, b| a.slug.cmp(&b.slug));
    Library { rendering, shelf, resume: st.resume }
}

pub struct ReaderDoc {
    pub key: String,
    pub title: String,
    pub session: bool,
    pub texts: Vec<String>,
    pub times: Vec<(f64, f64)>, // empty for session docs
}

pub fn load_doc(base: &Path, st: &State) -> Option<ReaderDoc> {
    if let Some(id) = &st.active_session {
        let m = session::load_manifest(base, id).ok()?;
        return Some(ReaderDoc {
            key: id.clone(),
            title: m.title,
            session: true,
            texts: m.chunks,
            times: Vec::new(),
        });
    }
    if let Some(slug) = &st.active_shelf {
        let text =
            std::fs::read_to_string(base.join("shelf").join(format!("{slug}.json"))).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        let paras = v["paragraphs"].as_array()?;
        let mut texts = Vec::with_capacity(paras.len());
        let mut times = Vec::with_capacity(paras.len());
        for p in paras {
            texts.push(p["text"].as_str()?.to_string());
            times.push((p["start"].as_f64()?, p["end"].as_f64()?));
        }
        return Some(ReaderDoc {
            key: slug.clone(),
            title: v["title"].as_str().unwrap_or(slug).to_string(),
            session: false,
            texts,
            times,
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

        let lib = scan_library(base);
        assert_eq!(lib.shelf.len(), 1);
        assert_eq!(lib.shelf[0].title, "Book");
        assert!(lib.shelf[0].has_sidecar);
        assert_eq!(lib.shelf[0].resume_secs, Some(42.0));
        assert_eq!(lib.rendering.len(), 1);
        assert_eq!(lib.rendering[0].done, 1);
        assert_eq!(lib.rendering[0].total, 4);
        assert_eq!(lib.resume.len(), 1);
    }

    #[test]
    fn current_paragraph_session_and_shelf() {
        let dir = tempfile::tempdir().unwrap();
        let mut snap = snapshot(dir.path()); // mpv down -> defaults
        snap.pos = 2;
        snap.state.active_offset = 10;
        let sdoc = ReaderDoc {
            key: "k".into(), title: "t".into(), session: true,
            texts: (0..20).map(|i| i.to_string()).collect(), times: Vec::new(),
        };
        assert_eq!(current_paragraph(&snap, &sdoc), Some(12));
        let shdoc = ReaderDoc {
            key: "k".into(), title: "t".into(), session: false,
            texts: vec!["a".into(), "b".into()],
            times: vec![(0.0, 2.0), (2.0, 4.0)],
        };
        snap.time_pos = 3.0;
        assert_eq!(current_paragraph(&snap, &shdoc), Some(1));
    }
}
