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

use composer::{Composer, ComposerEvent, Payload};
use ear::config::{self, Config};
use ear::mpv::Mpv;
use notices::{plain_error, plain_error_at, Notice, NoticeAction, NoticeId, Notices};
use player::PlayerEvent;
use poll::{Phase, Poller, World};
use prefs::Prefs;
use eframe::egui;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn main() -> eframe::Result {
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
    last_setup_check: Instant,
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
    rm_armed: Option<(String, Instant)>,
    setup_ok: bool,
    setup_running: bool,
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
    /// slower than 16 ms are reported on stderr, timed from this start.
    framelog: Option<Instant>,
}

impl Desk {
    fn new(prefs: Prefs, first_run: bool, ctx: egui::Context) -> Self {
        let base = config::data_dir();
        let (bg_tx, bg_rx) = mpsc::channel();
        let poller = Poller::spawn(base.clone(), ctx.clone());
        Desk {
            world: poller.world(),
            poller,
            reader: reader::ReaderState::default(),
            ctx,
            last_setup_check: Instant::now(),
            composer: Composer::default(),
            door_shown: false,
            picking: false,
            sheet_before_pick: false,
            listens: 0,
            notices: Notices::default(),
            notice_clock: None,
            rm_armed: None,
            setup_ok: ear::engine::engine_available(&base),
            setup_running: false,
            file_dialog: picker::new_dialog(),
            cfg: config::load(),
            bg_tx,
            bg_rx,
            base,
            prefs,
            pending_first_run_zoom: first_run,
            window_title: "ear".into(),
            speed_asked: None,
            framelog: std::env::var_os("EAR_DESK_FRAMELOG").map(|_| Instant::now()),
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
            // Nothing can be undone yet; removing gains an Undo later.
            NoticeAction::Undo => {}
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
        // Nothing carries Undo yet, so an expired notice needs no finishing.
        let _expired = self.notices.tick(dt);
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
            self.world = world;
        }
        if !self.setup_ok && !self.setup_running {
            // catches the user running ear-cli setup in a terminal instead;
            // at most once a second, and only while voices are missing
            if self.last_setup_check.elapsed() >= Duration::from_secs(1) {
                self.setup_ok = ear::engine::engine_available(&self.base);
                self.last_setup_check = Instant::now();
            }
            if !self.setup_ok {
                self.ctx.request_repaint_after(Duration::from_secs(1));
            }
        }
        while let Ok(report) = self.bg_rx.try_recv() {
            match report {
                Report::Setup(result) => {
                    self.setup_running = false;
                    self.setup_ok = ear::engine::engine_available(&self.base);
                    self.notify(setup_notice(result), None);
                }
                Report::Done { notice, job } => {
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
        // The player's keys act only while it holds the item. They are taken
        // either way, so a press now does not reach a widget instead.
        if player::transport_live(self.world.phase) {
            if toggle % 2 == 1 {
                self.perform(PlayerEvent::Toggle);
            }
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
            Job::Resume { sid, title } => self.spawn_resume(sid, title),
            Job::PlayShelf { slug } => self.play_shelf(slug),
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

    fn spawn_resume(&mut self, sid: String, title: String) {
        let (base, cfg) = (self.base.clone(), self.cfg.clone());
        let job = Job::Resume { sid: sid.clone(), title };
        self.spawn_job(job, move || {
            let r = ear::play::resume_session(&base, &cfg, &sid).and_then(|r| match r.missing_from {
                Some(from) => ear::play::continue_session(&base, &cfg, &sid, from, r.activation),
                None => Ok(()),
            });
            r.err().map(|e| plain_error(&format!("{e:#}"), None))
        });
    }

    /// Starts a shelf item on a background thread: the player may first
    /// have to be started, which can take seconds.
    fn play_shelf(&mut self, slug: String) {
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
            ComposerEvent::ContinueLast => match last_continue(&self.world.lib) {
                Some(Last { target: Target::Session(sid), title, .. }) => self.spawn_resume(sid, title),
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

    /// Runs `ear-cli setup` on a background thread, once at a time.
    fn start_setup(&mut self) {
        if self.setup_running {
            return;
        }
        self.setup_running = true;
        let (tx, ctx) = (self.bg_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let exe = std::env::current_exe()
                .ok()
                .map(|me| me.with_file_name("ear-cli"))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| "ear-cli".into());
            let out = std::process::Command::new(exe).arg("setup").output();
            let _ = tx.send(Report::Setup(match out {
                Ok(o) if o.status.success() => Ok(()),
                Ok(o) => Err(String::from_utf8_lossy(&o.stderr)
                    .lines()
                    .last()
                    .unwrap_or("unknown error")
                    .to_string()),
                Err(e) => Err(format!("ear-cli may be missing: {e}")),
            }));
            ctx.request_repaint();
        });
    }
}

/// A job the desk ran on a background thread, kept so it can run again.
#[derive(Clone)]
enum Job {
    Submit { payload: Payload, to_shelf: bool },
    Resume { sid: String, title: String },
    PlayShelf { slug: String },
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
enum Report {
    /// A job ended; `notice` says how, when that needs saying.
    Done { notice: Option<Notice>, job: Job },
    /// Voice setup ended, with the last line it printed on failure.
    Setup(Result<(), String>),
    /// A listen's text is ready and it is starting (true), or it ended (false).
    Listening(bool),
    /// The text of a submission is ready (or its job ended): the notice
    /// saying it was being opened goes.
    Opened(NoticeId),
    /// The clipboard's text, or the raw error from reading it.
    Clipboard(Result<String, String>),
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

fn setup_notice(result: Result<(), String>) -> Notice {
    match result {
        Ok(()) => Notice::info("Voices are ready. Paste something and press Listen now."),
        Err(detail) => Notice {
            detail: Some(detail),
            action: Some(NoticeAction::DownloadVoices),
            ..Notice::error("The voices didn't install. Check your connection and try again.")
        },
    }
}

impl eframe::App for Desk {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.prefs);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let started = self.framelog.map(|_| Instant::now());
        self.frame(ui);
        if let (Some(since), Some(started)) = (self.framelog, started) {
            let took = started.elapsed();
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
        let player_out = egui::Panel::bottom("player")
            .exact_size(player::HEIGHT)
            .resizable(false)
            .frame(egui::Frame::new().fill(tokens.panel))
            .show(ui, |ui| player::show(ui, &world, narrow(ctx), &tokens, &mut self.prefs));
        let player_rect = player_out.response.rect;
        for ev in player_out.inner {
            self.perform(ev);
        }
        if !self.setup_ok {
            egui::Panel::top("setup_banner").show(ui, |ui| ui_setup_banner(ui, self));
        }
        // The old shelf list sits on the left until a later task replaces it.
        if !narrow(ctx) {
            egui::Panel::left("library")
                .default_size(260.0)
                .size_range(120.0..=600.0)
                .show(ui, |ui| ui_library(ui, self));
        }
        // The menu may have changed the look this frame.
        let tokens = theme::Tokens::of(self.prefs.look);
        let voices_ok = self.setup_ok;
        let mut composer_ev = None;
        let central = egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(tokens.page))
            .show(ui, |ui| {
                if door {
                    let last = last_continue(&self.world.lib);
                    let last = last.as_ref().map(|l| (l.title.as_str(), l.meta.as_str()));
                    composer_ev =
                        composer::show_front_door(ui, &mut self.composer, last, voices_ok, &tokens, &self.prefs);
                    None
                } else {
                    reader::show(ui, &mut self.reader, &self.world, &tokens, &self.prefs)
                }
            });
        if let Some(reader::ReaderEvent::Seek(i)) = central.inner {
            self.seek_paragraph(i);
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
/// resume point or a shelf item's saved position.
fn last_continue(lib: &data::Library) -> Option<Last> {
    let session = lib.resume.iter().max_by_key(|r| r.saved_at).map(|r| {
        let last = Last {
            title: data::display_title(&r.title),
            meta: format!("Stopped at paragraph {}", r.chunk_idx + 1),
            target: Target::Session(r.session.clone()),
        };
        (r.saved_at, last)
    });
    let shelf = lib
        .shelf
        .iter()
        .filter_map(|s| s.resume_secs.map(|secs| (s, secs)))
        .max_by_key(|(s, _)| s.resume_at)
        .map(|(s, secs)| {
            let left = s.duration.map(|d| (d - secs).max(0.0));
            let meta = match (secs >= 60.0, left) {
                (true, Some(l)) => format!("{} in, {} left", span(secs), span(l)),
                (true, None) => format!("{} in", span(secs)),
                (false, Some(l)) => format!("{} left", span(l)),
                (false, None) => "On your shelf".to_string(),
            };
            let last = Last {
                title: data::display_title(&s.title),
                meta,
                target: Target::Shelf(s.slug.clone()),
            };
            (s.resume_at, last)
        });
    match (session, shelf) {
        (Some(a), Some(b)) => Some(if b.0 > a.0 { b.1 } else { a.1 }),
        (a, b) => a.or(b).map(|(_, l)| l),
    }
}

/// A length in words: "under a minute", "12 min", "6 h 20 min".
fn span(secs: f64) -> String {
    let mins = (secs / 60.0).round() as u64;
    match (mins / 60, mins % 60) {
        (0, 0) => "under a minute".to_string(),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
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

/// First-run banner: shown until a TTS engine exists. GUI-first users may
/// never read a terminal — give them the setup button right here.
fn ui_setup_banner(ui: &mut egui::Ui, app: &mut Desk) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            egui::RichText::new("⚠ voice engines aren't set up yet — ear can't speak")
                .strong()
                .color(ui.visuals().warn_fg_color),
        );
        if app.setup_running {
            ui.spinner();
            ui.label(egui::RichText::new("running ear-cli setup… (downloads ~400 MB of voice models)").weak());
        } else if ui.button("Run setup now").clicked() {
            app.start_setup();
        }
    });
}

fn ui_library(ui: &mut egui::Ui, app: &mut Desk) {
    ui.add_space(12.0);
    let tokens = theme::Tokens::of(app.prefs.look);
    if composer::new_button(ui, &tokens) {
        app.show_composer();
    }
    ui.add_space(6.0);
    let world = app.world.clone();
    egui::ScrollArea::vertical().show(ui, |ui| {
        if !world.lib.rendering.is_empty() {
            ui.label(egui::RichText::new("RENDERING").small().strong());
            let jobs: Vec<(String, usize, usize, bool, Option<String>)> = world
                .lib
                .rendering
                .iter()
                .map(|r| (r.slug.clone(), r.done, r.total, r.stalled, r.error.clone()))
                .collect();
            for (slug, done, total, stalled, error) in jobs {
                ui.add(egui::Label::new(&slug).truncate());
                if stalled {
                    let msg = egui::RichText::new("✖ render failed")
                        .color(ui.visuals().error_fg_color)
                        .strong();
                    let resp = ui.label(msg);
                    if let Some(e) = &error {
                        resp.on_hover_text(e);
                    }
                    ui.horizontal(|ui| {
                        if ui.small_button("retry").clicked() {
                            if let Err(e) = ear::shelf::respawn_render(&app.base, &slug) {
                                app.fail(&e);
                            }
                            app.poller.nudge();
                        }
                        if ui.small_button("dismiss").clicked() {
                            if let Err(e) = ear::shelf::dismiss_render(&app.base, &slug) {
                                app.fail(&e);
                            }
                            app.poller.nudge();
                        }
                    });
                } else {
                    let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                    ui.add(egui::ProgressBar::new(frac).text(format!("{done}/{total}")));
                }
            }
            ui.separator();
        }
        ui.label(egui::RichText::new("SHELF").small().strong());
        let items: Vec<(String, String, Option<f64>)> = world
            .lib
            .shelf
            .iter()
            .map(|s| (s.slug.clone(), s.title.clone(), s.resume_secs))
            .collect();
        if items.is_empty() {
            ui.label(egui::RichText::new("empty — add files below").weak());
        }
        for (slug, title, resume) in items {
            let label = match resume {
                Some(s) => format!("{title}  ({:.0}m{:02.0}s)", s / 60.0, s % 60.0),
                None => title,
            };
            ui.horizontal(|ui| {
                // Truncating fixed-width title button: the panel's drag width
                // rules the titles, never the other way around.
                if left_title_button(ui, &label) {
                    app.play_shelf(slug.clone());
                }
                let key = format!("shelf:{slug}");
                if armed_remove_button(ui, app, &key) {
                    match ear::shelf::remove_item(&app.base, &slug) {
                        Ok(t) => {
                            app.notices.push(Notice::info(format!("Removed {}.", data::notice_title(&t))));
                            app.poller.nudge();
                        }
                        Err(e) => app.fail(&e),
                    }
                }
            });
        }
        ui.separator();
        ui.label(egui::RichText::new("RESUME").small().strong());
        let points: Vec<(String, String, usize)> = world
            .lib
            .resume
            .iter()
            .map(|r| (r.session.clone(), r.title.clone(), r.chunk_idx))
            .collect();
        if points.is_empty() {
            ui.label(egui::RichText::new("no resume points").weak());
        }
        for (sid, title, idx) in points {
            ui.horizontal(|ui| {
                let label = format!("⏸ {title} ¶{}", idx + 1);
                if left_title_button(ui, &label) {
                    app.spawn_resume(sid.clone(), title.clone());
                }
                let key = format!("resume:{sid}");
                if armed_remove_button(ui, app, &key) {
                    match ear::play::clear_resume(&app.base, &sid) {
                        Ok(()) => {
                            let t = data::notice_title(&title);
                            app.notices.push(Notice::info(format!("Removed {t} from Continue.")));
                            app.poller.nudge();
                        }
                        Err(e) => app.fail(&e),
                    }
                }
            });
        }
    });
}

/// Fixed-width, truncating, LEFT-aligned title button. egui deliberately
/// centers button text in horizontal layouts (Layout::left_to_right sets
/// main_align: Center), so we allocate the row slot with main_align: Min.
fn left_title_button(ui: &mut egui::Ui, label: &str) -> bool {
    let w = (ui.available_width() - 46.0).max(40.0);
    let h = ui.spacing().interact_size.y;
    ui.allocate_ui_with_layout(
        egui::vec2(w, h),
        egui::Layout::left_to_right(egui::Align::Center).with_main_align(egui::Align::Min),
        |ui| {
            let btn = egui::Button::new(label)
                .wrap_mode(egui::TextWrapMode::Truncate)
                .min_size(egui::vec2(w, h));
            ui.add(btn).on_hover_text(label).clicked()
        },
    )
    .inner
}

/// Two-click remove button ("x" -> "x sure?"). Returns true on the confirmed
/// second click. ASCII on purpose: the default egui fonts lack the ✕ glyph
/// and render tofu squares.
fn armed_remove_button(ui: &mut egui::Ui, app: &mut Desk, key: &str) -> bool {
    let armed = matches!(&app.rm_armed,
        Some((k, t)) if k == key && t.elapsed() < Duration::from_secs(3));
    let label = if armed { "x sure?" } else { "x" };
    if ui.small_button(label).on_hover_text("remove").clicked() {
        if armed {
            app.rm_armed = None;
            return true;
        }
        app.rm_armed = Some((key.to_string(), Instant::now()));
        // Redraw once the arming lapses, so "sure?" does not linger.
        ui.ctx().request_repaint_after(Duration::from_secs(3));
    }
    false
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
