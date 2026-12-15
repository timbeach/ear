//! Removal that can be undone: the removed thing waits, in the shelf's
//! trash or as a kept resume point, until its Undo notice has gone.

use crate::shelf_panel::Pending;
use ear::session::ResumePoint;
use std::path::Path;

#[cfg_attr(not(test), expect(dead_code, reason = "the panel view uses this in the next commit"))]
/// The one removal waiting for its Undo, and whether another is under way.
#[derive(Default)]
pub struct Removal {
    pending: Option<Pending>,
    /// A removal has begun and its result has not come back yet.
    busy: bool,
}

#[cfg_attr(not(test), expect(dead_code, reason = "the panel view uses this in the next commit"))]
impl Removal {
    /// The key of the row the pending removal hides.
    pub fn hidden(&self) -> Option<String> {
        self.pending.as_ref().map(Pending::key)
    }

    /// Readies a new removal by finishing the pending one. False, doing
    /// nothing, while another removal has not come back.
    pub fn begin(&mut self, base: &Path) -> anyhow::Result<bool> {
        if self.busy {
            return Ok(false);
        }
        self.finish(base)?;
        self.busy = true;
        Ok(true)
    }

    /// The removal begun last was made; it waits for its Undo.
    pub fn done(&mut self, p: Pending) {
        self.busy = false;
        self.pending = Some(p);
    }

    /// The removal begun last failed: nothing was removed or hidden.
    pub fn failed(&mut self) {
        self.busy = false;
    }

    /// Puts the pending removal back. Returns what came back.
    pub fn undo(&mut self, base: &Path) -> anyhow::Result<Option<Pending>> {
        let Some(p) = self.pending.take() else { return Ok(None) };
        match &p {
            Pending::Shelf { slug, .. } => ear::shelf::restore_item(base, slug)?,
            Pending::Session { point } => ear::play::restore_resume(base, point.clone())?,
        }
        Ok(Some(p))
    }

    /// Makes the pending removal final: a shelf item's files are deleted. A
    /// session's place is already gone, so that needs nothing more.
    pub fn finish(&mut self, base: &Path) -> anyhow::Result<()> {
        match self.pending.take() {
            Some(Pending::Shelf { .. }) => ear::shelf::purge_trash(base),
            Some(Pending::Session { .. }) | None => Ok(()),
        }
    }
}

#[cfg_attr(not(test), expect(dead_code, reason = "the panel view uses this in the next commit"))]
/// Moves a shelf item into the trash. It may stop the player, so the desk
/// runs this off its UI thread.
pub fn trash(base: &Path, slug: &str) -> anyhow::Result<Pending> {
    let title = ear::shelf::trash_item(base, slug)?;
    Ok(Pending::Shelf { slug: slug.to_string(), title })
}

#[cfg_attr(not(test), expect(dead_code, reason = "the panel view uses this in the next commit"))]
/// Takes a session's saved place out of Continue.
pub fn forget(base: &Path, point: ResumePoint) -> anyhow::Result<Pending> {
    ear::play::clear_resume(base, &point.session)?;
    Ok(Pending::Session { point })
}

#[cfg_attr(not(test), expect(dead_code, reason = "the panel view uses this in the next commit"))]
/// At startup: deletes whatever a desk that quit without finishing left in
/// the trash. No removal can be pending in a desk that has just started.
pub fn clear_leftovers(base: &Path) -> anyhow::Result<()> {
    ear::shelf::purge_trash(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ear::session;

    fn put(base: &Path, slug: &str, title: &str) {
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

    #[test]
    fn a_second_removal_finishes_the_first_and_undo_brings_back_the_second() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        put(base, "a", "Book A");
        put(base, "b", "Book B");
        let mut r = Removal::default();

        assert!(r.begin(base).unwrap());
        r.done(trash(base, "a").unwrap());
        assert_eq!(r.hidden(), Some("shelf:a".to_string()));
        assert!(!on_shelf(base, "a") && in_trash(base, "a"), "waiting in the trash, not deleted");

        // B without waiting for A's notice to go
        assert!(r.begin(base).unwrap());
        assert!(!in_trash(base, "a") && !on_shelf(base, "a"), "A is gone for good");
        r.done(trash(base, "b").unwrap());
        assert!(in_trash(base, "b") && !on_shelf(base, "b"));

        let back = r.undo(base).unwrap();
        assert_eq!(back, Some(Pending::Shelf { slug: "b".into(), title: "Book B".into() }));
        assert!(on_shelf(base, "b") && !in_trash(base, "b"));
        assert_eq!(r.hidden(), None);

        // quitting with B removed deletes it
        assert!(r.begin(base).unwrap());
        r.done(trash(base, "b").unwrap());
        r.finish(base).unwrap();
        assert!(!on_shelf(base, "b") && !in_trash(base, "b"));
        assert_eq!(r.hidden(), None);
    }

    #[test]
    fn one_removal_at_a_time_and_a_failed_one_hides_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        put(base, "a", "Book A");
        let mut r = Removal::default();
        assert!(r.begin(base).unwrap());
        assert!(!r.begin(base).unwrap(), "a removal under way blocks another");
        assert!(trash(base, "missing").is_err());
        r.failed();
        assert_eq!(r.hidden(), None, "nothing hidden");
        assert!(r.begin(base).unwrap(), "free again");
        r.done(trash(base, "a").unwrap());
        assert_eq!(r.hidden(), Some("shelf:a".to_string()));
    }

    #[test]
    fn a_session_removal_keeps_its_place_until_finished() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let p = ResumePoint { session: "s1".into(), chunk_idx: 4, secs: 1.0, title: "Talk".into(), saved_at: 7 };
        let mut st = session::load_state(base);
        st.resume.push(p.clone());
        session::save_state(base, &st).unwrap();

        let mut r = Removal::default();
        assert!(r.begin(base).unwrap());
        r.done(forget(base, p.clone()).unwrap());
        assert_eq!(r.hidden(), Some("session:s1".to_string()));
        assert!(session::load_state(base).resume.is_empty());
        r.undo(base).unwrap();
        assert_eq!(session::load_state(base).resume, vec![p.clone()], "the same place, back");

        assert!(r.begin(base).unwrap());
        r.done(forget(base, p).unwrap());
        r.finish(base).unwrap();
        assert!(session::load_state(base).resume.is_empty());
        assert_eq!(r.hidden(), None);
    }

    #[test]
    fn startup_clears_a_trash_left_by_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        put(base, "a", "Book A");
        trash(base, "a").unwrap();
        assert!(in_trash(base, "a"));
        Removal::default().finish(base).unwrap();
        assert!(in_trash(base, "a"), "nothing pending: finish leaves the trash alone");
        clear_leftovers(base).unwrap();
        assert!(!in_trash(base, "a"));
    }
}
