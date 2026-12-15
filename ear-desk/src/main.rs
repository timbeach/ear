mod composer;
mod data;
mod follow;
mod icons;
mod notices;
mod pending;
mod picker;
mod player;
mod poll;
mod prefs;
mod reader;
mod shelf_panel;
mod theme;
#[cfg(test)]
mod testing;

use composer::{voices_step, Composer, ComposerEvent, Payload, Setup, SetupEnd, VoicesNews, VoicesNotice};
use ear::config::{self, Config};
use ear::mpv::Mpv;
use notices::{plain_error, plain_error_at, Notice, NoticeAction, NoticeId, Notices};
use player::PlayerEvent;
use poll::{Phase, Poller, World};
use prefs::Prefs;
use shelf_panel::{Pending, ShelfEvent};
use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// What a build made with the engine's `forbid-real-player` feature (a test
/// build, which cannot play) says at startup: a line for stderr and the
/// words of the notice shown in the window.
fn test_build_warning() -> Option<(&'static str, &'static str)> {
    ear::mpv::BUILT_TO_FORBID_REAL_PLAYER.then_some((
        "ear: this build was made for tests and cannot reach a player. Rebuild with: cargo build --release --workspace",
        "This build was made for tests and cannot play. Rebuild it to listen.",
    ))
}

fn main() -> eframe::Result {
    if let Some((line, _)) = test_build_warning() {
        eprintln!("{line}");
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 750.0]),
        // Preferences and egui memory (zoom, panel widths) live beside config.toml.
        persistence_path: Some(config::config_path().with_file_name("desk.ron")),
        // Saved window geometry misplaces windows under a tiling window manager.
        persist_window: false,
        ..Default::default()
    };
    eframe::run_native(
        "ear",
        options,
        Box::new(|cc| {
            let saved: Option<Prefs> = cc
                .storage
                .and_then(|s| eframe::get_value(s, eframe::APP_KEY));
            let first_run = saved.is_none();
            let prefs = saved.unwrap_or_default().sanitized();
            theme::install_fonts(&cc.egui_ctx);
            theme::apply(&cc.egui_ctx, &theme::Tokens::of(prefs.look), prefs.motion);
            Ok(Box::new(Desk::new(prefs, first_run, cc.egui_ctx.clone())))
        }),
    )
}

struct Desk {
    base: PathBuf,
    cfg: Config,
    /// Reads the player and the data folder off the paint thread.
    poller: Poller,
    /// The poller's latest look, taken at the start of each frame.
    world: Arc<World>,
    reader: reader::ReaderState,
    /// Wakes the window when a background job reports back.
    ctx: egui::Context,
    /// The one box for text, a link or a file: the front door, or a sheet.
    composer: Composer,
    /// The front door showed last frame, so the box already had its chance at focus.
    door_shown: bool,
    /// The picker is open for the composer; what it chooses goes in the box.
    picking: bool,
    /// The sheet was open when the picker took over; it comes back after.
    sheet_before_pick: bool,
    /// Listens under way, between their text being ready and their end.
    listens: usize,
    /// What the desk has to tell the user, shown just above the player.
    /// Each carries the job its Try again runs, if it has one.
    notices: Notices<Job>,
    /// The frame time notices were last aged at, in seconds.
    notice_clock: Option<f64>,
    /// The shelf panel's own state: a rename under way, an open row menu.
    shelf: shelf_panel::ShelfState,
    /// The removal waiting for its Undo, if any.
    removal: pending::Removal,
    /// The notice offering that Undo.
    removal_notice: Option<NoticeId>,
    /// Sessions being resumed on a background thread: another Play for
    /// one of them is ignored until it reports back.
    resuming: HashSet<String>,
    /// Shelf items being started on a background thread: another Play for
    /// one of them is ignored until it reports back, so a second press while
    /// the player starts up cannot start it twice.
    starting: HashSet<String>,
    /// The session the end card saved to the shelf, once the save worked:
    /// Save to shelf is not offered for it again.
    saved_from_end: Option<String>,
    /// The session the end card is saving now; the button waits meanwhile.
    saving_from_end: Option<String>,
    /// Failed renders being started again, by slug: since when the start
    /// reported back, or `None` while it has not. Another Try again for one
    /// of them is ignored until the shelf shows it running again.
    respawning: HashMap<String, Option<Instant>>,
    /// Where downloading the voices stands, for the front door's card.
    setup: Setup,
    /// The voices are missing and something was loaded, so there was no
    /// front door for the card: the notice saying so was shown, once.
    voices_notice_shown: bool,
    /// That notice, so it goes when the voices become ready.
    voices_notice: Option<NoticeId>,
    file_dialog: egui_file_dialog::FileDialog,
    bg_tx: mpsc::Sender<Report>,
    bg_rx: mpsc::Receiver<Report>,
    prefs: Prefs,
    /// No saved preferences at startup: pick a starting zoom once the monitor is known.
    pending_first_run_zoom: bool,
    /// The window title last sent, so it is sent again only when it changes.
    window_title: String,
    /// The speed last asked for and when, until the poller reports it back,
    /// so a quick second `[` or `]` steps from it rather than from the old speed.
    speed_asked: Option<(f64, Instant)>,
    /// Set when `EAR_DESK_FRAMELOG` is in the environment at startup: frames
    /// slower than 16 ms are reported on stderr, timed from this start, and
    /// the poller reports frames and looks per second.
    framelog: Option<Instant>,
    /// For the frame log: what asked for the frames of the current second,
    /// as "file:line" with a count, and when that second began.
    repaint_causes: (HashMap<String, u32>, Option<Instant>),
}

impl Desk {
    fn new(prefs: Prefs, first_run: bool, ctx: egui::Context) -> Self {
        let base = config::data_dir();
        let (bg_tx, bg_rx) = mpsc::channel();
        // A removal left pending by a desk that did not quit cleanly is final now.
        if let Err(e) = pending::clear_leftovers(&base) {
            eprintln!("ear: could not empty the shelf's trash: {e:#}");
        }
        let framelog = std::env::var_os("EAR_DESK_FRAMELOG").map(|_| Instant::now());
        let poller = Poller::spawn(base.clone(), ctx.clone(), framelog.is_some());
        let mut notices = Notices::default();
        if let Some((_, words)) = test_build_warning() {
            notices.push(Notice::error(words));
        }
        Desk {
            world: poller.world(),
            poller,
            reader: reader::ReaderState::default(),
            ctx,
            composer: Composer::default(),
            door_shown: false,
            picking: false,
            sheet_before_pick: false,
            listens: 0,
            notices,
            notice_clock: None,
            shelf: shelf_panel::ShelfState::default(),
            removal: pending::Removal::default(),
            removal_notice: None,
            resuming: HashSet::new(),
            starting: HashSet::new(),
            saved_from_end: None,
            saving_from_end: None,
            respawning: HashMap::new(),
            setup: Setup::Needed,
            voices_notice_shown: false,
            voices_notice: None,
            file_dialog: picker::new_dialog(),
            cfg: config::load(),
            bg_tx,
            bg_rx,
            base,
            prefs,
            pending_first_run_zoom: first_run,
            window_title: "ear".into(),
            speed_asked: None,
            framelog,
            repaint_causes: (HashMap::new(), None),
        }
    }

    /// On a first launch, choose a zoom once the viewport reports its monitor.
    fn apply_first_run_zoom(&mut self, ctx: &egui::Context) {
        if !self.pending_first_run_zoom {
            return;
        }
        let (native, monitor_pts) =
            ctx.input(|i| (i.viewport().native_pixels_per_point, i.viewport().monitor_size));
        let Some(native) = native else { return };
        self.pending_first_run_zoom = false;
        // monitor_size is in points; the rule wants physical pixels.
        let monitor_px = monitor_pts.map(|m| m.x * ctx.pixels_per_point());
        if let Some(z) = prefs::first_run_zoom(native, |k| std::env::var(k).ok(), monitor_px) {
            ctx.set_zoom_factor(z);
        }
    }

    /// Shows a notice. A Try again keeps the job it runs; with no job to
    /// run again it loses the button.
    fn notify(&mut self, mut n: Notice, job: Option<Job>) {
        if n.action == Some(NoticeAction::DownloadVoices) {
            // The engine found no voices: what was known about them is stale.
            if self.setup == Setup::Ready {
                self.setup = Setup::Needed;
            }
            self.poller.voices_lost();
        }
        match job {
            Some(j) if n.action == Some(NoticeAction::TryAgain) => {
                self.notices.push_with(n, j);
            }
            _ => {
                if n.action == Some(NoticeAction::TryAgain) {
                    n.action = None;
                }
                self.notices.push(n);
            }
        }
    }

    /// Shows an engine error in plain words.
    fn fail(&mut self, e: &anyhow::Error) {
        self.notify(plain_error(&format!("{e:#}"), None), None);
    }

    /// Carries out the button pressed on a notice.
    fn notice_action(&mut self, a: NoticeAction, job: Option<Job>) {
        match a {
            NoticeAction::Undo => {
                self.removal_notice = None;
                if let Err(e) = self.removal.undo(&self.base) {
                    // Still pending, nothing deleted: say so, and offer Undo
                    // again for a fresh 8 seconds.
                    let n = Notice {
                        detail: Some(format!("{e:#}")),
                        ..Notice::error("Couldn't bring that back. Nothing was deleted. Try Undo again.")
                    };
                    self.notices.push(n);
                    if let Some(text) = self.removal.notice_text() {
                        self.removal_notice = Some(self.notices.push(Notice::with_undo(text)));
                    }
                }
                self.poller.nudge();
            }
            NoticeAction::TryAgain => {
                if let Some(job) = job {
                    self.run(job);
                }
            }
            NoticeAction::CopyCommand(cmd) => {
                self.ctx.copy_text(cmd);
                self.notices.push(Notice::info("Copied."));
            }
            NoticeAction::OpenFile => self.pick_file(),
            NoticeAction::DownloadVoices => self.start_setup(),
        }
        self.ctx.request_repaint();
    }

    /// Ages the notices by the time since the last frame.
    fn age_notices(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        let dt = self.notice_clock.map_or(0.0, |then| (now - then).max(0.0)) as f32;
        self.notice_clock = Some(now);
        self.notices.tick(dt);
        // The Undo notice has gone (expired, or pushed aside by another
        // notice): its removal is final.
        if self.removal_notice.is_some_and(|id| !self.notices.contains(id)) {
            self.finish_removal();
        }
    }

    /// Makes the pending removal final and takes its notice away.
    fn finish_removal(&mut self) {
        if let Some(id) = self.removal_notice.take() {
            self.notices.retire(id);
        }
        if let Err(e) = self.removal.finish(&self.base) {
            self.fail(&e);
        }
    }

    /// Removes the row `key`, finishing any removal still pending first.
    /// Nothing is deleted until the Undo notice has gone. A shelf item is
    /// moved to the trash on a background thread, since it may stop the
    /// player; a session's saved place is set aside at once.
    fn remove(&mut self, key: &str) {
        let point = key
            .strip_prefix("session:")
            .and_then(|id| self.world.lib.resume.iter().find(|r| r.session == id))
            .map(|r| r.point.clone());
        let slug = key.strip_prefix("shelf:").map(String::from);
        if point.is_none() && slug.is_none() {
            return;
        }
        if let Some(id) = self.removal_notice.take() {
            self.notices.retire(id);
        }
        match self.removal.begin(&self.base) {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => return self.fail(&e),
        }
        if let Some(point) = point {
            match pending::forget(&self.base, point) {
                Ok(p) => self.removed(p),
                Err(e) => {
                    self.removal.failed();
                    self.fail(&e);
                }
            }
        } else if let Some(slug) = slug {
            let (base, tx, ctx) = (self.base.clone(), self.bg_tx.clone(), self.ctx.clone());
            std::thread::spawn(move || {
                let r = pending::trash(&base, &slug).map_err(|e| format!("{e:#}"));
                let _ = tx.send(Report::Removed(r));
                ctx.request_repaint();
            });
        }
    }

    /// A removal was made: its row hides and a notice offers Undo.
    fn removed(&mut self, p: Pending) {
        let text = p.notice_text();
        self.removal.done(p);
        self.removal_notice = Some(self.notices.push(Notice::with_undo(text)));
        self.poller.nudge();
    }

    /// Carries out what the shelf panel asked for.
    fn shelf_event(&mut self, ev: ShelfEvent) {
        match ev {
            ShelfEvent::New => self.show_composer(),
            ShelfEvent::Play(key) => self.play_row(&key),
            ShelfEvent::Rename { slug, title } => {
                if title.trim().is_empty() {
                    self.shelf.rename_failed();
                    self.notices.push(Notice::info("A title can't be empty. It keeps its old one."));
                } else {
                    self.rename(slug, title);
                }
            }
            ShelfEvent::Remove(key) => self.remove(&key),
            ShelfEvent::TryAgain(slug) => self.respawn_render(slug),
            ShelfEvent::RemoveRender(slug) => {
                if let Err(e) = ear::shelf::dismiss_render(&self.base, &slug) {
                    self.fail(&e);
                }
            }
        }
        self.poller.nudge();
        self.ctx.request_repaint();
    }

    /// Plays the row `key`. The loaded item is not started again: paused,
    /// it plays on; playing, it carries on as it is.
    fn play_row(&mut self, key: &str) {
        let loaded = self.world.doc.as_ref().filter(|_| self.world.phase != Phase::Nothing);
        let is_loaded = loaded.is_some_and(|d| {
            key.strip_prefix(if d.session { "session:" } else { "shelf:" }) == Some(d.key.as_str())
        });
        if is_loaded && matches!(self.world.phase, Phase::Playing | Phase::Paused | Phase::Preparing) {
            if self.world.phase == Phase::Paused {
                self.perform(PlayerEvent::Toggle);
            }
            return;
        }
        if let Some(slug) = key.strip_prefix("shelf:") {
            self.play_shelf(slug.to_string());
        } else if let Some(id) = key.strip_prefix("session:") {
            let title = self
                .world
                .lib
                .resume
                .iter()
                .find(|r| r.session == id)
                .map(|r| r.title.clone())
                .or_else(|| loaded.map(|d| d.title.clone()))
                .unwrap_or_default();
            self.spawn_resume(id.to_string(), title, false);
        }
    }

    /// Renames a shelf item on a background thread: its sidecar can hold a
    /// whole book, read and written again in full.
    fn rename(&mut self, slug: String, title: String) {
        let base = self.base.clone();
        let job = Job::Rename { slug: slug.clone(), title: title.clone() };
        self.spawn_job(job, move || {
            ear::shelf::rename_item(&base, &slug, &title).err().map(|e| plain_error(&format!("{e:#}"), None))
        });
    }

    /// Starts a failed render again, on a background thread: it starts a
    /// worker process. Once at a time per render.
    fn respawn_render(&mut self, slug: String) {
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

    fn mpv_do(&mut self, f: impl FnOnce(&Mpv) -> anyhow::Result<()>) {
        match Mpv::connect().and_then(|mpv| f(&mpv)) {
            Ok(()) => {}
            Err(e) => self.fail(&e),
        }
        self.poller.nudge();
    }

    /// Takes the poller's latest look and the reports of finished background jobs.
    fn refresh(&mut self) {
        let world = self.poller.world();
        if !Arc::ptr_eq(&world, &self.world) {
            // Two notices come from watching the world change.
            if let Some(text) = poll::set_aside(&self.world, &world) {
                self.notices.push(Notice::info(text));
            }
            for text in poll::renders_finished(&self.world.lib, &world.lib) {
                self.notices.push(Notice::info(text));
            }
            let found = world.voices_ok && !self.world.voices_ok;
            self.world = world;
            if found {
                self.voices_news(VoicesNews::Found);
            }
        }
        // With something loaded there is no front door for the voices card:
        // say it once in a notice instead.
        if !self.voices_ok()
            && self.world.phase != Phase::Nothing
            && self.setup != Setup::Running
            && !self.voices_notice_shown
        {
            self.voices_notice_shown = true;
            self.voices_notice = Some(self.notices.push(Notice {
                action: Some(NoticeAction::DownloadVoices),
                ..Notice::error("ear needs its voices before it can talk.")
            }));
        }
        // A restarted render is let go once the shelf shows it running (or
        // gone), or a few seconds after it started if it stopped again at once.
        let lib = &self.world.lib;
        self.respawning.retain(|slug, since| {
            let stalled = lib.rendering.iter().any(|j| &j.slug == slug && j.stalled);
            match since {
                None => true,
                Some(at) => stalled && at.elapsed() < RESPAWN_GRACE,
            }
        });
        while let Ok(report) = self.bg_rx.try_recv() {
            match report {
                Report::Setup { end, speaks } => {
                    // The poller looks again now, its looks during the download thrown away.
                    self.poller.set_setup_running(false);
                    self.voices_news(VoicesNews::Ended { end, speaks });
                }
                Report::Removed(Ok(p)) => self.removed(p),
                Report::Removed(Err(raw)) => {
                    self.removal.failed();
                    self.notify(plain_error(&raw, None), None);
                }
                Report::Done { notice, job } => {
                    match &job {
                        Job::Resume { sid, .. } => {
                            self.resuming.remove(sid);
                        }
                        Job::PlayShelf { slug } => {
                            self.starting.remove(slug);
                        }
                        Job::SaveSession { sid, .. } => {
                            if self.saving_from_end.as_deref() == Some(sid.as_str()) {
                                self.saving_from_end = None;
                            }
                            if !notice.as_ref().is_some_and(|n| n.tone == notices::Tone::Error) {
                                self.saved_from_end = Some(sid.clone());
                            }
                        }
                        Job::Rename { .. } if notice.is_some() => self.shelf.rename_failed(),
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
                        if n.tone == notices::Tone::Error {
                            self.composer.restore(payload);
                        }
                    }
                    if let Some(n) = notice {
                        self.notify(n, Some(job));
                    }
                }
                Report::Opened(id) => self.notices.retire(id),
                Report::Listening(on) => {
                    self.listens = if on { self.listens + 1 } else { self.listens.saturating_sub(1) };
                    self.poller.set_listen_in_flight(self.listens > 0);
                }
                Report::Clipboard(Ok(text)) if text.trim().is_empty() => {
                    self.notices.push(Notice::info("Nothing copied yet. Copy some text first."));
                    self.composer.focus_box();
                }
                Report::Clipboard(Ok(text)) => self.paste_in(text),
                Report::Clipboard(Err(raw)) => self.notify(plain_error(&raw, None), None),
            }
            self.poller.nudge();
        }
    }

    /// Carries out what the player or a key asked for. The transport acts
    /// only while the player holds the item, and speed and volume only while
    /// the player is up. Nothing here waits on the player.
    fn perform(&mut self, ev: PlayerEvent) {
        // Play with nothing loaded continues the most recent item, as a
        // click on its row would; at the end it listens again. Both start
        // on a background thread.
        if ev == PlayerEvent::Toggle && !player::transport_live(self.world.phase) {
            match self.world.phase {
                Phase::Nothing => {
                    if let Some(row) = self.continue_row() {
                        self.play_row(&row.key);
                    }
                }
                Phase::Ended => self.listen_again(),
                _ => {}
            }
            self.poller.nudge();
            return;
        }
        let allowed = match ev {
            PlayerEvent::Speed(_) | PlayerEvent::Volume(_) => self.world.snap.mpv_up,
            _ => player::transport_live(self.world.phase),
        };
        if !allowed {
            return;
        }
        let doc = self.world.doc.clone();
        match ev {
            PlayerEvent::Toggle => {
                if let Err(e) = ear::play::toggle(&self.base) {
                    self.fail(&e);
                }
            }
            PlayerEvent::Prev | PlayerEvent::Next => {
                let dir = if ev == PlayerEvent::Prev { -1 } else { 1 };
                match doc {
                    Some(d) if d.session => {
                        self.mpv_do(move |m| if dir < 0 { m.prev() } else { m.next() })
                    }
                    Some(d) => {
                        if let Some(t) = player::neighbour_start(&d.times, self.world.current, dir) {
                            self.seek_secs(t);
                        }
                    }
                    None => {}
                }
            }
            PlayerEvent::SeekPara(i) => self.seek_paragraph(i),
            PlayerEvent::SeekSecs(s) => self.seek_secs(s),
            PlayerEvent::Speed(v) => {
                self.speed_asked = Some((v, Instant::now()));
                self.mpv_do(move |m| m.set_speed(v));
            }
            PlayerEvent::Volume(v) => self.mpv_do(move |m| m.set_volume(v)),
        }
        self.poller.nudge();
    }

    /// The speed to step from: the one last asked for while the poller has
    /// not caught up, else the player's.
    fn speed(&self) -> f64 {
        let reported = self.world.snap.speed;
        match self.speed_asked {
            Some((v, at)) if at.elapsed() < Duration::from_secs(1) && (v - reported).abs() > 1e-6 => v,
            _ => reported,
        }
    }

    /// Bare keys, acting only while nothing has keyboard focus. Runs before
    /// any widget, so the keys it takes never reach one.
    fn keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        // The picker reads its own keys (Escape cancels it): take none.
        if picker::is_open(&self.file_dialog) {
            return;
        }
        // An open menu closes on Escape by itself; leave the key to it.
        let menu_open = egui::Popup::is_any_open(ctx);
        use egui::Key;
        // Holding an arrow skips paragraphs; every other key acts once per press.
        let (toggle, prev, next, slower, faster, escape) = ctx.input_mut(|i| {
            let mut n = |k, repeats| presses(&mut i.events, k, repeats);
            (
                n(Key::Space, false),
                n(Key::ArrowLeft, true),
                n(Key::ArrowRight, true),
                n(Key::OpenBracket, false),
                n(Key::CloseBracket, false),
                !menu_open && n(Key::Escape, false) > 0,
            )
        });
        // The player's keys act only while it holds the item; Space also
        // continues or listens again where play does. They are taken either
        // way, so a press now does not reach a widget instead.
        if toggle % 2 == 1 && player::play_enabled(self.world.phase, self.continue_row().is_some()) {
            self.perform(PlayerEvent::Toggle);
        }
        if player::transport_live(self.world.phase) {
            if prev > 0 {
                self.perform(PlayerEvent::Prev);
            }
            if next > 0 {
                self.perform(PlayerEvent::Next);
            }
            let steps = faster as i32 - slower as i32;
            if faster + slower > 0 && steps != 0 {
                self.perform(PlayerEvent::Speed(player::step_speed(self.speed(), steps)));
            }
        }
        if escape {
            // A key: back without the glide.
            self.reader.jump_to_current();
        }
    }

    /// The window title, sent only on change.
    fn update_title(&mut self, ctx: &egui::Context) {
        let title = window_title(self.world.doc.as_deref(), self.world.phase);
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }

    fn seek_paragraph(&mut self, idx: usize) {
        let Some(doc) = self.world.doc.clone() else { return };
        if doc.session {
            let m = match ear::session::load_manifest(&self.base, &doc.key) {
                Ok(m) => m,
                Err(e) => return self.fail(&e),
            };
            let base = self.base.clone();
            self.mpv_do(move |mpv| ear::play::seek_to_paragraph(&base, mpv, &m, idx));
        } else {
            let start = doc.times.get(idx).map(|t| t.0).unwrap_or(0.0);
            self.seek_secs(start);
        }
    }

    /// One seek command to an absolute time. Never the engine's retrying
    /// seek: that waits up to 3 seconds on a player that holds no file.
    fn seek_secs(&mut self, secs: f64) {
        self.mpv_do(move |mpv| {
            mpv.cmd(vec![
                serde_json::json!("seek"),
                serde_json::json!(secs),
                serde_json::json!("absolute"),
            ])
            .map(|_| ())
        });
    }

    /// Starts a job again, as Try again asks.
    fn run(&mut self, job: Job) {
        match job {
            Job::Submit { payload, to_shelf } => self.submit(payload, to_shelf),
            Job::Resume { sid, title, from_top } => self.spawn_resume(sid, title, from_top),
            Job::SaveSession { sid, title } => self.save_session(sid, title),
            Job::PlayShelf { slug } => self.play_shelf(slug),
            Job::Respawn { slug } => self.respawn_render(slug),
            Job::Rename { slug, title } => self.rename(slug, title),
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
            let notice = work();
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
    fn spawn_resume(&mut self, sid: String, title: String, from_top: bool) {
        if !self.resuming.insert(sid.clone()) {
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

    /// Starts the item that just ended again, from the top: a session
    /// resumes from its first paragraph, a shelf item plays from its start.
    fn listen_again(&mut self) {
        let Some(d) = self.world.doc.clone() else { return };
        if d.session {
            self.spawn_resume(d.key.clone(), d.title.clone(), true);
        } else {
            self.play_shelf(d.key.clone());
        }
    }

    /// Saves a session to the shelf, on a background thread: a fresh render
    /// from its text, which shows under Getting ready.
    fn save_session(&mut self, sid: String, title: String) {
        if self.saving_from_end.as_deref() == Some(sid.as_str()) {
            return;
        }
        self.saving_from_end = Some(sid.clone());
        let (base, cfg) = (self.base.clone(), self.cfg.clone());
        let job = Job::SaveSession { sid: sid.clone(), title: title.clone() };
        self.spawn_job(job, move || match ear::shelf::add_from_session(&base, &cfg, &sid) {
            Ok(()) => Some(saving_notice(&data::notice_title(&title))),
            Err(e) => Some(plain_error(&format!("{e:#}"), None)),
        });
    }

    /// Carries out what the end card asked for.
    fn end_event(&mut self, ev: reader::EndEvent) {
        match ev {
            reader::EndEvent::Again => self.listen_again(),
            reader::EndEvent::SaveToShelf => {
                if let Some(d) = self.world.doc.clone().filter(|d| d.session) {
                    self.save_session(d.key.clone(), d.title.clone());
                }
            }
            reader::EndEvent::ContinueNext(key) => self.play_row(&key),
        }
        self.poller.nudge();
        self.ctx.request_repaint();
    }

    /// The first row of the Continue group that is not the loaded item: what
    /// play continues with nothing loaded, and what is up next at the end.
    fn continue_row(&self) -> Option<shelf_panel::Row> {
        let hidden = self.removal.hidden();
        shelf_panel::groups(&self.world, hidden.as_deref()).cont.into_iter().find(|r| !r.now)
    }

    /// Starts a shelf item on a background thread: the player may first
    /// have to be started, which can take seconds.
    fn play_shelf(&mut self, slug: String) {
        if !self.starting.insert(slug.clone()) {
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
    fn submit(&mut self, payload: Payload, to_shelf: bool) {
        let (base, cfg) = (self.base.clone(), self.cfg.clone());
        // Opening a file or fetching a page shows a notice that stays until
        // the text is ready or the job ends.
        let working = match &payload {
            Payload::Inputs(inputs) => opening_notice(inputs).map(|n| self.notices.push(n)),
            Payload::Text(_) => None,
        };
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
            let title = ings.first().map(|i| data::notice_title(&i.title)).unwrap_or_default();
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

    /// Reads the clipboard on a background thread: it can take two seconds
    /// when the program that owns it is slow to answer.
    fn read_clipboard(&mut self) {
        let (tx, ctx) = (self.bg_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let r = ear::ingest::clipboard_text().map_err(|e| format!("{e:#}"));
            let _ = tx.send(Report::Clipboard(r));
            ctx.request_repaint();
        });
    }

    /// Puts pasted text in the box, after anything already typed there, and
    /// brings the box up with the caret in it.
    fn paste_in(&mut self, text: String) {
        let text = text.replace("\r\n", "\n");
        let c = &mut self.composer;
        if !c.staged.is_empty() || c.text.trim().is_empty() {
            c.text = text;
        } else {
            if !c.text.ends_with('\n') {
                c.text.push('\n');
            }
            c.text.push_str(&text);
        }
        c.typed();
        self.show_composer();
    }

    /// Brings up the composer: the sheet over the reader, or the caret in
    /// the front door's box.
    fn show_composer(&mut self) {
        if self.world.phase == Phase::Nothing {
            self.composer.focus_box();
        } else {
            self.composer.open_sheet();
        }
    }

    /// Closes the sheet and keeps what it holds. The box gives up the caret,
    /// so the player's keys work again.
    fn close_sheet(&mut self) {
        self.composer.sheet_open = false;
        self.ctx.memory_mut(|m| m.surrender_focus(composer::box_id()));
    }

    /// Opens the picker. The sheet steps aside while it is open, and comes
    /// back with the chosen file in the box. Nothing keeps the keyboard, so
    /// the arrow keys and Enter work in the picker's list at once.
    fn pick_file(&mut self) {
        if picker::is_open(&self.file_dialog) {
            return;
        }
        if self.composer.sheet_open {
            self.sheet_before_pick = true;
            self.close_sheet();
        }
        self.ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        let home = std::env::var_os("HOME").map(PathBuf::from);
        picker::open(&mut self.file_dialog, &self.prefs, home.as_deref());
        self.picking = true;
    }

    /// Puts chosen or dropped files in the box, brings up the sheet when the
    /// front door is not showing, and gives Listen now the keyboard.
    fn stage_files(&mut self, paths: Vec<PathBuf>) {
        self.composer.stage(paths);
        if self.world.phase != Phase::Nothing {
            self.composer.open_sheet();
        }
        self.composer.focus_listen();
        self.ctx.request_repaint();
    }

    /// Takes what the picker chose, or notices it was closed without a
    /// choice and brings back what it covered.
    fn after_picker(&mut self) {
        if !self.picking {
            return;
        }
        if let Some(paths) = picker::take_chosen(&mut self.file_dialog) {
            self.picking = false;
            self.sheet_before_pick = false;
            if let Some(dir) = picker::chosen_dir(&paths) {
                self.prefs.remember_dir(dir);
            }
            self.stage_files(paths);
        } else if !picker::is_open(&self.file_dialog) {
            self.picking = false;
            if std::mem::take(&mut self.sheet_before_pick) {
                self.composer.open_sheet();
            } else if self.world.phase == Phase::Nothing {
                self.composer.focus_box();
            }
            self.ctx.request_repaint();
        }
    }

    /// Carries out what the composer asked for.
    fn composer_event(&mut self, ev: ComposerEvent) {
        let to_shelf = matches!(ev, ComposerEvent::Shelf(_));
        match ev {
            ComposerEvent::Listen(p) | ComposerEvent::Shelf(p) => {
                self.composer.clear();
                self.close_sheet();
                self.submit(p, to_shelf);
            }
            ComposerEvent::Paste => self.read_clipboard(),
            ComposerEvent::PickFile => self.pick_file(),
            ComposerEvent::Close => self.close_sheet(),
            ComposerEvent::DownloadVoices => self.start_setup(),
            ComposerEvent::ContinueLast => match last_continue(&self.world, self.removal.hidden().as_deref()) {
                Some(Last { target: Target::Session(sid), title, .. }) => self.spawn_resume(sid, title, false),
                Some(Last { target: Target::Shelf(slug), .. }) => self.play_shelf(slug),
                None => {}
            },
        }
        self.ctx.request_repaint();
    }

    /// The composer's keys, which act whatever has focus: Escape closes the
    /// sheet, Ctrl+N brings up the composer, Ctrl+O opens a file. With
    /// nothing focused, Ctrl+V brings up the composer with what was copied.
    /// Runs before the bare keys, so Escape closing the sheet does not also
    /// move the reader.
    fn composer_keys(&mut self, ctx: &egui::Context) {
        if picker::is_open(&self.file_dialog) {
            return;
        }
        use egui::{Key, Modifiers};
        let door = self.world.phase == Phase::Nothing;
        let menu_open = egui::Popup::is_any_open(ctx);
        if self.composer.sheet_open && !door && !menu_open
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            self.close_sheet();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::N)) {
            self.show_composer();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O)) {
            self.pick_file();
        }
        // The window turns Ctrl+V into the clipboard's text before the desk
        // sees the key; a focused text field takes it as it is.
        if !ctx.egui_wants_keyboard_input() {
            let pasted = ctx.input_mut(|i| {
                let mut text = None;
                i.events.retain(|e| match e {
                    egui::Event::Paste(t) => {
                        text = Some(t.clone());
                        false
                    }
                    _ => true,
                });
                text
            });
            if let Some(text) = pasted {
                self.paste_in(text);
            }
        }
    }

    /// Voices are usable: the poller found them, or a download this desk
    /// started ended with them.
    fn voices_ok(&self) -> bool {
        self.world.voices_ok || self.setup == Setup::Ready
    }

    /// Runs `ear-cli setup` on a background thread, once at a time and only
    /// while voices are missing: the `ear-cli` next to the desk's own
    /// program if there is one, else the one on the path. Meanwhile the
    /// poller's looks for voices count for nothing; when it ends, a fresh
    /// check decides.
    fn start_setup(&mut self) {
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

    /// Something changed about the voices: decide once, in `voices_step`,
    /// and say what it says.
    fn voices_news(&mut self, news: VoicesNews) {
        let announced = self.setup == Setup::Ready;
        let card = !self.voices_ok() && self.world.phase == Phase::Nothing;
        let (setup, notice) = voices_step(&self.setup, news, announced, card);
        self.setup = setup;
        if self.voices_ok() {
            if let Some(id) = self.voices_notice.take() {
                self.notices.retire(id);
            }
        }
        match notice {
            Some(VoicesNotice::Ready) => {
                self.notices.push(Notice::info(VOICES_READY));
            }
            Some(VoicesNotice::Failed(detail)) => {
                self.notices.push(Notice {
                    detail: Some(format!("{detail}\nOr run: ear-cli setup")),
                    action: Some(NoticeAction::DownloadVoices),
                    ..Notice::error(VOICES_FAILED)
                });
            }
            None => {}
        }
    }
}

/// A job the desk ran on a background thread, kept so it can run again.
#[derive(Clone)]
enum Job {
    Submit { payload: Payload, to_shelf: bool },
    Resume { sid: String, title: String, from_top: bool },
    SaveSession { sid: String, title: String },
    PlayShelf { slug: String },
    Respawn { slug: String },
    Rename { slug: String, title: String },
}

/// How long closing the desk waits for the player to save the place and stop.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// Seconds since 1970, for a saved place made by the desk.
fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A shelf item with sound but no paragraph text, while the player holds
/// it: its title and how far along it is.
fn no_text(world: &World) -> Option<(String, f32)> {
    let d = world.doc.as_ref().filter(|d| !d.session && d.texts.is_empty())?;
    if !player::transport_live(world.phase) {
        return None;
    }
    let snap = &world.snap;
    let frac = if snap.duration > 0.0 { (snap.time_pos / snap.duration) as f32 } else { 0.0 };
    Some((d.title.clone(), frac.clamp(0.0, 1.0)))
}

/// How long a restarted render that still shows as stopped is given to show
/// as running before Try again works for it again.
const RESPAWN_GRACE: Duration = Duration::from_secs(3);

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
enum Report {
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
    /// A shelf item moved to the trash, or the raw error.
    Removed(Result<Pending, String>),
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

const VOICES_READY: &str = "Voices are ready. Paste something and press Listen now.";
const VOICES_FAILED: &str = "The voices didn't install. Check your connection and try again.";

impl eframe::App for Desk {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.prefs);
    }

    /// Quitting inside an Undo's time makes the removal final. Then the
    /// place is saved and the player stops, whatever started it. Shelf
    /// renders run in processes of their own and carry on.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Err(e) = self.removal.finish(&self.base) {
            eprintln!("ear: could not finish removing: {e:#}");
        }
        // The poller writes nothing more, so no autosave can put back the
        // item that stopping clears.
        self.poller.stop_writing();
        // A player that does not answer could keep the window from closing
        // for many seconds: wait a little, then go.
        let base = self.base.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(ear::play::stop(&base));
        });
        match rx.recv_timeout(CLOSE_WAIT) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => eprintln!("ear: could not stop the player: {e:#}"),
            Err(_) => eprintln!("ear: the player did not answer in time; it may still be playing"),
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let started = self.framelog.map(|_| Instant::now());
        self.frame(ui);
        if let (Some(since), Some(started)) = (self.framelog, started) {
            let took = started.elapsed();
            self.poller.count_frame(took);
            self.log_repaint_causes(ui.ctx());
            if took > Duration::from_millis(16) {
                let paras = self.world.doc.as_ref().map_or(0, |d| d.texts.len());
                eprintln!(
                    "slow frame: {:.1} ms, {paras} paragraphs, {:.2} s after start",
                    took.as_secs_f64() * 1000.0,
                    since.elapsed().as_secs_f64()
                );
            }
        }
    }
}

impl Desk {
    /// For the frame log: tallies what asked for this frame and, once a
    /// second, prints the tally, most frequent first.
    fn log_repaint_causes(&mut self, ctx: &egui::Context) {
        let (tally, since) = &mut self.repaint_causes;
        for c in ctx.repaint_causes() {
            *tally.entry(format!("{}:{}", c.file, c.line)).or_default() += 1;
        }
        let began = *since.get_or_insert_with(Instant::now);
        if began.elapsed() >= Duration::from_secs(1) {
            let mut rows: Vec<_> = tally.drain().collect();
            rows.sort_by(|a, b| b.1.cmp(&a.1));
            let rows: Vec<String> = rows.iter().take(6).map(|(at, n)| format!("{n}x {at}")).collect();
            eprintln!("repaints asked by: {}", rows.join(", "));
            *since = None;
        }
    }

    /// One frame of the whole window.
    fn frame(&mut self, ui: &mut egui::Ui) {
        let ctx = &ui.ctx().clone();
        self.age_notices(ctx);
        self.refresh();
        self.apply_first_run_zoom(ctx);
        // egui's own zoom keys reach 0.2 and 5.0; the desk supports 0.5 to 3.0.
        // Set only when out of range: an idle desk is not woken by this.
        let zoom = ctx.zoom_factor();
        if prefs::clamp_zoom(zoom) != zoom {
            ctx.set_zoom_factor(prefs::clamp_zoom(zoom));
        }

        // The front door shows while nothing is loaded; the box gets the
        // caret when it first appears. The sheet belongs to the reader.
        let door = self.world.phase == Phase::Nothing;
        if door {
            self.composer.sheet_open = false;
            if !self.door_shown {
                self.composer.focus_box();
            }
        }
        self.door_shown = door;

        self.composer_keys(ctx);
        self.keys(ctx);
        self.update_title(ctx);

        let tokens = theme::Tokens::of(self.prefs.look);
        let world = self.world.clone();
        let next = match world.phase {
            Phase::Nothing | Phase::Ended => self.continue_row(),
            _ => None,
        };
        let continue_title = next.as_ref().filter(|_| world.phase == Phase::Nothing).map(|r| r.title.clone());
        let player_out = egui::Panel::bottom("player")
            .exact_size(player::HEIGHT)
            .resizable(false)
            .frame(egui::Frame::new().fill(tokens.panel))
            .show(ui, |ui| {
                player::show(ui, &world, narrow(ctx), &tokens, &mut self.prefs, continue_title.as_deref())
            });
        let player_rect = player_out.response.rect;
        for ev in player_out.inner {
            self.perform(ev);
        }
        if !narrow(ctx) {
            let hidden = self.removal.hidden();
            let groups = shelf_panel::groups(&world, hidden.as_deref());
            let playing = world.phase == Phase::Playing;
            let frame = egui::Frame::new().fill(tokens.panel).inner_margin(egui::Margin {
                left: 12,
                right: 12,
                top: 14,
                bottom: 14,
            });
            let ev = egui::Panel::left("library")
                .default_size(shelf_panel::WIDTH)
                .size_range(220.0..=520.0)
                .frame(frame)
                .show(ui, |ui| shelf_panel::show(ui, &mut self.shelf, &groups, playing, &tokens, &self.prefs))
                .inner;
            if let Some(ev) = ev {
                self.shelf_event(ev);
            }
        }
        // The menu may have changed the look this frame.
        let tokens = theme::Tokens::of(self.prefs.look);
        let voices_ok = self.voices_ok();
        let mut composer_ev = None;
        let central = egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(tokens.page))
            .show(ui, |ui| {
                if door {
                    let last = last_continue(&self.world, self.removal.hidden().as_deref());
                    let last = last.as_ref().map(|l| (l.title.as_str(), l.meta.as_str()));
                    composer_ev =
                        composer::show_front_door(ui, &mut self.composer, last, voices_ok, &self.setup, &tokens, &self.prefs);
                    None
                } else if let Some((title, frac)) = no_text(&world) {
                    reader::show_no_text(ui, &title, frac, &tokens, &self.prefs);
                    None
                } else {
                    let ended_key = world.doc.as_ref().map(|d| d.key.as_str());
                    let end = (world.phase == Phase::Ended).then(|| reader::EndOffer {
                        can_save: world.doc.as_ref().is_some_and(|d| d.session)
                            && self.saved_from_end.as_deref() != ended_key
                            && self.saving_from_end.as_deref() != ended_key,
                        next: next.as_ref(),
                    });
                    reader::show(ui, &mut self.reader, &world, end, &tokens, &self.prefs)
                }
            });
        match central.inner {
            // A paragraph seeks only while the player holds the item.
            Some(reader::ReaderEvent::Seek(i)) if player::transport_live(self.world.phase) => self.seek_paragraph(i),
            Some(reader::ReaderEvent::End(ev)) => self.end_event(ev),
            _ => {}
        }
        if !door {
            let area = central.response.rect;
            if let Some(ev) = composer::show_sheet(ctx, area, &mut self.composer, voices_ok, &tokens, &self.prefs) {
                composer_ev = Some(ev);
            }
        }
        if let Some(ev) = composer_ev {
            self.composer_event(ev);
        }

        // Dropped files go in the box, ready for one Enter, as chosen ones
        // do. While the picker is open it takes them itself.
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect()
        });
        let picker_open = picker::is_open(&self.file_dialog);
        if !dropped.is_empty() && picker::drop_stages(picker_open) {
            self.stage_files(dropped);
        }

        let tokens = theme::Tokens::of(self.prefs.look);
        picker::show(&mut self.file_dialog, ctx, &tokens);
        self.after_picker();

        // Notices sit just above the player.
        if let Some(a) = self.notices.show(ctx, player_rect, &tokens, &self.prefs) {
            let job = self.notices.acted_job();
            self.notice_action(a, job);
        }
        picker::drop_overlay(ctx, &tokens);
    }
}

/// Where the most recent Continue item is.
enum Target {
    Session(String),
    Shelf(String),
}

/// The most recent Continue item, as the front door's card shows it.
struct Last {
    title: String,
    meta: String,
    target: Target,
}

/// The item saved most recently with a place to pick up from: a session's
/// resume point or a shelf item's saved position. The same item heads the
/// shelf panel's Continue group; one being removed (`hidden`) is skipped.
fn last_continue(world: &World, hidden: Option<&str>) -> Option<Last> {
    let lib = &world.lib;
    let groups = shelf_panel::groups(world, hidden);
    let row = groups.cont.iter().find(|r| !r.now)?;
    if let Some(id) = row.key.strip_prefix("session:") {
        let r = lib.resume.iter().find(|r| r.session == id)?;
        return Some(Last {
            title: row.title.clone(),
            meta: format!("Stopped at paragraph {}", r.chunk_idx + 1),
            target: Target::Session(id.to_string()),
        });
    }
    let slug = row.key.strip_prefix("shelf:")?;
    let s = lib.shelf.iter().find(|s| s.slug == slug)?;
    let secs = s.resume_secs?;
    let left = s.duration.map(|d| (d - secs).max(0.0));
    let fmt = shelf_panel::fmt_dur;
    let meta = match (secs >= 60.0, left) {
        (true, Some(l)) => format!("{} in, {} left", fmt(secs), fmt(l)),
        (true, None) => format!("{} in", fmt(secs)),
        (false, Some(l)) => format!("{} left", fmt(l)),
        (false, None) => "On your shelf".to_string(),
    };
    Some(Last { title: row.title.clone(), meta, target: Target::Shelf(slug.to_string()) })
}

/// "Title (ear)" while an item is chosen and the player has it, is getting
/// it ready or has just finished it; "ear" otherwise.
fn window_title(doc: Option<&data::ReaderDoc>, phase: poll::Phase) -> String {
    let shows_item = player::transport_live(phase)
        || matches!(phase, poll::Phase::Preparing | poll::Phase::Ended);
    match doc {
        Some(d) if shows_item => format!("{} (ear)", data::display_title(&d.title)),
        _ => "ear".to_string(),
    }
}

/// Takes every press of `key` with no command modifier out of `events`, so
/// no widget sees it, and counts them; key repeats count only if `repeats`.
fn presses(events: &mut Vec<egui::Event>, key: egui::Key, repeats: bool) -> usize {
    let mut count = 0;
    events.retain(|e| match e {
        egui::Event::Key { key: k, pressed: true, repeat, modifiers, .. }
            if *k == key && modifiers.matches_logically(egui::Modifiers::NONE) =>
        {
            if repeats || !repeat {
                count += 1;
            }
            false
        }
        _ => true,
    });
    count
}

/// True when the window is too narrow for the player's title, volume and time left.
fn narrow(ctx: &egui::Context) -> bool {
    ctx.content_rect().width() < 720.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Key, Modifiers};
    use poll::Phase;

    fn key(k: Key, repeat: bool) -> Event {
        Event::Key { key: k, physical_key: None, pressed: true, repeat, modifiers: Modifiers::NONE }
    }

    #[test]
    fn a_test_build_says_so_at_startup() {
        crate::testing::no_real_player();
        assert_eq!(
            test_build_warning(),
            Some((
                "ear: this build was made for tests and cannot reach a player. Rebuild with: cargo build --release --workspace",
                "This build was made for tests and cannot play. Rebuild it to listen.",
            ))
        );
    }

    #[test]
    fn held_keys_act_once_except_the_arrows() {
        // Space held: one press, then the system's repeats
        let mut ev = vec![key(Key::Space, false), key(Key::Space, true), key(Key::Space, true)];
        assert_eq!(presses(&mut ev, Key::Space, false), 1);
        assert!(ev.is_empty(), "the repeats are taken too, so no widget sees them");
        let mut ev = vec![key(Key::Space, true)];
        assert_eq!(presses(&mut ev, Key::Space, false), 0);
        // an arrow held keeps skipping
        let mut ev = vec![key(Key::ArrowRight, false), key(Key::ArrowRight, true)];
        assert_eq!(presses(&mut ev, Key::ArrowRight, true), 2);
        // a shortcut with Ctrl is not a bare key
        let mut ev = vec![Event::Key {
            key: Key::Space, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND,
        }];
        assert_eq!(presses(&mut ev, Key::Space, false), 0);
        assert_eq!(ev.len(), 1);
    }

    #[test]
    fn the_title_names_the_item_only_while_it_is_in_play() {
        let d = data::ReaderDoc {
            key: "k".into(), title: "deep_dive".into(), session: false,
            texts: vec!["a".to_string()].into(), times: vec![(0.0, 1.0)],
            kinds: Vec::new(), chars: vec![1], durations: vec![Some(1.0)],
            total_secs: None, source: String::new(),
        };
        for p in [Phase::Playing, Phase::Paused, Phase::Preparing, Phase::Ended] {
            assert_eq!(window_title(Some(&d), p), "deep dive (ear)", "{p:?}");
        }
        assert_eq!(window_title(Some(&d), Phase::Nothing), "ear");
        assert_eq!(window_title(None, Phase::Playing), "ear");
    }
}
