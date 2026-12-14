mod data;
mod follow;
mod icons;
mod player;
mod poll;
mod prefs;
mod reader;
mod theme;

use ear::config::{self, Config};
use ear::mpv::Mpv;
use player::PlayerEvent;
use poll::{Poller, World};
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
    capture_text: String,
    capture_path: String,
    status: String,
    rm_armed: Option<(String, Instant)>,
    setup_ok: bool,
    setup_running: bool,
    in_flight: usize,
    file_dialog: egui_file_dialog::FileDialog,
    bg_tx: mpsc::Sender<String>,
    bg_rx: mpsc::Receiver<String>,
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
            capture_text: String::new(),
            capture_path: String::new(),
            status: String::new(),
            rm_armed: None,
            setup_ok: ear::engine::engine_available(&base),
            setup_running: false,
            in_flight: 0,
            file_dialog: egui_file_dialog::FileDialog::new(),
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

    fn set_status(&mut self, msg: impl Into<String>) {
        self.status = msg.into();
    }

    fn mpv_do(&mut self, f: impl FnOnce(&Mpv) -> anyhow::Result<()>) {
        match Mpv::connect() {
            Ok(mpv) => {
                if let Err(e) = f(&mpv) {
                    self.set_status(format!("mpv: {e}"));
                }
            }
            Err(_) => self.set_status("nothing playing"),
        }
        self.poller.nudge();
    }

    /// Takes the poller's latest look and the reports of finished background jobs.
    fn refresh(&mut self) {
        self.world = self.poller.world();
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
        while let Ok(msg) = self.bg_rx.try_recv() {
            if msg.starts_with("setup") {
                self.setup_running = false;
                self.setup_ok = ear::engine::engine_available(&self.base);
            } else {
                self.in_flight = self.in_flight.saturating_sub(1);
            }
            self.status = msg;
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
                    self.set_status(format!("{e}"));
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
        // The file dialog reads its own keys (Escape cancels it): take none.
        if matches!(self.file_dialog.state(), egui_file_dialog::DialogState::Open) {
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
                Err(e) => return self.set_status(format!("{e}")),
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

    fn spawn_text(&mut self, text: String, to_shelf: bool) {
        let (base, cfg, tx) = (self.base.clone(), self.cfg.clone(), self.bg_tx.clone());
        let ctx = self.ctx.clone();
        self.in_flight += 1;
        self.set_status(if to_shelf { "rendering to shelf…" } else { "synthesizing…" });
        std::thread::spawn(move || {
            let ing = ear::ingest::ingest_text_plain(&text, "desk paste");
            let title = ing.title.clone();
            let r = if to_shelf {
                ear::shelf::add(&base, vec![ing], &cfg)
            } else {
                ear::play::speak(&base, vec![ing], &Default::default(), &cfg)
            };
            let _ = tx.send(match r {
                Ok(()) => format!("ok: {title}"),
                Err(e) => format!("error: {e}"),
            });
            ctx.request_repaint();
        });
    }

    fn spawn_resume(&mut self, sid: String, title: String) {
        let (base, cfg, tx) = (self.base.clone(), self.cfg.clone(), self.bg_tx.clone());
        let ctx = self.ctx.clone();
        self.in_flight += 1;
        self.set_status(format!("resuming {title}"));
        std::thread::spawn(move || {
            let r = ear::play::resume_session(&base, &cfg, &sid).and_then(|r| match r.missing_from {
                Some(from) => ear::play::continue_session(&base, &cfg, &sid, from, r.activation),
                None => Ok(()),
            });
            let _ = tx.send(match r {
                Ok(()) => format!("ok: resumed {title}"),
                Err(e) => format!("error: {e}"),
            });
            ctx.request_repaint();
        });
    }

    fn spawn_inputs(&mut self, inputs: Vec<String>, to_shelf: bool) {
        let (base, cfg, tx) = (self.base.clone(), self.cfg.clone(), self.bg_tx.clone());
        let ctx = self.ctx.clone();
        self.in_flight += 1;
        self.set_status(if to_shelf { "rendering to shelf…" } else { "ingesting…" });
        std::thread::spawn(move || {
            let mut ings = Vec::new();
            for arg in &inputs {
                match ear::ingest::ingest(&ear::ingest::classify(arg)) {
                    Ok(i) => ings.push(i),
                    Err(e) => {
                        let _ = tx.send(format!("error: {arg}: {e}"));
                        ctx.request_repaint();
                        return;
                    }
                }
            }
            let desc = ings.first().map(|i| i.title.clone()).unwrap_or_default();
            let r = if to_shelf {
                ear::shelf::add(&base, ings, &cfg)
            } else {
                ear::play::speak(&base, ings, &Default::default(), &cfg)
            };
            let _ = tx.send(match r {
                Ok(()) => format!("ok: {desc}"),
                Err(e) => format!("error: {e}"),
            });
            ctx.request_repaint();
        });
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
        self.refresh();
        self.apply_first_run_zoom(ctx);
        // egui's own zoom keys reach 0.2 and 5.0; the desk supports 0.5 to 3.0.
        // Set only when out of range: an idle desk is not woken by this.
        let zoom = ctx.zoom_factor();
        if prefs::clamp_zoom(zoom) != zoom {
            ctx.set_zoom_factor(prefs::clamp_zoom(zoom));
        }

        self.keys(ctx);
        self.update_title(ctx);

        let tokens = theme::Tokens::of(self.prefs.look);
        let world = self.world.clone();
        let events = egui::Panel::bottom("player")
            .exact_size(player::HEIGHT)
            .resizable(false)
            .frame(egui::Frame::new().fill(tokens.panel))
            .show(ui, |ui| player::show(ui, &world, narrow(ctx), &tokens, &mut self.prefs))
            .inner;
        for ev in events {
            self.perform(ev);
        }
        if !self.setup_ok {
            egui::Panel::top("setup_banner").show(ui, |ui| ui_setup_banner(ui, self));
        }
        // The old status line and capture strip sit directly above the player,
        // and the old shelf list on the left; a later plan replaces all three.
        egui::Panel::bottom("status")
            .show(ui, |ui| ui.label(egui::RichText::new(&self.status).weak()));
        egui::Panel::bottom("capture").show(ui, |ui| ui_capture(ui, self));
        if !narrow(ctx) {
            egui::Panel::left("library")
                .default_size(260.0)
                .size_range(120.0..=600.0)
                .show(ui, |ui| ui_library(ui, self));
        }
        // The menu may have changed the look this frame.
        let tokens = theme::Tokens::of(self.prefs.look);
        let seek = egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(tokens.page))
            .show(ui, |ui| {
                reader::show(ui, &mut self.reader, &self.world, &tokens, &self.prefs)
            })
            .inner;
        if let Some(reader::ReaderEvent::Seek(i)) = seek {
            self.seek_paragraph(i);
        }

        for f in ctx.input(|i| i.raw.dropped_files.clone()) {
            self.spawn_inputs(vec![f.path().display().to_string()], false);
        }

        self.file_dialog.update(ctx);
        if let Some(path) = self.file_dialog.take_picked() {
            self.capture_path = path.display().to_string();
        }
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
            app.setup_running = true;
            let tx = app.bg_tx.clone();
            let ctx = app.ctx.clone();
            std::thread::spawn(move || {
                let exe = std::env::current_exe()
                    .ok()
                    .map(|me| me.with_file_name("ear-cli"))
                    .filter(|p| p.is_file())
                    .unwrap_or_else(|| "ear-cli".into());
                let out = std::process::Command::new(exe).arg("setup").output();
                let _ = tx.send(match out {
                    Ok(o) if o.status.success() => "setup complete — engines ready".into(),
                    Ok(o) => format!(
                        "setup failed: {}",
                        String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("unknown error")
                    ),
                    Err(e) => format!("setup failed to launch: {e}"),
                });
                ctx.request_repaint();
            });
        }
    });
}

fn ui_library(ui: &mut egui::Ui, app: &mut Desk) {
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
                            match ear::shelf::respawn_render(&app.base, &slug) {
                                Ok(()) => app.set_status(format!("retrying render: {slug}")),
                                Err(e) => app.set_status(format!("{e}")),
                            }
                            app.poller.nudge();
                        }
                        if ui.small_button("dismiss").clicked() {
                            match ear::shelf::dismiss_render(&app.base, &slug) {
                                Ok(()) => app.set_status(format!("dismissed render: {slug}")),
                                Err(e) => app.set_status(format!("{e}")),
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
                    match ear::shelf::play_item(&app.base, &slug) {
                        Ok(()) => app.set_status(format!("playing shelf: {slug}")),
                        Err(e) => app.set_status(format!("{e}")),
                    }
                    app.poller.nudge();
                }
                let key = format!("shelf:{slug}");
                if armed_remove_button(ui, app, &key) {
                    match ear::shelf::remove_item(&app.base, &slug) {
                        Ok(t) => {
                            app.set_status(format!("removed: {t}"));
                            app.poller.nudge();
                        }
                        Err(e) => app.set_status(format!("{e}")),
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
                            app.set_status(format!("cleared resume point: {title}"));
                            app.poller.nudge();
                        }
                        Err(e) => app.set_status(format!("{e}")),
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

fn ui_capture(ui: &mut egui::Ui, app: &mut Desk) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::multiline(&mut app.capture_text)
                .hint_text("paste text to hear…")
                .desired_rows(2)
                .desired_width(ui.available_width() - 220.0),
        );
        ui.vertical(|ui| {
            if ui.button("🔊 Speak now").clicked() && !app.capture_text.trim().is_empty() {
                let text = std::mem::take(&mut app.capture_text);
                app.spawn_text(text, false);
            }
            if ui.button("📚 Add to shelf").clicked() && !app.capture_text.trim().is_empty() {
                let text = std::mem::take(&mut app.capture_text);
                app.spawn_text(text, true);
            }
        });
    });
    ui.horizontal(|ui| {
        if ui.button("📂").on_hover_text("pick a file to read").clicked() {
            app.file_dialog.pick_file();
        }
        ui.add(
            egui::TextEdit::singleline(&mut app.capture_path)
                .hint_text("URL or file path…")
                .desired_width(ui.available_width() - 260.0),
        );
        if app.in_flight > 0 {
            ui.spinner();
            ui.label(egui::RichText::new("working…").weak());
        }
        if ui.button("🔊 Speak").clicked() && !app.capture_path.trim().is_empty() {
            let arg = std::mem::take(&mut app.capture_path);
            app.spawn_inputs(vec![arg], false);
        }
        if ui.button("📚 Shelf").clicked() && !app.capture_path.trim().is_empty() {
            let arg = std::mem::take(&mut app.capture_path);
            app.spawn_inputs(vec![arg], true);
        }
    });
    ui.add_space(4.0);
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
