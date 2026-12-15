//! The shelf panel on the left: New, then what is getting ready, what to
//! continue and what is on the shelf, as two-line rows.

use crate::data::{display_title, notice_title, ReaderDoc};
use crate::poll::{Phase, World};
use std::cmp::Reverse;

/// What a row stands for.
#[derive(Clone, PartialEq, Debug)]
pub enum RowKind {
    /// A shelf item being made; `failed` holds the reason it stopped.
    Render { failed: Option<String> },
    Session,
    Shelf,
}

/// One row of the panel, ready to draw.
#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    /// `render:<slug>`, `session:<id>` or `shelf:<slug>`.
    pub key: String,
    pub title: String,
    pub meta: String,
    /// How far along, 0 to 1, when there is a place to show.
    pub progress: Option<f32>,
    /// The item the player holds or is getting ready.
    pub now: bool,
    pub kind: RowKind,
}

/// The rows of each group, in the order they show.
#[derive(Default, Clone, PartialEq, Debug)]
pub struct Groups {
    pub getting_ready: Vec<Row>,
    pub cont: Vec<Row>,
    pub shelf: Vec<Row>,
}

#[cfg_attr(not(test), expect(dead_code, reason = "the panel view uses this in the next commit"))]
/// A length in words: "under a minute", "12 min", "1 h", "6 h 20 min".
pub fn fmt_dur(secs: f64) -> String {
    let secs = secs.max(0.0);
    if secs < 60.0 {
        return "under a minute".to_string();
    }
    let mins = ((secs / 60.0).round() as u64).max(1);
    match (mins / 60, mins % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

#[cfg_attr(not(test), expect(dead_code, reason = "the panel view uses this in the next commit"))]
/// A shelf item's second line: its length, or how far in and how much is left.
pub fn shelf_meta(duration: Option<f64>, pos: Option<f64>) -> String {
    match (duration, pos) {
        (None, None) => String::new(),
        (Some(d), None) => fmt_dur(d),
        (Some(d), Some(p)) => format!("{} in, {} left", fmt_dur(p), fmt_dur(d - p)),
        (None, Some(p)) => format!("{} in", fmt_dur(p)),
    }
}

/// A session's second line and progress, at paragraph `idx` of `total`.
fn session_meta(idx: usize, total: usize) -> (String, Option<f32>) {
    if total == 0 {
        return (format!("\u{b6} {}", idx + 1), None);
    }
    let n = (idx + 1).min(total);
    (format!("\u{b6} {n} of {total}"), Some(n as f32 / total as f32))
}

fn fraction(pos: f64, duration: Option<f64>) -> Option<f32> {
    duration.filter(|d| *d > 0.0).map(|d| (pos / d).clamp(0.0, 1.0) as f32)
}

/// The item the player holds, is getting ready or has just finished. An
/// item named by an old state that the player does not hold is not loaded.
fn loaded(world: &World) -> Option<&ReaderDoc> {
    world.doc.as_deref().filter(|_| world.phase != Phase::Nothing)
}

fn doc_key(d: &ReaderDoc) -> String {
    if d.session {
        format!("session:{}", d.key)
    } else {
        format!("shelf:{}", d.key)
    }
}

/// The loaded item's row, from what the player says now.
fn now_row(world: &World, d: &ReaderDoc) -> Row {
    let lib = &world.lib;
    if d.session {
        let saved = lib.resume.iter().find(|r| r.session == d.key).map(|r| r.chunk_idx);
        let idx = world.current.or(saved).unwrap_or(0);
        let (meta, progress) = session_meta(idx, d.texts.len());
        Row {
            key: doc_key(d),
            title: display_title(&d.title),
            meta,
            progress: progress.or(Some(0.0)),
            now: true,
            kind: RowKind::Session,
        }
    } else {
        let item = lib.shelf.iter().find(|s| s.slug == d.key);
        let duration = item.and_then(|s| s.duration).or(d.total_secs);
        // The player's time while it holds the item, else the saved place.
        let pos = if world.snap.mpv_up && world.snap.pos >= 0 {
            Some(world.snap.time_pos)
        } else {
            item.and_then(|s| s.resume_secs)
        };
        let title = item.map_or(d.title.as_str(), |s| s.title.as_str());
        Row {
            key: doc_key(d),
            title: display_title(title),
            meta: shelf_meta(duration, pos),
            progress: Some(pos.and_then(|p| fraction(p, duration)).unwrap_or(0.0)),
            now: true,
            kind: RowKind::Shelf,
        }
    }
}

/// Sorts newest first by `at`, then by title, then by key, so rows with
/// the same time never swap places between looks.
fn sort_rows(rows: &mut [(u64, Row)]) {
    rows.sort_by(|(a_at, a), (b_at, b)| {
        (Reverse(*a_at), a.title.to_lowercase(), &a.key).cmp(&(Reverse(*b_at), b.title.to_lowercase(), &b.key))
    });
}

#[cfg_attr(not(test), expect(dead_code, reason = "the panel view uses this in the next commit"))]
/// The panel's rows from one look at the world, leaving out the row whose
/// key is `hidden` (one being removed).
pub fn groups(world: &World, hidden: Option<&str>) -> Groups {
    let lib = &world.lib;
    let shown = |r: &Row| hidden != Some(r.key.as_str());

    let getting_ready = lib
        .rendering
        .iter()
        .map(|j| {
            let failed = j.stalled.then(|| {
                j.error.clone().filter(|e| !e.trim().is_empty())
                    .unwrap_or_else(|| "It stopped without saying why.".to_string())
            });
            let meta = if failed.is_some() {
                "Stopped part way.".to_string()
            } else {
                format!("{} of {} paragraphs", j.done, j.total)
            };
            Row {
                key: format!("render:{}", j.slug),
                title: display_title(&j.title),
                meta,
                progress: (j.total > 0).then(|| (j.done as f32 / j.total as f32).min(1.0)),
                now: false,
                kind: RowKind::Render { failed },
            }
        })
        .filter(shown)
        .collect();

    let now = loaded(world);
    let now_key = now.map(doc_key);
    let not_now = |key: &str| now_key.as_deref() != Some(key);

    let mut saved: Vec<(u64, Row)> = Vec::new();
    for r in &lib.resume {
        let key = format!("session:{}", r.session);
        if not_now(&key) {
            let (meta, progress) = session_meta(r.chunk_idx, r.total);
            let row = Row { key, title: display_title(&r.title), meta, progress, now: false, kind: RowKind::Session };
            saved.push((r.saved_at, row));
        }
    }
    let mut fresh: Vec<(u64, Row)> = Vec::new();
    for s in &lib.shelf {
        let key = format!("shelf:{}", s.slug);
        if !not_now(&key) {
            continue;
        }
        let title = display_title(&s.title);
        match s.resume_secs {
            Some(pos) => {
                let meta = shelf_meta(s.duration, Some(pos));
                let progress = Some(fraction(pos, s.duration).unwrap_or(0.0));
                saved.push((s.resume_at, Row { key, title, meta, progress, now: false, kind: RowKind::Shelf }));
            }
            None => {
                let meta = s.duration.map(fmt_dur).unwrap_or_default();
                fresh.push((s.created_at, Row { key, title, meta, progress: None, now: false, kind: RowKind::Shelf }));
            }
        }
    }
    sort_rows(&mut saved);
    sort_rows(&mut fresh);

    let cont = now
        .map(|d| now_row(world, d))
        .into_iter()
        .chain(saved.into_iter().map(|(_, r)| r))
        .filter(shown)
        .collect();
    let shelf = fresh.into_iter().map(|(_, r)| r).filter(shown).collect();
    Groups { getting_ready, cont, shelf }
}

/// A removal waiting for its Undo notice to go.
#[derive(Clone, PartialEq, Debug)]
pub enum Pending {
    /// A shelf item, moved into the shelf's trash.
    Shelf { slug: String, title: String },
    /// A session's saved place, taken out of Continue.
    Session { point: ear::session::ResumePoint },
}

#[cfg_attr(not(test), expect(dead_code, reason = "the panel view uses this in the next commit"))]
impl Pending {
    /// The key of the row it hides.
    pub fn key(&self) -> String {
        match self {
            Pending::Shelf { slug, .. } => format!("shelf:{slug}"),
            Pending::Session { point } => format!("session:{}", point.session),
        }
    }

    /// What its notice says.
    pub fn notice_text(&self) -> String {
        match self {
            Pending::Shelf { title, .. } => format!("Removed {}.", notice_title(title)),
            Pending::Session { point } => format!("Removed {} from Continue.", notice_title(&point.title)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{Library, RenderJob, ReaderDoc, ResumeRow, ShelfItem, Snapshot};
    use crate::poll::{Phase, World};
    use ear::session::{ResumePoint, State};
    use std::sync::Arc;

    fn item(slug: &str, title: &str, created_at: u64, pos: Option<(f64, u64)>) -> ShelfItem {
        ShelfItem {
            slug: slug.into(),
            title: title.into(),
            resume_secs: pos.map(|p| p.0),
            has_sidecar: true,
            duration: Some(600.0),
            created_at,
            resume_at: pos.map_or(0, |p| p.1),
        }
    }

    fn point(id: &str, title: &str, chunk_idx: usize, total: usize, saved_at: u64) -> ResumeRow {
        let point = ResumePoint { session: id.into(), chunk_idx, secs: 0.0, title: title.into(), saved_at };
        ResumeRow { session: id.into(), title: title.into(), chunk_idx, total, saved_at, point }
    }

    /// Shelf items a to e, two sessions with a saved place, one render, and
    /// shelf item b loaded and playing.
    fn world() -> World {
        let lib = Library {
            rendering: vec![RenderJob {
                slug: "r".into(), title: "Render".into(), done: 12, total: 40, stalled: false, error: None,
            }],
            shelf: vec![
                item("a", "Aspen", 10, None),
                item("b", "Birch", 30, None),
                item("c", "Cedar", 5, Some((60.0, 100))),
                item("d", "Delta", 6, Some((30.0, 0))),
                item("e", "Echo", 7, Some((30.0, 0))),
            ],
            resume: vec![point("s1", "Zed", 2, 10, 200), point("s2", "Alpha", 0, 4, 0)],
        };
        let mut state = State::default();
        state.active_shelf = Some("b".into());
        let mut snap = Snapshot::player_down(state);
        snap.mpv_up = true;
        snap.pos = 0;
        snap.time_pos = 90.0;
        let doc = ReaderDoc {
            key: "b".into(), title: "Birch".into(), session: false,
            texts: vec!["one".to_string(), "two".to_string()].into(),
            times: vec![(0.0, 300.0), (300.0, 600.0)], kinds: Vec::new(), chars: vec![3, 3],
            durations: vec![Some(300.0), Some(300.0)], total_secs: Some(600.0), source: String::new(),
        };
        World { snap, lib, doc: Some(Arc::new(doc)), current: Some(0), phase: Phase::Playing }
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(fmt_dur(20.0), "under a minute");
        assert_eq!(fmt_dur(89.0), "1 min");
        assert_eq!(fmt_dur(180.0), "3 min");
        assert_eq!(fmt_dur(3600.0), "1 h");
        assert_eq!(fmt_dur(6720.0), "1 h 52 min");
        assert_eq!(shelf_meta(Some(6720.0), None), "1 h 52 min");
        assert_eq!(shelf_meta(Some(25860.0), Some(3060.0)), "51 min in, 6 h 20 min left");
        assert_eq!(shelf_meta(None, Some(3060.0)), "51 min in");
        assert_eq!(shelf_meta(None, None), "");
    }

    #[test]
    fn groups_sort_stably_and_put_the_loaded_item_first() {
        let w = world();
        let g = groups(&w, None);
        assert_eq!(g.getting_ready.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["render:r"]);
        assert_eq!(g.getting_ready[0].meta, "12 of 40 paragraphs");
        assert_eq!(g.cont.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
            ["shelf:b", "session:s1", "shelf:c", "session:s2", "shelf:d", "shelf:e"],
            "loaded first, then newest saved; the three with no timestamp fall back to title order");
        assert!(g.cont[0].now && g.cont[1..].iter().all(|r| !r.now));
        assert_eq!(g.cont[1].meta, "¶ 3 of 10");
        assert_eq!(g.shelf.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["shelf:a"]);
        assert_eq!(groups(&w, None), g, "same world, same order");

        let hidden = groups(&w, Some("shelf:c"));
        assert!(hidden.cont.iter().all(|r| r.key != "shelf:c"));
    }
}
