//! Removals that can be undone. A removed thing waits, in the shelf's trash
//! or as a kept place, until its Undo notice has gone. This decides what
//! happens when; the work itself (`Step::run`) takes the state lock and may
//! stop the player, so the desk runs each step on a background thread, one
//! at a time.

use crate::data::notice_title;
use crate::shelf_panel::Gone;
use ear::continued::{self, Item, Place};
use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

/// A removal asked for.
#[derive(Clone, PartialEq, Debug)]
pub enum Ask {
    /// Take a shelf item off the shelf.
    Trash { slug: String },
    /// Take one item out of Continue, stopping it if it is loaded. `seen` is
    /// where the desk shows a loaded one to be.
    Leave { item: Item, title: String, seen: Option<Place> },
    /// Take all of these out of Continue; none is the item loaded in `activation`.
    Clear { items: Vec<Item>, activation: u64 },
}

impl Ask {
    /// What it is about: two with the same are one removal asked for twice.
    fn about(&self) -> String {
        match self {
            Ask::Trash { slug } => format!("trash {slug}"),
            Ask::Leave { item, .. } => format!("leave {}", row_key(item)),
            Ask::Clear { .. } => "clear".to_string(),
        }
    }
}

/// A removal made, waiting for its Undo notice to go.
#[derive(Clone, PartialEq, Debug)]
pub enum Pending {
    /// A shelf item, moved into the shelf's trash.
    Shelf { slug: String, title: String },
    /// One item taken out of Continue at epoch second `at`.
    Left { place: Place, title: String, at: u64 },
    /// Several taken out of Continue together.
    Cleared { places: Vec<Place>, at: u64 },
}

impl Pending {
    /// What its notice says.
    pub fn notice_text(&self) -> String {
        match self {
            Pending::Shelf { title, .. } | Pending::Left { place: Place::Session(_), title, .. } => {
                format!("Removed {}.", notice_title(title))
            }
            // It is still on the shelf, so say what it was removed from.
            Pending::Left { title, .. } => format!("Removed {} from Continue.", notice_title(title)),
            Pending::Cleared { places, .. } => format!("Cleared {} from Continue.", places.len()),
        }
    }

    /// Whether it removed the row `key`.
    pub fn removed(&self, key: &str) -> bool {
        match self {
            Pending::Shelf { slug, .. } => key.strip_prefix("shelf:") == Some(slug),
            Pending::Left { place, .. } => place_key(place) == key,
            Pending::Cleared { places, .. } => places.iter().any(|p| place_key(p) == key),
        }
    }

    fn gone(&self) -> Gone {
        let left = |p: &Place, at: u64| (place_key(p), at);
        match self {
            Pending::Shelf { slug, .. } => Gone { trashed: vec![format!("shelf:{slug}")], left: Vec::new() },
            Pending::Left { place, at, .. } => Gone { trashed: Vec::new(), left: vec![left(place, *at)] },
            Pending::Cleared { places, at } => {
                Gone { trashed: Vec::new(), left: places.iter().map(|p| left(p, *at)).collect() }
            }
        }
    }

    fn put_back(&self, base: &Path) -> anyhow::Result<()> {
        match self {
            Pending::Shelf { slug, .. } => ear::shelf::restore_item(base, slug).map(|_| ()),
            Pending::Left { place, .. } => continued::restore(base, std::slice::from_ref(place)),
            Pending::Cleared { places, .. } => continued::restore(base, places),
        }
    }

    /// Makes it final: a shelf item's files are deleted, and sessions are
    /// left to ordinary pruning.
    fn settle(&self, base: &Path) -> anyhow::Result<()> {
        match self {
            Pending::Shelf { .. } => ear::shelf::purge_trash(base),
            Pending::Left { .. } | Pending::Cleared { .. } => continued::settle(base),
        }
    }
}

/// The key of the row an item has in the shelf panel.
pub fn row_key(item: &Item) -> String {
    match item {
        Item::Session(id) => format!("session:{id}"),
        Item::Shelf(slug) => format!("shelf:{slug}"),
    }
}

fn place_key(p: &Place) -> String {
    match p {
        Place::Session(r) => format!("session:{}", r.session),
        Place::Shelf { slug, .. } => format!("shelf:{slug}"),
    }
}

/// One piece of work for a background thread.
pub enum Step {
    /// At startup: what a desk that quit without finishing left behind is
    /// final now, and what was not touched for this many days leaves Continue.
    Start { continue_days: u64 },
    /// Make the removal before final, then make this one.
    Remove { ask: Ask, before: Option<Pending> },
    Undo(Pending),
    Settle(Pending),
}

/// A removal that was made.
#[derive(Debug)]
pub struct Made {
    pub pending: Pending,
    /// The player did not take the stop, and why: it may still be heard.
    pub not_stopped: Option<String>,
}

/// How a step ended; errors in the engine's own words.
#[derive(Debug)]
pub enum Ended {
    Quietly(Result<(), String>),
    /// `None`: there was nothing left to remove.
    Removed(Result<Option<Made>, String>),
    Undone(Pending, Result<(), String>),
}

impl Step {
    pub fn run(self, base: &Path) -> Ended {
        let words = |e: anyhow::Error| format!("{e:#}");
        match self {
            Step::Start { continue_days } => {
                let left = ear::shelf::purge_trash(base).and_then(|()| continued::settle(base));
                Ended::Quietly(left.and(continued::expire(base, continue_days).map(|_| ())).map_err(words))
            }
            Step::Remove { ask, before } => {
                let settled = before.map_or(Ok(()), |p| p.settle(base));
                Ended::Removed(settled.and_then(|()| remove(base, ask)).map_err(words))
            }
            Step::Undo(p) => {
                let r = p.put_back(base).map_err(words);
                Ended::Undone(p, r)
            }
            Step::Settle(p) => Ended::Quietly(p.settle(base).map_err(words)),
        }
    }

    /// How it ended if it stopped part way in a panic.
    pub fn cut_short(&self) -> Ended {
        let e = || Err("the job stopped unexpectedly (a panic)".to_string());
        match self {
            Step::Start { .. } | Step::Settle(_) => Ended::Quietly(e()),
            Step::Remove { .. } => Ended::Removed(e().map(|()| None)),
            Step::Undo(p) => Ended::Undone(p.clone(), e()),
        }
    }
}

fn remove(base: &Path, ask: Ask) -> anyhow::Result<Option<Made>> {
    let made = |pending| Made { pending, not_stopped: None };
    Ok(match ask {
        Ask::Trash { slug } => {
            let title = ear::shelf::trash_item(base, &slug)?;
            Some(made(Pending::Shelf { slug, title }))
        }
        Ask::Leave { item, title, seen } => {
            let continued::Removed { place, not_stopped } = continued::remove(base, &item, seen)?;
            let title = if let Place::Session(p) = &place { p.title.clone() } else { title };
            Some(Made { pending: Pending::Left { place, title, at: crate::jobs::now_epoch() }, not_stopped })
        }
        Ask::Clear { items, activation } => {
            let places = continued::clear(base, &items, activation)?;
            (!places.is_empty()).then(|| made(Pending::Cleared { places, at: crate::jobs::now_epoch() }))
        }
    })
}

/// What the desk says after a step.
#[derive(Clone, PartialEq, Debug)]
pub enum Say {
    Nothing,
    /// Offer Undo for the removal now pending, in these words.
    Offer(String),
    /// As `Offer`, but the player did not stop, for this reason.
    OfferNotStopped(String, String),
    /// Undo failed; it is still pending and can be tried again.
    UndoFailed(String),
    Failed(String),
}

/// How long a row stays left out once its removal is final: longer than the
/// poller takes to read the library again.
const LATELY: Duration = Duration::from_secs(3);

/// The one removal waiting for its Undo, the step under way, and what was
/// asked for meanwhile.
#[derive(Default)]
pub struct Removal {
    pending: Option<Pending>,
    /// A step runs on a background thread. For a removal, what it is about.
    running: Option<String>,
    /// That step is an Undo.
    undoing: bool,
    waiting: VecDeque<Ask>,
    /// Rows gone for good that the last look at the library may still have.
    lately: Vec<(Gone, Instant)>,
}

impl Removal {
    /// The step to run as the desk starts. What is asked for before it ends waits.
    pub fn start(&mut self, continue_days: u64) -> Step {
        self.running = Some(String::new());
        Step::Start { continue_days }
    }

    /// What to leave out of the rows.
    pub fn gone(&self) -> Gone {
        let mut out = self.pending.as_ref().map(Pending::gone).unwrap_or_default();
        for (g, _) in self.lately.iter().filter(|(_, since)| since.elapsed() < LATELY) {
            out.trashed.extend(g.trashed.iter().cloned());
            out.left.extend(g.left.iter().cloned());
        }
        out
    }

    /// Leaves out the row of an item that has just left Continue some other way.
    pub fn moved(&mut self, item: &Item) {
        self.hide(Gone { trashed: Vec::new(), left: vec![(row_key(item), crate::jobs::now_epoch())] });
    }

    fn hide(&mut self, g: Gone) {
        self.lately.retain(|(_, since)| since.elapsed() < LATELY);
        self.lately.push((g, Instant::now()));
    }

    /// Whether this same removal is under way or waiting its turn already,
    /// as after a double click.
    pub fn has(&self, ask: &Ask) -> bool {
        let about = ask.about();
        // What waits with nothing under way was held back by an Undo that
        // failed: asking again gets it going.
        self.running.as_ref().is_some_and(|r| *r == about || self.waits(&about))
    }

    fn waits(&self, about: &str) -> bool {
        self.waiting.iter().any(|a| a.about() == about)
    }

    /// Whether an Undo is under way.
    pub fn undoing(&self) -> bool {
        self.undoing
    }

    /// Asks for a removal, which makes the pending one final. The step to
    /// run now, or `None` when it waits for the one under way.
    pub fn ask(&mut self, ask: Ask) -> Option<Step> {
        if !self.waits(&ask.about()) {
            self.waiting.push_back(ask);
        }
        self.next()
    }

    fn next(&mut self) -> Option<Step> {
        if self.running.is_some() {
            return None;
        }
        let ask = self.waiting.pop_front()?;
        self.running = Some(ask.about());
        let before = self.pending.take();
        if let Some(p) = &before {
            self.hide(p.gone());
        }
        Some(Step::Remove { ask, before })
    }

    /// Undo was pressed.
    pub fn undo(&mut self) -> Option<Step> {
        let p = self.pending.take()?;
        self.running.get_or_insert_default();
        self.undoing = true;
        Some(Step::Undo(p))
    }

    /// The Undo notice has gone: its removal is final.
    pub fn finish(&mut self) -> Option<Step> {
        let p = self.pending.take()?;
        self.running.get_or_insert_default();
        self.hide(p.gone());
        Some(Step::Settle(p))
    }

    /// Takes in how the step under way ended: what to say, and the step to
    /// run next if something waited. After an Undo that failed nothing is
    /// next: that would make final what the person asked to have back. What
    /// waits goes on once this one is settled either way.
    pub fn ended(&mut self, e: Ended) -> (Say, Option<Step>) {
        self.running = None;
        self.undoing = false;
        let say = match e {
            Ended::Quietly(Ok(())) | Ended::Removed(Ok(None)) | Ended::Undone(_, Ok(())) => Say::Nothing,
            Ended::Quietly(Err(raw)) | Ended::Removed(Err(raw)) => Say::Failed(raw),
            Ended::Removed(Ok(Some(Made { pending, not_stopped }))) => {
                let text = pending.notice_text();
                self.pending = Some(pending);
                match not_stopped {
                    Some(why) => Say::OfferNotStopped(text, why),
                    None => Say::Offer(text),
                }
            }
            Ended::Undone(p, Err(raw)) => {
                self.pending = Some(p);
                return (Say::UndoFailed(raw), None);
            }
        };
        let next = self.next();
        // The next removal makes this one final: its Undo is never offered.
        match say {
            Say::Offer(_) if next.is_some() => (Say::Nothing, next),
            say => (say, next),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ear::session::{self, ResumePoint};

    fn put(base: &Path, slug: &str, title: &str) {
        crate::testing::no_real_player();
        std::fs::create_dir_all(base.join("shelf")).unwrap();
        std::fs::write(base.join(format!("shelf/{slug}.ogg")), b"x").unwrap();
        std::fs::write(base.join(format!("shelf/{slug}.json")), format!(r#"{{"title":"{title}","paragraphs":[]}}"#))
            .unwrap();
    }

    fn on_shelf(base: &Path, slug: &str) -> bool {
        base.join(format!("shelf/{slug}.ogg")).exists() && base.join(format!("shelf/{slug}.json")).exists()
    }

    fn in_trash(base: &Path, slug: &str) -> bool {
        base.join(format!("shelf/.trash/{slug}.ogg")).exists()
    }

    fn trash(slug: &str) -> Ask {
        Ask::Trash { slug: slug.into() }
    }

    fn leave(id: &str) -> Ask {
        Ask::Leave { item: Item::Session(id.into()), title: String::new(), seen: None }
    }

    fn point(id: &str) -> ResumePoint {
        ResumePoint { session: id.into(), chunk_idx: 4, secs: 1.0, title: format!("Talk {id}."), saved_at: 7 }
    }

    /// Runs a step and everything that waited for it; what was said last.
    fn run(r: &mut Removal, base: &Path, step: Option<Step>) -> Say {
        let (mut step, mut said) = (step, Say::Nothing);
        while let Some(s) = step {
            (said, step) = r.ended(s.run(base));
        }
        said
    }

    fn remove(r: &mut Removal, base: &Path, ask: Ask) -> Say {
        let step = r.ask(ask);
        run(r, base, step)
    }

    #[test]
    fn a_second_removal_finishes_the_first_and_undo_brings_back_the_second() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        put(base, "a", "Book A");
        put(base, "b", "Book B");
        let mut r = Removal::default();

        assert_eq!(remove(&mut r, base, trash("a")), Say::Offer("Removed Book A.".into()));
        assert_eq!(r.gone().trashed, ["shelf:a"]);
        assert!(!on_shelf(base, "a") && in_trash(base, "a"), "waiting in the trash, not deleted");

        // B without waiting for A's notice to go
        remove(&mut r, base, trash("b"));
        assert!(!in_trash(base, "a") && !on_shelf(base, "a"), "A is gone for good");
        assert!(in_trash(base, "b") && !on_shelf(base, "b"));
        assert_eq!(r.gone().trashed, ["shelf:b", "shelf:a"], "A's row does not come back while the library is read again");

        let step = r.undo();
        assert_eq!(run(&mut r, base, step), Say::Nothing);
        assert!(on_shelf(base, "b") && !in_trash(base, "b"));
        assert_eq!(r.gone().trashed, ["shelf:a"]);

        // the notice goes with B removed: B is deleted
        remove(&mut r, base, trash("b"));
        let step = r.finish();
        run(&mut r, base, step);
        assert!(!on_shelf(base, "b") && !in_trash(base, "b"));
        assert!(r.finish().is_none() && r.undo().is_none());
    }

    #[test]
    fn what_is_asked_for_meanwhile_waits_its_turn_and_a_double_click_counts_once() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        put(base, "a", "Book A");
        put(base, "b", "Book B");
        put(base, "c", "Book C");
        let mut r = Removal::default();
        // Even while the desk is still starting.
        let start = r.start(7);
        assert!(r.ask(trash("a")).is_none() && r.has(&trash("a")) && !r.has(&trash("b")));
        let (_, step) = r.ended(start.run(base));
        assert!(r.has(&trash("a")), "under way now");
        assert!(r.ask(trash("b")).is_none());
        assert_eq!(run(&mut r, base, step), Say::Offer("Removed Book B.".into()), "only the last can be undone");
        assert!(!on_shelf(base, "a") && !in_trash(base, "a") && in_trash(base, "b"));
        assert!(on_shelf(base, "c"));
    }

    #[test]
    fn a_failed_removal_hides_nothing_and_blocks_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        put(base, "a", "Book A");
        let mut r = Removal::default();
        assert!(matches!(remove(&mut r, base, trash("missing")), Say::Failed(_)));
        assert_eq!(r.gone(), Gone::default());
        let step = r.ask(trash("a")).unwrap();
        assert!(matches!(r.ended(step.cut_short()).0, Say::Failed(_)), "a panic is a failure too");
        assert_eq!(remove(&mut r, base, trash("a")), Say::Offer("Removed Book A.".into()));
    }

    #[test]
    fn a_session_removal_keeps_its_place_until_finished() {
        crate::testing::no_real_player();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        session::update_state(base, |st| st.resume.push(point("s1"))).unwrap();
        let mut r = Removal::default();
        assert_eq!(remove(&mut r, base, leave("s1")), Say::Offer("Removed Talk s1.".into()));
        assert_eq!(r.gone().left[0].0, "session:s1");
        assert!(session::load_state(base).resume.is_empty());
        let step = r.undo();
        run(&mut r, base, step);
        assert_eq!(session::load_state(base).resume, vec![point("s1")], "the same place, back");

        remove(&mut r, base, leave("s1"));
        assert_eq!(session::load_state(base).undoable, ["s1"]);
        let step = r.finish();
        run(&mut r, base, step);
        let st = session::load_state(base);
        assert!(st.resume.is_empty() && st.undoable.is_empty());
    }

    #[test]
    fn a_shelf_item_taken_out_of_continue_is_said_to_be_that() {
        crate::testing::no_real_player();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        put(base, "a", "Book A");
        session::update_state(base, |st| st.shelf_resume.insert("a".into(), 60.0)).unwrap();
        let mut r = Removal::default();
        let ask = Ask::Leave { item: Item::Shelf("a".into()), title: "Book A".into(), seen: None };
        assert_eq!(remove(&mut r, base, ask), Say::Offer("Removed Book A from Continue.".into()));
        assert!(on_shelf(base, "a"));
        assert!(r.gone().trashed.is_empty(), "its row on the shelf shows");
    }

    #[test]
    fn clearing_is_one_removal_with_one_undo() {
        crate::testing::no_real_player();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        session::update_state(base, |st| st.resume = vec![point("s1"), point("s2"), point("s3")]).unwrap();
        let mut r = Removal::default();
        let clear = |ids: &[&str]| Ask::Clear { items: ids.iter().map(|i| Item::Session(i.to_string())).collect(), activation: 0 };
        assert_eq!(remove(&mut r, base, clear(&["s1", "s3"])), Say::Offer("Cleared 2 from Continue.".into()));
        assert_eq!(session::load_state(base).resume, vec![point("s2")]);
        let step = r.undo();
        run(&mut r, base, step);
        assert_eq!(session::load_state(base).resume.len(), 3);
        assert_eq!(remove(&mut r, base, clear(&["gone"])), Say::Nothing, "nothing there, nothing to say");
    }

    #[test]
    fn an_undo_that_fails_keeps_the_removal_pending() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        put(base, "a", "Book A");
        let mut r = Removal::default();
        remove(&mut r, base, trash("a"));
        // the audio goes missing from the trash: nothing can be put back
        std::fs::rename(base.join("shelf/.trash/a.ogg"), base.join("aside.ogg")).unwrap();
        let step = r.undo();
        assert!(matches!(run(&mut r, base, step), Say::UndoFailed(_)));
        assert_eq!(r.gone().trashed, ["shelf:a"], "still pending, nothing purged");
        assert!(base.join("shelf/.trash/a.json").exists());
        std::fs::rename(base.join("aside.ogg"), base.join("shelf/.trash/a.ogg")).unwrap();
        let step = r.undo();
        assert_eq!(run(&mut r, base, step), Say::Nothing, "Undo again works");
        assert!(on_shelf(base, "a"));
    }

    #[test]
    fn an_undo_that_fails_is_not_made_final_by_what_waited() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        put(base, "a", "Book A");
        put(base, "b", "Book B");
        let mut r = Removal::default();
        remove(&mut r, base, trash("a"));
        std::fs::rename(base.join("shelf/.trash/a.ogg"), base.join("aside.ogg")).unwrap();
        let undo = r.undo().unwrap();
        assert!(r.undoing());
        assert!(r.ask(trash("b")).is_none(), "asked for while the Undo runs");
        let (say, next) = r.ended(undo.run(base));
        assert!(matches!(say, Say::UndoFailed(_)) && next.is_none() && !r.undoing());
        assert_eq!(r.gone().trashed, ["shelf:a"], "still pending");
        assert!(base.join("shelf/.trash/a.json").exists() && on_shelf(base, "b"));
        // Undo again works, and then B has its turn.
        std::fs::rename(base.join("aside.ogg"), base.join("shelf/.trash/a.ogg")).unwrap();
        let step = r.undo();
        assert_eq!(run(&mut r, base, step), Say::Offer("Removed Book B.".into()));
        assert!(on_shelf(base, "a") && in_trash(base, "b"));
    }

    #[test]
    fn pressing_a_held_back_removal_again_makes_it_once() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        put(base, "a", "Book A");
        put(base, "b", "Book B");
        let mut r = Removal::default();
        remove(&mut r, base, trash("a"));
        let undo = r.undo().unwrap();
        assert!(r.ask(trash("b")).is_none() && r.has(&trash("b")));
        assert!(r.ended(undo.cut_short()).1.is_none());
        assert!(!r.has(&trash("b")));
        assert_eq!(remove(&mut r, base, trash("b")), Say::Offer("Removed Book B.".into()));
        assert!(r.waiting.is_empty());
    }

    #[test]
    fn a_player_that_did_not_stop_is_said_even_when_more_waits() {
        let mut r = Removal::default();
        let made = || Ended::Removed(Ok(Some(Made {
            pending: Pending::Left { place: Place::Session(point("s1")), title: "Talk s1".into(), at: 9 },
            not_stopped: Some("timed out".into()),
        })));
        r.ask(leave("s1")).unwrap();
        let said = Say::OfferNotStopped("Removed Talk s1.".into(), "timed out".into());
        assert_eq!(r.ended(made()).0, said);
        r.ask(leave("s1")).unwrap();
        r.ask(leave("s2"));
        let (say, next) = r.ended(made());
        assert_eq!(say, said);
        assert!(next.is_some());
    }

    #[test]
    fn starting_clears_what_a_crash_left_and_what_has_expired() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        put(base, "a", "Book A");
        ear::shelf::trash_item(base, "a").unwrap();
        let fresh = ResumePoint { saved_at: crate::jobs::now_epoch(), ..point("fresh") };
        session::update_state(base, |st| {
            st.resume = vec![point("old"), fresh.clone()];
            st.undoable = vec!["s9".into()];
        })
        .unwrap();
        let mut r = Removal::default();
        let step = r.start(7);
        assert_eq!(run(&mut r, base, Some(step)), Say::Nothing);
        assert!(!in_trash(base, "a"));
        let st = session::load_state(base);
        assert_eq!(st.resume, vec![fresh]);
        assert!(st.undoable.is_empty());
    }
}
