mod composer;
mod data;
mod follow;
mod icons;
mod jobs;
mod keys;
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

use composer::{voices_step, Composer, ComposerEvent, Setup, VoicesNews, VoicesNotice};
use ear::config::{self, Config};
use ear::mpv::Mpv;
use jobs::{Job, Report};
use notices::{plain_error, Notice, NoticeAction, NoticeId, Notices};
use player::PlayerEvent;
use poll::{Phase, Poller, World};
use prefs::Prefs;
use ear::continued::{Item, Place};
use pending::Ask;
use shelf_panel::{Gone, ShelfEvent};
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
            let wayland = on_wayland(cc);
            Ok(Box::new(Desk::new(prefs, first_run, wayland, cc.egui_ctx.clone())))
        }),
    )
}

/// Whether the window eframe opened is a Wayland one (as opposed to X11),
/// read from the display it actually chose rather than guessed from the
/// environment.
fn on_wayland(cc: &eframe::CreationContext<'_>) -> bool {
    use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
    matches!(cc.display_handle().map(|h| h.as_raw()), Ok(RawDisplayHandle::Wayland(_)))
}

struct Desk {
    base: PathBuf,
    /// The window is a Wayland one: the Paste button asks the window for the
    /// clipboard, since the X11 clipboard cannot be read there.
    wayland: bool,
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
    /// Listen now submissions sent and not yet reported back.
    listen_submits: usize,
    /// What the poller was last told about `start_in_flight`.
    poller_told_starting: bool,
    /// What the desk has to tell the user, shown just above the player.
    /// Each carries the job its Try again runs, if it has one.
    notices: Notices<Job>,
    /// The frame time notices were last aged at, in seconds.
    notice_clock: Option<f64>,
    /// The shelf panel's own state: a rename under way, an open row menu.
    shelf: shelf_panel::ShelfState,
    /// In a narrow window, the shelf panel is slid in over the main area.
    shelf_slid_in: bool,
    /// A text field had the keyboard at the end of the last frame.
    field_focused: bool,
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
    /// The item those starts were for was removed: what they have yet to
    /// report no longer counts as something getting ready.
    starts_abandoned: bool,
    /// Sessions saved to the shelf: the end card does not offer it again.
    saved: HashSet<String>,
    /// Sessions being saved now; the end card's button waits meanwhile.
    saving: HashSet<String>,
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
    fn new(prefs: Prefs, first_run: bool, wayland: bool, ctx: egui::Context) -> Self {
        let base = config::data_dir();
        let (bg_tx, bg_rx) = mpsc::channel();
        let framelog = std::env::var_os("EAR_DESK_FRAMELOG").map(|_| Instant::now());
        let poller = Poller::spawn(base.clone(), ctx.clone(), framelog.is_some());
        let mut notices = Notices::default();
        if let Some((_, words)) = test_build_warning() {
            notices.push(Notice::error(words));
        }
        let mut desk = Desk {
            wayland,
            world: poller.world(),
            poller,
            reader: reader::ReaderState::default(),
            ctx,
            composer: Composer::default(),
            door_shown: false,
            picking: false,
            sheet_before_pick: false,
            listens: 0,
            listen_submits: 0,
            poller_told_starting: false,
            notices,
            notice_clock: None,
            shelf: shelf_panel::ShelfState::default(),
            shelf_slid_in: false,
            field_focused: false,
            removal: pending::Removal::default(),
            removal_notice: None,
            resuming: HashSet::new(),
            starting: HashSet::new(),
            starts_abandoned: false,
            saved: HashSet::new(),
            saving: HashSet::new(),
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
        };
        // A removal left pending by a desk that did not quit cleanly is final
        // now, and what nobody touched for some days leaves Continue.
        let step = desk.removal.start(desk.cfg.continue_days);
        desk.run_step(step);
        desk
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
                if let Some(step) = self.removal.undo() {
                    self.run_step(step);
                }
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

    /// Ages the notices by the time since the last frame. They neither age
    /// nor show while the picker covers the window.
    fn age_notices(&mut self, ctx: &egui::Context) {
        let covered = picker::is_open(&self.file_dialog);
        let Some(dt) = notice_step(&mut self.notice_clock, ctx.input(|i| i.time), covered) else { return };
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
        if let Some(step) = self.removal.finish() {
            self.run_step(step);
        }
    }

    /// Asks for a removal, on a background thread. The one before it can no
    /// longer be undone, and its notice goes. Nothing is deleted until the
    /// Undo notice has gone.
    fn remove(&mut self, ask: Ask) {
        if self.removal.has(&ask) {
            return;
        }
        if let Some(id) = self.removal_notice.take() {
            self.notices.retire(id);
        }
        if let Some(step) = self.removal.ask(ask) {
            self.run_step(step);
        }
    }

    /// The row key of the loaded item, if there is one.
    fn loaded_key(&self) -> Option<String> {
        self.world.doc.as_deref().filter(|_| self.world.phase != Phase::Nothing).map(shelf_panel::doc_key)
    }

    /// Takes the row `key` out of Continue; the loaded item stops first.
    fn leave_continue(&mut self, key: &str) {
        let Some(item) = shelf_panel::item_of(key) else { return };
        let world = &self.world;
        let title = match &item {
            Item::Shelf(slug) => world.lib.shelf.iter().find(|s| &s.slug == slug).map(|s| s.title.clone()),
            Item::Session(_) => None,
        };
        let seen = (self.loaded_key().as_deref() == Some(key)).then(|| seen_place(world, jobs::now_epoch())).flatten();
        self.remove(Ask::Leave { item, title: title.unwrap_or_default(), seen });
    }

    /// Carries out what the shelf panel asked for.
    fn shelf_event(&mut self, ev: ShelfEvent) {
        match ev {
            ShelfEvent::New => self.show_composer(),
            ShelfEvent::Play(key) => self.play_row(&key),
            ShelfEvent::Rename { key, title } => {
                if title.trim().is_empty() {
                    self.shelf.rename_failed();
                    self.notices.push(Notice::info("A title can't be empty. It keeps its old one."));
                } else {
                    self.rename(key, title);
                }
            }
            ShelfEvent::Remove(key) => match shelf_panel::item_of(&key) {
                Some(Item::Shelf(slug)) => self.remove(Ask::Trash { slug }),
                _ => self.leave_continue(&key),
            },
            ShelfEvent::Leave(key) => self.leave_continue(&key),
            ShelfEvent::ClearContinue => {
                let rows = shelf_panel::groups(&self.world, &self.removal.gone()).cont;
                let items = rows.iter().filter(|r| !r.now).filter_map(|r| shelf_panel::item_of(&r.key)).collect();
                self.remove(Ask::Clear { items, activation: self.world.snap.state.activation });
            }
            ShelfEvent::SaveToShelf(key) => {
                let rows = shelf_panel::groups(&self.world, &self.removal.gone()).cont;
                if let (Some(Item::Session(id)), Some(row)) = (shelf_panel::item_of(&key), rows.into_iter().find(|r| r.key == key)) {
                    self.save_session(id, row.title);
                }
            }
            ShelfEvent::TryAgain(slug) => self.respawn_render(slug),
            ShelfEvent::RemoveRender(slug) => self.dismiss_render(slug),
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
        // The item just heard to its end: its row plays it again, as Listen
        // again does (its saved place went when it ended).
        if is_loaded && self.world.phase == Phase::Ended {
            return self.listen_again();
        }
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
                ..Notice::error(notices::VOICES_NEEDED)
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
            self.handle_report(report);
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
                // A start is under way: Play would start another item.
                Phase::Nothing if self.start_in_flight() => {}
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
                        if player::session_step(self.world.current, d.texts.len(), dir) {
                            self.mpv_do(move |m| if dir < 0 { m.prev() } else { m.next() })
                        }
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

    /// Starts the item that just ended again, from the top: a session
    /// resumes from its first paragraph, a shelf item plays from its start.
    fn listen_again(&mut self) {
        let Some(d) = self.world.doc.clone() else { return };
        self.reader.forget_place();
        if d.session {
            self.spawn_resume(d.key.clone(), d.title.clone(), true);
        } else {
            self.play_shelf(d.key.clone());
        }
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
        shelf_panel::groups(&self.world, &self.removal.gone()).cont.into_iter().find(|r| !r.now)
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

    /// Shows or hides the shelf panel: docked in a wide window, where the
    /// choice is remembered, or slid in over a narrow one.
    fn toggle_shelf(&mut self, ctx: &egui::Context) {
        if !narrow(ctx) {
            self.prefs.shelf_open = !self.prefs.shelf_open;
        } else if self.shelf_slid_in {
            self.shelf_slid_in = false;
        } else {
            self.slide_shelf_in();
        }
    }

    /// Slides the shelf in over a narrow window. An open sheet steps aside,
    /// keeping what it holds, so only one thing covers the text.
    fn slide_shelf_in(&mut self) {
        if self.composer.sheet_open {
            self.close_sheet();
        }
        // Nothing under the backdrop keeps the keyboard: typing and Space
        // would otherwise reach the hidden box.
        self.ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        self.shelf_slid_in = true;
    }

    /// Brings up the composer: the sheet over the reader, or the caret in
    /// the front door's box. The slid-in shelf makes way.
    fn show_composer(&mut self) {
        self.shelf_slid_in = false;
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
        self.shelf_slid_in = false;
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
        // A few more frames, so hover text left by the pointer on the button
        // that opened it is not left drawn over the picker.
        self.ctx.request_repaint();
        self.ctx.request_repaint_after(Duration::from_millis(100));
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
            ComposerEvent::Paste => self.paste_button(),
            ComposerEvent::PickFile => self.pick_file(),
            ComposerEvent::Close => self.close_sheet(),
            ComposerEvent::DownloadVoices => self.start_setup(),
            ComposerEvent::ContinueLast => match last_continue(&self.world, &self.removal.gone()) {
                Some(Last { target: Target::Session(sid), title, .. }) => self.spawn_resume(sid, title, false),
                Some(Last { target: Target::Shelf(slug), .. }) => self.play_shelf(slug),
                None => {}
            },
        }
        self.ctx.request_repaint();
    }

    /// A start the desk made is under way: a Listen now, a continue or a
    /// shelf item, from the press until its job reports back. With nothing
    /// loaded yet, the player shows it as getting ready.
    fn start_in_flight(&self) -> bool {
        let any = self.listen_submits > 0 || self.listens > 0 || !self.starting.is_empty() || !self.resuming.is_empty();
        any && !self.starts_abandoned
    }

    /// Voices are usable: the poller found them, or a download this desk
    /// started ended with them.
    fn voices_ok(&self) -> bool {
        self.world.voices_ok || self.setup == Setup::Ready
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

/// The place the desk shows the loaded item at, for when neither the player
/// nor the state can say: an item heard to its end is at its end.
fn seen_place(world: &World, saved_at: u64) -> Option<Place> {
    let d = world.doc.as_deref()?;
    let ended = world.phase == Phase::Ended;
    if d.session {
        let last = d.texts.len().saturating_sub(1);
        let chunk_idx = if ended { last } else { world.current.unwrap_or(0) };
        let point = ear::session::ResumePoint { session: d.key.clone(), chunk_idx, secs: 0.0, title: d.title.clone(), saved_at };
        return Some(Place::Session(point));
    }
    let secs = if ended { d.total_secs? } else { world.snap.time_pos };
    Some(Place::Shelf { slug: d.key.clone(), secs, saved_at })
}

/// How much older the notices are at frame time `now`, in seconds; `clock`
/// is the time they were last aged at. While the picker covers them they do
/// not age at all, and that time is never made up for once it closes.
fn notice_step(clock: &mut Option<f64>, now: f64, covered: bool) -> Option<f32> {
    if covered {
        *clock = None;
        return None;
    }
    let then = clock.replace(now).unwrap_or(now);
    Some((now - then).max(0.0) as f32)
}

/// How long closing the desk waits for the player to save the place and stop.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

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
        if let Some(step) = self.removal.finish() {
            if let pending::Ended::Quietly(Err(e)) = step.run(&self.base) {
                eprintln!("ear: could not finish removing: {e}");
            }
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

        self.keys(ctx);
        self.update_title(ctx);

        let tokens = theme::Tokens::of(self.prefs.look);
        let world = self.world.clone();
        let next = match world.phase {
            Phase::Nothing | Phase::Ended => self.continue_row(),
            _ => None,
        };
        let continue_title = next.as_ref().filter(|_| world.phase == Phase::Nothing).map(|r| r.title.clone());
        // Below 720 points the shelf panel is not docked: a strip at the top
        // of the main area brings it, slid in over the text. A wide window
        // shows the strip too while the panel is hidden.
        let narrow = narrow(ctx);
        if !narrow {
            self.shelf_slid_in = false;
        }
        let docked = !narrow && self.prefs.shelf_open;
        let in_flight = self.start_in_flight();
        if in_flight != self.poller_told_starting {
            self.poller_told_starting = in_flight;
            self.poller.set_start_in_flight(in_flight);
            self.poller.nudge();
        }
        let starting = in_flight && world.phase == Phase::Nothing;
        let player_out = egui::Panel::bottom("player")
            .exact_size(player::HEIGHT)
            .resizable(false)
            .frame(egui::Frame::new().fill(tokens.panel))
            .show(ui, |ui| {
                player::show(ui, &world, starting, narrow, &tokens, &mut self.prefs, continue_title.as_deref())
            });
        let player_rect = player_out.response.rect;
        for ev in player_out.inner {
            self.perform(ev);
        }
        let groups = shelf_panel::groups(&world, &self.removal.gone());
        let playing = world.phase == Phase::Playing;
        let mut strip_top = None;
        if docked {
            let frame = egui::Frame::new().fill(tokens.panel).inner_margin(egui::Margin {
                left: 12,
                right: 12,
                top: 14,
                bottom: 14,
            });
            // Never so wide that the main area drops under 360 points.
            let widest = (ctx.content_rect().width() - 360.0).clamp(220.0, 520.0);
            let ev = egui::Panel::left("library")
                .default_size(shelf_panel::WIDTH)
                .size_range(220.0..=widest)
                .frame(frame)
                .show(ui, |ui| shelf_panel::show(ui, &mut self.shelf, &groups, playing, &tokens, &self.prefs))
                .inner;
            if let Some(ev) = ev {
                self.shelf_event(ev);
            }
        } else {
            let strip = egui::Panel::top("strip")
                .exact_size(shelf_panel::STRIP_H)
                .resizable(false)
                .frame(egui::Frame::new().fill(tokens.page))
                .show(ui, |ui| shelf_panel::strip(ui, &tokens));
            strip_top = Some(strip.response.rect.top());
            match strip.inner {
                Some(shelf_panel::StripEvent::Shelf) if narrow => self.slide_shelf_in(),
                Some(shelf_panel::StripEvent::Shelf) => self.prefs.shelf_open = true,
                Some(shelf_panel::StripEvent::New) => self.show_composer(),
                None => {}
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
                    let last = last_continue(&self.world, &self.removal.gone());
                    let last = last.as_ref().map(|l| (l.title.as_str(), l.meta.as_str()));
                    composer_ev =
                        composer::show_front_door(ui, &mut self.composer, last, voices_ok, &self.setup, &tokens, &self.prefs);
                    None
                } else if let Some((title, frac)) = no_text(&world) {
                    reader::show_no_text(ui, &title, frac, &tokens, &self.prefs);
                    None
                } else {
                    let end = (world.phase == Phase::Ended).then(|| reader::EndOffer {
                        can_save: world
                            .doc
                            .as_ref()
                            .is_some_and(|d| d.session && !self.saved.contains(&d.key) && !self.saving.contains(&d.key)),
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

        // The shelf slid in over a narrow window, strip and all. Choosing a
        // row, New, or a click beside it closes it.
        if narrow {
            let main = central.response.rect;
            let area = egui::Rect::from_min_max(egui::pos2(main.left(), strip_top.unwrap_or(main.top())), main.max);
            let slid = shelf_panel::slide_in(
                ctx, area, self.shelf_slid_in, &mut self.shelf, &groups, playing, &tokens, &self.prefs,
            );
            if slid.dismissed || matches!(slid.event, Some(ShelfEvent::Play(_) | ShelfEvent::New)) {
                self.shelf_slid_in = false;
            }
            if let Some(ev) = slid.event {
                self.shelf_event(ev);
            }
        }
        // A panel that is not drawn keeps no menu or edit open.
        if !docked && !self.shelf_slid_in {
            self.shelf.put_away(ctx);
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

        // Notices sit just above the player, never over the picker.
        let shown = (!picker::is_open(&self.file_dialog))
            .then(|| self.notices.show(ctx, player_rect, &tokens, &self.prefs))
            .flatten();
        if let Some(a) = shown {
            let job = self.notices.acted_job();
            self.notice_action(a, job);
        }
        picker::drop_overlay(ctx, &tokens);
        self.field_focused = ctx.text_edit_focused();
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
/// shelf panel's Continue group; what was removed (`gone`) is skipped.
fn last_continue(world: &World, gone: &Gone) -> Option<Last> {
    let lib = &world.lib;
    let groups = shelf_panel::groups(world, gone);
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

/// True when the window is too narrow to dock the shelf panel and for the
/// player's title, volume and time left.
fn narrow(ctx: &egui::Context) -> bool {
    ctx.content_rect().width() < 720.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use poll::Phase;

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
    fn the_place_of_an_item_heard_to_its_end_is_its_end() {
        let doc = |session| data::ReaderDoc {
            key: "k".into(), title: "T".into(), session,
            texts: vec!["a".to_string(), "b".into(), "c".into()].into(), times: Vec::new(),
            kinds: Vec::new(), chars: Vec::new(), durations: Vec::new(),
            total_secs: Some(90.0), source: String::new(),
        };
        let world = |session, phase| World {
            snap: data::Snapshot::player_down(Default::default()), lib: Default::default(),
            doc: Some(Arc::new(doc(session))), current: Some(1), phase, voices_ok: true,
        };
        let at = |w: &World| match seen_place(w, 5) {
            Some(Place::Session(p)) => p.chunk_idx as f64,
            Some(Place::Shelf { secs, .. }) => secs,
            None => panic!("no place"),
        };
        assert_eq!(at(&world(true, Phase::Playing)), 1.0);
        assert_eq!(at(&world(true, Phase::Ended)), 2.0);
        assert_eq!(at(&world(false, Phase::Ended)), 90.0);
    }

    #[test]
    fn time_under_the_picker_does_not_age_a_notice() {
        let mut clock = None;
        assert_eq!(notice_step(&mut clock, 10.0, false), Some(0.0), "the first frame ages nothing");
        assert_eq!(notice_step(&mut clock, 12.0, false), Some(2.0));
        assert_eq!(notice_step(&mut clock, 12.5, true), None, "the picker opens");
        assert_eq!(notice_step(&mut clock, 40.0, true), None);
        assert_eq!(notice_step(&mut clock, 60.0, false), Some(0.0), "closed: the wait does not count");
        assert_eq!(notice_step(&mut clock, 61.0, false), Some(1.0));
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
