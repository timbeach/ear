//! Managing Continue: taking items out of it, putting them back, and
//! letting what nobody touches fall out on its own. Only places are removed
//! here, never text or audio: a session without a place is left to
//! `prune_sessions`, and a shelf item stays on the shelf.

use crate::mpv::Mpv;
use crate::play;
use crate::session::{self, ResumePoint, State};
use anyhow::{bail, Result};
use std::path::Path;

/// Something Continue can list.
#[derive(Clone, PartialEq, Debug)]
pub enum Item {
    /// A session, by id.
    Session(String),
    /// A shelf item listened to part way, by slug.
    Shelf(String),
}

/// A place taken out of Continue: what `restore` needs to put it back.
#[derive(Clone, PartialEq, Debug)]
pub enum Place {
    Session(ResumePoint),
    Shelf { slug: String, secs: f64, saved_at: u64 },
}

/// What `remove` did.
#[derive(Clone, PartialEq, Debug)]
pub struct Removed {
    pub place: Place,
    /// It was the loaded item, and the player did not take the stop: why. It
    /// may still be heard.
    pub not_stopped: Option<String>,
}

fn is_active(st: &State, item: &Item) -> bool {
    match item {
        Item::Session(id) => st.active_session.as_ref() == Some(id),
        Item::Shelf(slug) => st.active_shelf.as_ref() == Some(slug),
    }
}

/// Takes the saved place of `item` out of the state. A session taken out is
/// noted, so its files outlive the time in which it can be put back.
fn take(st: &mut State, item: &Item) -> Option<Place> {
    match item {
        Item::Session(id) => {
            let i = st.resume.iter().position(|r| &r.session == id)?;
            Some(Place::Session(st.resume.remove(i)))
        }
        Item::Shelf(slug) => {
            let secs = st.shelf_resume.remove(slug)?;
            let saved_at = st.shelf_resume_at.remove(slug).unwrap_or(0);
            Some(Place::Shelf { slug: slug.clone(), secs, saved_at })
        }
    }
}

fn keep_files(st: &mut State, place: &Place) {
    if let Place::Session(p) = place {
        if !st.undoable.contains(&p.session) {
            st.undoable.push(p.session.clone());
        }
    }
}

/// Takes one item out of Continue and returns its place. The loaded item is
/// stopped too, and its place is the one the player had reached. `seen` is
/// the place to go by when neither the player nor the state has one, as for
/// an item just heard to its end.
pub fn remove(base: &Path, item: &Item, seen: Option<Place>) -> Result<Removed> {
    remove_with(base, item, seen, || Mpv::connect().ok())
}

/// `remove` with the player given; it is asked for only when the item is
/// the active one.
///
/// The player is read first, then the state lets go of the item, then the
/// player is stopped, each step outside the lock but the middle one. The
/// state goes before the stop, as in `stop_at`: a synthesis loop still
/// running then has nothing to feed, and nothing takes the sudden silence
/// for the item having ended.
fn remove_with(base: &Path, item: &Item, seen: Option<Place>, player: impl Fn() -> Option<Mpv>) -> Result<Removed> {
    let before = session::load_state(base);
    let mpv = if is_active(&before, item) { player() } else { None };
    let live = mpv.as_ref().and_then(|m| live_place(base, m, &before, item));
    let removed = session::update_state(base, |st| {
        let active = is_active(st, item);
        let saved = take(st, item);
        let place = live.filter(|_| active && st.activation == before.activation).or(saved).or(seen)?;
        if active {
            session::activate(st, None, None);
        }
        keep_files(st, &place);
        Some((place, active))
    })?;
    let Some((place, active)) = removed else { bail!("no resume point for that session") };
    // It may have become the active one only after the first look.
    let mpv = if active { mpv.or_else(player) } else { None };
    // A player that has gone since plays nothing, which is what was wanted.
    let failed = mpv.and_then(|m| m.stop().err().filter(|_| m.is_up()));
    Ok(Removed { place, not_stopped: failed.map(|e| format!("{e:#}")) })
}

/// Where the player is in the active item, if it holds it.
fn live_place(base: &Path, mpv: &Mpv, st: &State, item: &Item) -> Option<Place> {
    let saved_at = session::now_epoch();
    match item {
        Item::Session(id) => {
            let m = session::load_manifest(base, id).ok()?;
            let (chunk_idx, secs) = play::session_position(base, mpv, st, &m)?;
            Some(Place::Session(ResumePoint { session: id.clone(), chunk_idx, secs, title: m.title, saved_at }))
        }
        Item::Shelf(slug) => {
            let secs = play::shelf_position(base, mpv, slug)?;
            Some(Place::Shelf { slug: slug.clone(), secs, saved_at })
        }
    }
}

/// Takes several items out of Continue in one change, and returns the
/// places it took. None of them is the loaded one, as far as the caller saw
/// in `activation`: an item made active since then is left alone.
pub fn clear(base: &Path, items: &[Item], activation: u64) -> Result<Vec<Place>> {
    session::update_state(base, |st| {
        let mut out = Vec::new();
        for item in items {
            if is_active(st, item) && st.activation != activation {
                continue;
            }
            if let Some(place) = take(st, item) {
                keep_files(st, &place);
                out.push(place);
            }
        }
        out
    })
}

/// Puts places back as they were, in one change. Nothing starts playing.
pub fn restore(base: &Path, places: &[Place]) -> Result<()> {
    session::update_state(base, |st| {
        for place in places {
            match place {
                Place::Session(p) => {
                    st.resume.retain(|r| r.session != p.session);
                    st.resume.push(p.clone());
                    st.undoable.retain(|id| id != &p.session);
                }
                Place::Shelf { slug, secs, saved_at } => {
                    st.shelf_resume.insert(slug.clone(), *secs);
                    st.shelf_resume_at.insert(slug.clone(), *saved_at);
                }
            }
        }
    })
}

/// What was taken out of Continue stays out: the sessions it was about are
/// ordinary old sessions again, free to be pruned.
pub fn settle(base: &Path) -> Result<()> {
    session::update_state(base, |st| st.undoable.clear())
}

/// Drops the places of sessions not saved or played for `days` days (0 is
/// never), and returns how many. The active session stays, and shelf items
/// are never touched. The desk calls it when it starts, the CLI when it
/// lists or resumes.
pub fn expire(base: &Path, days: u64) -> Result<usize> {
    expire_at(base, days, session::now_epoch())
}

/// `expire` at the time `now`. A place counts from its `saved_at`, which
/// every pause, stop and autosave renews. Places saved before timestamps
/// existed count from the first time this ran, so an upgrade throws nothing
/// away at once.
fn expire_at(base: &Path, days: u64, now: u64) -> Result<usize> {
    if days == 0 {
        return Ok(0);
    }
    let keep_for = days.saturating_mul(24 * 60 * 60);
    session::update_state(base, |st| {
        if st.untimed_since == 0 && st.resume.iter().any(|r| r.saved_at == 0) {
            st.untimed_since = now;
        }
        let had = st.resume.len();
        let (active, untimed) = (st.active_session.clone(), st.untimed_since);
        st.resume.retain(|r| {
            let touched = if r.saved_at == 0 { untimed } else { r.saved_at };
            active.as_ref() == Some(&r.session) || now.saturating_sub(touched) < keep_for
        });
        had - st.resume.len()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::play::tests::fake_mpv_with_props;

    const DAY: u64 = 24 * 60 * 60;

    fn point(id: &str, chunk_idx: usize, saved_at: u64) -> ResumePoint {
        ResumePoint { session: id.into(), chunk_idx, secs: 1.5, title: id.to_uppercase(), saved_at }
    }

    fn no_player() -> Option<Mpv> {
        panic!("the player was asked for")
    }

    fn five(base: &Path, engine: &str) -> session::Manifest {
        let chunks: Vec<String> = (0..5).map(|i| format!("p{i}")).collect();
        session::new_session(base, "Talk", "s", engine, "v", &chunks).unwrap()
    }

    #[test]
    fn a_removed_session_comes_back_at_the_same_place() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        session::update_state(base, |st| st.resume = vec![point("a", 3, 50), point("b", 1, 60)]).unwrap();
        let place = remove_with(base, &Item::Session("a".into()), None, no_player).unwrap().place;
        assert_eq!(place, Place::Session(point("a", 3, 50)));
        assert_eq!(session::load_state(base).resume, vec![point("b", 1, 60)]);
        restore(base, &[place]).unwrap();
        assert!(session::load_state(base).resume.contains(&point("a", 3, 50)));
        assert!(remove_with(base, &Item::Session("gone".into()), None, no_player).is_err());
    }

    #[test]
    fn a_shelf_item_leaves_continue_and_stays_on_the_shelf() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("shelf")).unwrap();
        std::fs::write(base.join("shelf/book.ogg"), b"x").unwrap();
        session::update_state(base, |st| {
            st.shelf_resume.insert("book".into(), 42.0);
            st.shelf_resume_at.insert("book".into(), 9);
        })
        .unwrap();
        let place = remove_with(base, &Item::Shelf("book".into()), None, no_player).unwrap().place;
        let st = session::load_state(base);
        assert!(st.shelf_resume.is_empty() && st.shelf_resume_at.is_empty());
        assert!(base.join("shelf/book.ogg").exists());
        restore(base, &[place]).unwrap();
        let st = session::load_state(base);
        assert_eq!((st.shelf_resume["book"], st.shelf_resume_at["book"]), (42.0, 9));
    }

    #[test]
    fn removing_the_loaded_session_stops_it_and_keeps_the_place_the_player_had() {
        // A quick (piper) session too: its place is never saved while it
        // plays, but Undo still brings it back where it was.
        for engine in ["kokoro", "piper"] {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path();
            let m = five(base, engine);
            let sock = base.join("mpv.sock");
            // The player is at playlist position 2, 3.5 s in; an older place was saved.
            let rx = fake_mpv_with_props(&sock, &m.chunk_path(base, 3));
            session::update_state(base, |st| {
                session::activate(st, Some(m.id.clone()), None);
                st.active_offset = 1;
                st.resume = vec![point(&m.id, 0, 7)];
            })
            .unwrap();
            let place = remove_with(base, &Item::Session(m.id.clone()), None, || Some(Mpv::at(sock.clone()))).unwrap().place;
            let Place::Session(p) = &place else { panic!("{place:?}") };
            assert_eq!((p.chunk_idx, p.secs, p.title.as_str()), (3, 3.5, "Talk"), "{engine}");
            let st = session::load_state(base);
            assert!(st.active_session.is_none() && st.resume.is_empty());
            assert_eq!(rx.try_iter().last().as_deref(), Some(r#"{"command":["stop"]}"#));
            restore(base, &[place.clone()]).unwrap();
            let st = session::load_state(base);
            assert!(st.active_session.is_none(), "back, but not playing");
            assert_eq!(st.resume.len(), 1);
            assert_eq!(rx.try_iter().count(), 0, "the player hears nothing of it");
        }
    }

    /// A player that answers every stop with an error.
    fn deaf_mpv(sock: &Path) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::os::unix::net::UnixListener::bind(sock).unwrap();
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                let mut line = String::new();
                let _ = BufReader::new(s.try_clone().unwrap()).read_line(&mut line);
                let e = if line.contains("stop") { "failed" } else { "success" };
                let _ = writeln!(s, r#"{{"error":"{e}","data":null}}"#);
            }
        });
    }

    #[test]
    fn a_player_that_does_not_stop_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let item = Item::Session("a".into());
        let load = || {
            session::update_state(base, |st| {
                st.resume = vec![point("a", 3, 50)];
                session::activate(st, Some("a".into()), None);
            })
            .unwrap()
        };
        load();
        let sock = base.join("mpv.sock");
        deaf_mpv(&sock);
        let r = remove_with(base, &item, None, || Some(Mpv::at(sock.clone()))).unwrap();
        assert!(r.not_stopped.is_some(), "it may still be heard");
        assert_eq!(r.place, Place::Session(point("a", 3, 50)), "removed all the same");
        load();
        let gone = remove_with(base, &item, None, || Some(Mpv::at(base.join("gone.sock")))).unwrap();
        assert_eq!(gone.not_stopped, None, "no player, nothing to hear");
    }

    #[test]
    fn removing_the_loaded_shelf_item_stops_it() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let sock = base.join("mpv.sock");
        let rx = fake_mpv_with_props(&sock, &base.join("shelf/book.ogg"));
        session::update_state(base, |st| session::activate(st, None, Some("book".into()))).unwrap();
        let place = remove_with(base, &Item::Shelf("book".into()), None, || Some(Mpv::at(sock.clone()))).unwrap().place;
        assert!(matches!(place, Place::Shelf { secs, .. } if secs == 3.5));
        assert!(session::load_state(base).active_shelf.is_none());
        assert!(rx.try_iter().any(|c| c.contains("\"stop\"")));
    }

    #[test]
    fn an_item_with_no_place_goes_by_the_one_the_caller_saw() {
        // Heard to its end: neither the state nor the player has it now.
        let dir = tempfile::tempdir().unwrap();
        let seen = Place::Session(point("s", 4, 70));
        let got = remove_with(dir.path(), &Item::Session("s".into()), Some(seen.clone()), no_player).unwrap().place;
        assert_eq!(got, seen);
        restore(dir.path(), &[got]).unwrap();
        assert_eq!(session::load_state(dir.path()).resume, vec![point("s", 4, 70)]);
    }

    #[test]
    fn clearing_is_one_change_and_so_is_bringing_it_all_back() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        session::update_state(base, |st| {
            session::activate(st, Some("loaded".into()), None);
            st.resume = vec![point("a", 1, 5), point("loaded", 2, 6), point("b", 3, 7)];
            st.shelf_resume.insert("book".into(), 42.0);
            st.shelf_resume_at.insert("book".into(), 9);
        })
        .unwrap();
        let before = session::load_state(base);
        let items = [Item::Session("a".into()), Item::Session("b".into()), Item::Shelf("book".into()), Item::Session("gone".into())];
        let places = clear(base, &items, before.activation).unwrap();
        assert_eq!(places.len(), 3, "what was there to take");
        let st = session::load_state(base);
        assert_eq!(st.resume, vec![point("loaded", 2, 6)], "the loaded one stays");
        assert!(st.shelf_resume.is_empty());
        restore(base, &places).unwrap();
        let st = session::load_state(base);
        assert_eq!(st.resume.len(), 3);
        assert!(st.resume.contains(&point("a", 1, 5)) && st.resume.contains(&point("b", 3, 7)));
        assert_eq!((&st.shelf_resume, &st.shelf_resume_at), (&before.shelf_resume, &before.shelf_resume_at));
        assert!(st.undoable.is_empty());
    }

    #[test]
    fn clearing_spares_an_item_started_since_the_caller_looked() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        session::update_state(base, |st| {
            st.resume = vec![point("a", 1, 5), point("b", 3, 7)];
            session::activate(st, Some("a".into()), None);
        })
        .unwrap();
        let places = clear(base, &[Item::Session("a".into()), Item::Session("b".into())], 0).unwrap();
        assert_eq!(places, vec![Place::Session(point("b", 3, 7))]);
    }

    #[test]
    fn a_removed_session_keeps_its_files_until_it_is_settled() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        for i in 0..4 {
            std::fs::create_dir_all(base.join(format!("sessions/{i}"))).unwrap();
        }
        session::update_state(base, |st| st.resume = vec![point("0", 1, 5)]).unwrap();
        remove_with(base, &Item::Session("0".into()), None, no_player).unwrap();
        session::prune_sessions(base, 1).unwrap();
        assert!(base.join("sessions/0").exists(), "Undo may still want it");
        assert!(!base.join("sessions/1").exists());
        settle(base).unwrap();
        session::prune_sessions(base, 1).unwrap();
        assert!(!base.join("sessions/0").exists());
    }

    #[test]
    fn a_place_untouched_for_the_set_days_expires() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let now = 100 * DAY;
        session::update_state(base, |st| {
            session::activate(st, Some("loaded".into()), None);
            st.resume = vec![
                point("old", 1, now - 7 * DAY),
                point("nearly", 1, now - 7 * DAY + 1),
                point("loaded", 1, now - 30 * DAY),
                point("ahead", 1, now + DAY),
            ];
            st.shelf_resume.insert("book".into(), 42.0);
            st.shelf_resume_at.insert("book".into(), 1);
        })
        .unwrap();
        assert_eq!(expire_at(base, 0, now).unwrap(), 0, "0 is never");
        assert_eq!(expire_at(base, 7, now).unwrap(), 1);
        let st = session::load_state(base);
        assert_eq!(st.resume.iter().map(|r| r.session.as_str()).collect::<Vec<_>>(), ["nearly", "loaded", "ahead"]);
        assert_eq!(st.shelf_resume["book"], 42.0, "shelf items never expire");
        assert_eq!(expire_at(base, 7, now).unwrap(), 0);
    }

    #[test]
    fn places_from_before_timestamps_count_from_the_first_look() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        session::update_state(base, |st| st.resume = vec![point("old", 1, 0)]).unwrap();
        assert_eq!(expire_at(base, 7, 100 * DAY).unwrap(), 0, "an upgrade throws nothing away");
        assert_eq!(expire_at(base, 7, 106 * DAY).unwrap(), 0);
        assert_eq!(session::load_state(base).resume[0].saved_at, 0, "and its order among the others is kept");
        assert_eq!(expire_at(base, 7, 107 * DAY).unwrap(), 1);
    }
}
