//! Work the desk runs on background threads, the jobs Try again can run
//! once more, and what those threads report back to the window.

use crate::composer::{Payload, Setup, SetupEnd, VoicesNews};
use crate::notices::{self, plain_error, plain_error_at, Notice, NoticeAction, NoticeId};
use crate::pending::{Ended, Say, Step};
use crate::{data, shelf_panel, Desk};
use ear::continued::Item;
use eframe::egui;
use std::collections::HashSet;
use std::sync::mpsc;
use std::time::{Duration, Instant};

impl Desk {
    /// Renames the item of a row on a background thread: its sidecar or
    /// manifest can hold a whole book, read and written again in full.
    pub(crate) fn rename(&mut self, key: String, title: String) {
        let base = self.base.clone();
        let job = Job::Rename { key: key.clone(), title: title.clone() };
        self.spawn_job(job, move || {
            let r = match shelf_panel::item_of(&key)? {
                Item::Session(id) => ear::session::rename_session(&base, &id, &title),
                Item::Shelf(slug) => ear::shelf::rename_item(&base, &slug, &title),
            };
            r.err().map(|e| plain_error(&format!("{e:#}"), None))
        });
    }

    /// Starts a failed render again, on a background thread: it starts a
    /// worker process. Once at a time per render.
    pub(crate) fn respawn_render(&mut self, slug: String) {
        if self.respawning.contains_key(&slug) {
            return;
        }
        self.respawning.insert(slug.clone(), None);
        let base = self.base.clone();
        let job = Job::Respawn { slug: slug.clone() };
        self.spawn_job(job, move || {
            ear::shelf::respawn_render(&base, &slug).err().map(|e| plain_error(&format!("{e:#}"), None))
        });
    }

    /// Gives up on a failed render, on a background thread.
    pub(crate) fn dismiss_render(&mut self, slug: String) {
        let base = self.base.clone();
        self.spawn_job(Job::DismissRender { slug: slug.clone() }, move || {
            ear::shelf::dismiss_render(&base, &slug).err().map(|e| plain_error(&format!("{e:#}"), None))
        });
    }

    /// Runs one step of a removal on a background thread: it takes the
    /// state lock and may stop the player.
    pub(crate) fn run_step(&mut self, step: Step) {
        let (base, tx, ctx) = (self.base.clone(), self.bg_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let cut_short = step.cut_short();
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step.run(&base))).unwrap_or(cut_short);
            let _ = tx.send(Report::Removal(ended));
            ctx.request_repaint();
        });
    }

    /// Starts a job again, as Try again asks.
    pub(crate) fn run(&mut self, job: Job) {
        match job {
            Job::Submit { payload, to_shelf } => self.submit(payload, to_shelf),
            Job::Resume { sid, title, from_top } => self.spawn_resume(sid, title, from_top),
            Job::SaveSession { sid, title } => self.save_session(sid, title),
            Job::PlayShelf { slug } => self.play_shelf(slug),
            Job::Respawn { slug } => self.respawn_render(slug),
            Job::Rename { key, title } => self.rename(key, title),
            Job::DismissRender { slug } => self.dismiss_render(slug),
        }
    }

    /// Runs `work` on a background thread; its notice, if any, comes back
    /// with the job so Try again can run it once more.
    fn spawn_job(&mut self, job: Job, work: impl FnOnce() -> Option<Notice> + Send + 'static) {
        self.spawn_job_working(job, None, work);
    }

    /// As `spawn_job`, where `working` names a notice saying the job is
    /// under way: it is taken away when the job ends, however it ends.
    fn spawn_job_working(
        &mut self,
        job: Job,
        working: Option<NoticeId>,
        work: impl FnOnce() -> Option<Notice> + Send + 'static,
    ) {
        let (tx, ctx) = (self.bg_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let notice = run_caught(work);
            if let Some(id) = working {
                let _ = tx.send(Report::Opened(id));
            }
            let _ = tx.send(Report::Done { notice, job });
            ctx.request_repaint();
        });
    }

    /// Resumes a session on a background thread, from its saved place or,
    /// with `from_top`, from its first paragraph. While that runs, another
    /// resume of the same session is ignored, so it cannot start twice, and
    /// the session reads as getting ready until its audio plays.
    pub(crate) fn spawn_resume(&mut self, sid: String, title: String, from_top: bool) {
        if !self.starts.resume(&sid) {
            return;
        }
        let (base, cfg) = (self.base.clone(), self.cfg.clone());
        let (tx, ctx) = (self.bg_tx.clone(), self.ctx.clone());
        let job = Job::Resume { sid: sid.clone(), title: title.clone(), from_top };
        self.spawn_job(job, move || {
            let _ = tx.send(Report::Listening(true));
            let _listening = ListenGuard { tx, ctx };
            let top = || {
                ear::play::restore_resume(
                    &base,
                    ear::session::ResumePoint { session: sid.clone(), chunk_idx: 0, secs: 0.0, title, saved_at: now_epoch() },
                )
            };
            let r = (if from_top { top() } else { Ok(()) })
                .and_then(|()| ear::play::resume_session(&base, &cfg, &sid))
                .and_then(|r| match r.missing_from {
                    Some(from) => ear::play::continue_session(&base, &cfg, &sid, from, r.activation),
                    None => Ok(()),
                });
            r.err().map(|e| plain_error(&format!("{e:#}"), None))
        });
    }

    /// Saves a session to the shelf, on a background thread: a fresh render
    /// from its text, which shows under Getting ready. The session leaves
    /// Continue, unless it is the loaded item. Once per session.
    pub(crate) fn save_session(&mut self, sid: String, title: String) {
        if !self.saving.insert(sid.clone()) {
            if let Some(why) = ear::shelf::Saved::AlreadyBeingMade.refusal() {
                self.notices.push(Notice::info(why));
            }
            return;
        }
        let loaded = self.loaded_key().as_deref() == Some(format!("session:{sid}").as_str());
        let (base, cfg) = (self.base.clone(), self.cfg.clone());
        let tx = self.bg_tx.clone();
        let job = Job::SaveSession { sid: sid.clone(), title: title.clone() };
        self.spawn_job(job, move || match ear::shelf::add_from_session(&base, &cfg, &sid, loaded) {
            Ok(saved) => Some(match saved.refusal() {
                Some(why) => Notice::info(why),
                None => {
                    if !loaded {
                        let _ = tx.send(Report::Moved(sid.clone()));
                    }
                    saving_notice(&data::notice_title(&title))
                }
            }),
            Err(e) => Some(plain_error(&format!("{e:#}"), None)),
        });
    }

    /// Starts a shelf item on a background thread: the player may first
    /// have to be started, which can take seconds.
    pub(crate) fn play_shelf(&mut self, slug: String) {
        if !self.starts.shelf_item(&slug) {
            return;
        }
        let base = self.base.clone();
        let job = Job::PlayShelf { slug: slug.clone() };
        self.spawn_job(job, move || {
            ear::shelf::play_item(&base, &slug).err().map(|e| plain_error(&format!("{e:#}"), None))
        });
    }

    /// Sends what the composer holds: to the player (Listen now) or to the
    /// shelf. Opening, fetching and speaking run on a background thread; a
    /// failure comes back as a notice whose Try again sends it once more.
    pub(crate) fn submit(&mut self, payload: Payload, to_shelf: bool) {
        let (base, cfg) = (self.base.clone(), self.cfg.clone());
        // Opening a file or fetching a page shows a notice that stays until
        // the text is ready or the job ends.
        let working = match &payload {
            Payload::Inputs(inputs) => opening_notice(inputs).map(|n| self.notices.push(n)),
            Payload::Text(_) => None,
        };
        if !to_shelf {
            self.starts.submitted();
        }
        let (tx, ctx) = (self.bg_tx.clone(), self.ctx.clone());
        let job = Job::Submit { payload: payload.clone(), to_shelf };
        self.spawn_job_working(job, working, move || {
            let (ings, first) = match &payload {
                Payload::Text(text) => (vec![ear::ingest::ingest_text_plain(text, "desk paste")], None),
                Payload::Inputs(inputs) => {
                    let mut ings = Vec::new();
                    for arg in inputs {
                        match ear::ingest::ingest(&ear::ingest::classify(arg)) {
                            Ok(i) => ings.push(i),
                            Err(e) => {
                                return Some(plain_error_at(&format!("{e:#}"), Some(&input_name(arg)), Some(arg)))
                            }
                        }
                    }
                    (ings, inputs.first().cloned())
                }
            };
            if let Some(id) = working {
                let _ = tx.send(Report::Opened(id));
                ctx.request_repaint();
            }
            // Several files are named by their count, not by the first alone.
            let title = match ings.as_slice() {
                [one] => data::notice_title(&one.title),
                many => format!("{} files", many.len()),
            };
            let r = if to_shelf {
                ear::shelf::add(&base, ings, &cfg)
            } else {
                // The text is ready: from here the new item is getting ready,
                // until the guard reports the end, even if speak panics.
                let _ = tx.send(Report::Listening(true));
                ctx.request_repaint();
                let _listening = ListenGuard { tx: tx.clone(), ctx: ctx.clone() };
                ear::play::speak(&base, ings, &Default::default(), &cfg)
            };
            match r {
                Ok(()) if to_shelf => Some(saving_notice(&title)),
                Ok(()) => None,
                Err(e) => {
                    let name = first.as_deref().map(input_name);
                    Some(plain_error_at(&format!("{e:#}"), name.as_deref(), first.as_deref()))
                }
            }
        });
    }

    /// The Paste button. On Wayland the window itself is asked for the
    /// clipboard, with the caret in the box: what comes back is the same
    /// paste Ctrl V makes, and the box takes it. On X11 the clipboard is
    /// read on a background thread, so an empty one can be told apart.
    pub(crate) fn paste_button(&mut self) {
        if self.wayland {
            // Pressed from the keyboard the button still has the focus when
            // the paste arrives, and a paste goes to whatever has it: with
            // nothing focused the desk takes it and puts it in the box.
            self.ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            self.composer.focus_box();
            self.ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            self.ctx.request_repaint();
        } else {
            self.read_clipboard();
        }
    }

    /// Reads the clipboard on a background thread: it can take two seconds
    /// when the program that owns it is slow to answer.
    pub(crate) fn read_clipboard(&mut self) {
        let (tx, ctx) = (self.bg_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let r = ear::ingest::clipboard_text().map_err(|e| format!("{e:#}"));
            let _ = tx.send(Report::Clipboard(r));
            ctx.request_repaint();
        });
    }

    /// Runs `ear-cli setup` on a background thread, once at a time and only
    /// while voices are missing: the `ear-cli` next to the desk's own
    /// program if there is one, else the one on the path. Meanwhile the
    /// poller's looks for voices count for nothing; when it ends, a fresh
    /// check decides.
    pub(crate) fn start_setup(&mut self) {
        if self.setup == Setup::Running || self.voices_ok() {
            return;
        }
        self.setup = Setup::Running;
        self.poller.set_setup_running(true);
        let (tx, ctx, base) = (self.bg_tx.clone(), self.ctx.clone(), self.base.clone());
        std::thread::spawn(move || {
            let run = std::panic::AssertUnwindSafe(|| {
                let exe = std::env::current_exe()
                    .ok()
                    .map(|me| me.with_file_name("ear-cli"))
                    .filter(|p| p.is_file())
                    .unwrap_or_else(|| "ear-cli".into());
                match std::process::Command::new(exe).arg("setup").output() {
                    Ok(o) if o.status.success() => SetupEnd::Succeeded,
                    Ok(o) => SetupEnd::Exited(String::from_utf8_lossy(&o.stderr).into_owned()),
                    Err(e) => {
                        eprintln!("ear: could not start ear-cli setup: {e}");
                        SetupEnd::NotLaunched
                    }
                }
            });
            // A panic still reports an ending, so the card cannot stay on Running.
            let end = std::panic::catch_unwind(run).unwrap_or(SetupEnd::Panicked);
            let speaks = std::panic::catch_unwind(|| ear::engine::engine_available(&base)).unwrap_or(false);
            let _ = tx.send(Report::Setup { end, speaks });
            ctx.request_repaint();
        });
    }

    /// Takes in what a background thread reported.
    pub(crate) fn handle_report(&mut self, report: Report) {
        match report {
            Report::Setup { end, speaks } => {
                // The poller looks again now, its looks during the download thrown away.
                self.poller.set_setup_running(false);
                self.voices_news(VoicesNews::Ended { end, speaks });
            }
            Report::Removal(ended) => self.removal_ended(ended),
            Report::Moved(sid) => self.removal.moved(&Item::Session(sid)),
            Report::Done { notice, job } => {
                match &job {
                    Job::Submit { to_shelf: false, .. } => {
                        self.starts.submit_ended();
                    }
                    Job::Resume { sid, .. } => {
                        self.starts.resuming.remove(sid);
                    }
                    Job::PlayShelf { slug } => {
                        self.starts.starting.remove(slug);
                    }
                    Job::SaveSession { sid, .. } => {
                        self.saving.remove(sid);
                        if !notice.as_ref().is_some_and(|n| n.tone == notices::Tone::Error) {
                            self.saved.insert(sid.clone());
                        }
                    }
                    Job::Rename { .. } if notice.is_some() => self.shelf.rename_failed(),
                    // It may be back under Continue, to be saved again. The
                    // engine still refuses a second save of the others.
                    Job::DismissRender { .. } => self.saved.clear(),
                    Job::Respawn { slug } if notice.is_some() => {
                        self.respawning.remove(slug);
                    }
                    Job::Respawn { slug } => {
                        self.respawning.insert(slug.clone(), Some(Instant::now()));
                    }
                    _ => {}
                }
                // A submission that failed comes back to the box, if the
                // box is still empty, to be fixed and sent again.
                if let (Job::Submit { payload, .. }, Some(n)) = (&job, &notice) {
                    // On the front door the caret comes back with it, so
                    // the next key goes into the box.
                    if n.tone == notices::Tone::Error
                        && self.composer.restore(payload)
                        && self.world.phase == crate::poll::Phase::Nothing
                    {
                        self.composer.focus_box();
                    }
                }
                if let Some(n) = notice {
                    self.notify(n, Some(job));
                }
            }
            Report::Opened(id) => self.notices.retire(id),
            Report::Listening(on) => {
                self.starts.listening(on);
                self.poller.set_listen_in_flight(self.starts.listens > 0);
            }
            Report::Clipboard(Ok(text)) if text.trim().is_empty() => {
                self.notices.push(Notice::info("Nothing copied yet. Copy some text first."));
                self.composer.focus_box();
            }
            Report::Clipboard(Ok(text)) => self.paste_in(text),
            Report::Clipboard(Err(raw)) => self.notify(plain_error(&raw, None), None),
        }
    }

    /// Takes in how a step of a removal ended: says it, and runs the next
    /// step if something was asked for meanwhile.
    fn removal_ended(&mut self, ended: Ended) {
        if let (Ended::Removed(Ok(Some(m))), Some(key)) = (&ended, self.loaded_key()) {
            if m.pending.removed(&key) {
                self.starts.let_go(&key);
                self.poller.let_go(key);
            }
        }
        let (say, next) = self.removal.ended(ended);
        match say {
            Say::Nothing => {}
            Say::Offer(text) => self.removal_notice = Some(self.notices.push(Notice::with_undo(text))),
            // One notice, since a second would wait behind the Undo while
            // the sound goes on unexplained. It stays until it is closed.
            Say::OfferNotStopped(text, why) => {
                let n = Notice {
                    detail: Some(why),
                    action: next.is_none().then_some(NoticeAction::Undo),
                    ..Notice::error(format!("{text} The player didn't stop, so you may still hear it."))
                };
                let id = self.notices.push(n);
                self.removal_notice = next.is_none().then_some(id);
            }
            // Still pending, nothing deleted: one notice that offers Undo
            // again for a fresh 8 seconds.
            Say::UndoFailed(raw) => {
                let n = Notice {
                    detail: Some(raw),
                    action: Some(NoticeAction::Undo),
                    secs: Some(8.0),
                    ..Notice::error("Couldn't bring that back. Nothing was deleted.")
                };
                self.removal_notice = Some(self.notices.push(n));
            }
            Say::Failed(raw) => self.notify(plain_error(&raw, None), None),
        }
        if let Some(step) = next {
            self.run_step(step);
        }
    }
}

/// The starts the desk has under way, by which it knows that something is
/// getting ready before the player has it.
#[derive(Default)]
pub(crate) struct Starts {
    /// Listens under way, between their text being ready and their end.
    pub listens: usize,
    /// Listen now submissions sent and not yet reported back.
    submits: usize,
    /// Sessions being resumed on a background thread: another Play for one
    /// of them is ignored until it reports back.
    pub resuming: HashSet<String>,
    /// Shelf items being started on a background thread: another Play for
    /// one of them is ignored until it reports back, so a second press while
    /// the player starts up cannot start it twice.
    pub starting: HashSet<String>,
    /// The item they were for was removed: what they have yet to report no
    /// longer counts as something getting ready.
    abandoned: bool,
}

impl Starts {
    /// A resume of session `id` begins; false when one is under way.
    fn resume(&mut self, id: &str) -> bool {
        let new = self.resuming.insert(id.to_string());
        self.abandoned &= !new;
        new
    }

    /// Shelf item `slug` is being started; false when it already is.
    fn shelf_item(&mut self, slug: &str) -> bool {
        let new = self.starting.insert(slug.to_string());
        self.abandoned &= !new;
        new
    }

    fn submitted(&mut self) {
        self.submits += 1;
        self.abandoned = false;
    }

    fn submit_ended(&mut self) {
        self.submits = self.submits.saturating_sub(1);
    }

    fn listening(&mut self, on: bool) {
        self.listens = if on { self.listens + 1 } else { self.listens.saturating_sub(1) };
        self.abandoned &= !on;
    }

    /// The loaded item, with the row key `key`, was removed. Nothing is
    /// loaded now, whatever a job still making its next paragraph has yet to
    /// report; but another item whose Play was pressed meanwhile is still on
    /// its way.
    fn let_go(&mut self, key: &str) {
        match shelf_panel::item_of(key) {
            Some(Item::Session(id)) => self.resuming.remove(&id),
            Some(Item::Shelf(slug)) => self.starting.remove(&slug),
            None => false,
        };
        self.abandoned = self.resuming.is_empty() && self.starting.is_empty();
    }

    /// Whether a start is under way: a Listen now, a continue or a shelf
    /// item, from the press until its job reports back.
    pub fn in_flight(&self) -> bool {
        let any = self.submits > 0 || self.listens > 0 || !self.starting.is_empty() || !self.resuming.is_empty();
        any && !self.abandoned
    }
}

/// Waits up to `wait` for the removal step under way to report, letting
/// other reports go by. For closing the desk, when no frame takes them in.
pub(crate) fn await_step(rx: &mpsc::Receiver<Report>, wait: Duration) -> Option<Ended> {
    let until = Instant::now() + wait;
    loop {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(Report::Removal(ended)) => return Some(ended),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
}

/// A job the desk ran on a background thread, kept so it can run again.
#[derive(Clone)]
pub(crate) enum Job {
    Submit { payload: Payload, to_shelf: bool },
    Resume { sid: String, title: String, from_top: bool },
    SaveSession { sid: String, title: String },
    PlayShelf { slug: String },
    Respawn { slug: String },
    Rename { key: String, title: String },
    DismissRender { slug: String },
}

/// Runs a job's work. If it panics, a plain error comes back in place of
/// its notice, so the job still reports and its guard and working notice
/// are let go (as `start_setup` does for the voices).
fn run_caught(work: impl FnOnce() -> Option<Notice>) -> Option<Notice> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|_| Some(plain_error("the job stopped unexpectedly (a panic)", None)))
}

/// Seconds since 1970, for a saved place made by the desk.
pub(crate) fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Reports the end of a listen when dropped, so the poller's flag cannot
/// stay set if speaking panics.
struct ListenGuard {
    tx: mpsc::Sender<Report>,
    ctx: egui::Context,
}

impl Drop for ListenGuard {
    fn drop(&mut self) {
        let _ = self.tx.send(Report::Listening(false));
        self.ctx.request_repaint();
    }
}

/// What a background thread sends back to the window.
pub(crate) enum Report {
    /// A job ended; `notice` says how, when that needs saying.
    Done { notice: Option<Notice>, job: Job },
    /// The download of the voices ended: how, and whether an engine can
    /// speak now (checked after it ended).
    Setup { end: SetupEnd, speaks: bool },
    /// A listen's text is ready and it is starting (true), or it ended (false).
    Listening(bool),
    /// The text of a submission is ready (or its job ended): the notice
    /// saying it was being opened goes.
    Opened(NoticeId),
    /// The clipboard's text, or the raw error from reading it.
    Clipboard(Result<String, String>),
    /// A step of a removal ended.
    Removal(Ended),
    /// This session was saved to the shelf and has left Continue.
    Moved(String),
}

fn saving_notice(title: &str) -> Notice {
    Notice::info(format!("Saving {title} to your shelf. You can keep listening."))
}

/// The file name of a path, or "that page" for a link.
fn input_name(arg: &str) -> String {
    match ear::ingest::classify(arg) {
        ear::ingest::Source::Url(_) => "that page".into(),
        _ => std::path::Path::new(arg)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| arg.to_string()),
    }
}

/// What to say while inputs are opened: "Opening name…" or "Fetching the page…".
fn opening_notice(inputs: &[String]) -> Option<Notice> {
    let text = match inputs {
        [] => return None,
        [one] if matches!(ear::ingest::classify(one), ear::ingest::Source::Url(_)) => {
            "Fetching the page\u{2026}".to_string()
        }
        [one] => format!("Opening {}\u{2026}", input_name(one)),
        many => format!("Opening {} files\u{2026}", many.len()),
    };
    Some(Notice::working(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_the_loaded_item_leaves_nothing_getting_ready() {
        // A continue whose loop is still making a paragraph.
        let mut s = Starts::default();
        assert!(s.resume("a") && !s.resume("a"));
        s.listening(true);
        assert!(s.in_flight());
        s.let_go("session:a");
        assert!(!s.in_flight(), "at once, not when the paragraph is done");
        // Played again meanwhile, it is getting ready again.
        assert!(s.resume("a") && s.in_flight());

        // The same for a Listen now, which no set names.
        let mut s = Starts::default();
        s.submitted();
        s.listening(true);
        s.let_go("session:new");
        assert!(!s.in_flight());
        s.listening(false);
        s.submit_ended();
        assert!(s.shelf_item("book") && s.in_flight(), "the next start counts");
    }

    #[test]
    fn a_play_pressed_just_as_the_loaded_item_is_removed_still_counts() {
        let mut s = Starts::default();
        s.resume("a");
        s.listening(true);
        assert!(s.shelf_item("b"));
        s.let_go("session:a");
        assert!(s.in_flight(), "b is on its way");
        assert!(!s.shelf_item("b"), "and a second press does not start it twice");
        let mut s = Starts::default();
        s.resume("b");
        s.let_go("session:a");
        assert!(s.in_flight() && !s.resume("b"));
    }

    #[test]
    fn closing_waits_for_an_undo_but_not_for_ever() {
        let (tx, rx) = mpsc::channel();
        assert!(await_step(&rx, Duration::from_millis(20)).is_none());
        let sender = std::thread::spawn(move || {
            let _ = tx.send(Report::Listening(false));
            std::thread::sleep(Duration::from_millis(50));
            let _ = tx.send(Report::Removal(Ended::Quietly(Ok(()))));
        });
        assert!(matches!(await_step(&rx, Duration::from_secs(10)), Some(Ended::Quietly(Ok(())))));
        sender.join().unwrap();
        assert!(await_step(&rx, Duration::from_secs(10)).is_none(), "nobody left to report");
    }

    #[test]
    fn a_job_that_panics_still_says_how_it_ended() {
        let notice = run_caught(|| panic!("a bug in a job"));
        let n = notice.expect("a notice comes back");
        assert_eq!(n.tone, notices::Tone::Error);
        assert_eq!(run_caught(|| None), None);
    }
}
