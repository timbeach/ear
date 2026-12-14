mod data;
mod follow;
mod poll;
mod prefs;
mod theme;

use ear::config::{self, Config};
use ear::mpv::Mpv;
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
            let prefs = saved.unwrap_or_default();
            theme::install_fonts(&cc.egui_ctx);
            theme::apply(&cc.egui_ctx, &theme::Tokens::of(prefs.look));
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
    /// The paragraph shown last frame, so the reader scrolls only when it moves.
    last_current: Option<usize>,
    /// Wakes the window when a background job reports back.
    ctx: egui::Context,
    last_setup_check: Instant,
    follow: bool,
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
}

impl Desk {
    fn new(prefs: Prefs, first_run: bool, ctx: egui::Context) -> Self {
        let base = config::data_dir();
        let (bg_tx, bg_rx) = mpsc::channel();
        let poller = Poller::spawn(base.clone(), ctx.clone());
        Desk {
            world: poller.world(),
            poller,
            last_current: None,
            ctx,
            last_setup_check: Instant::now(),
            follow: true,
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
            self.mpv_do(move |mpv| {
                mpv.cmd(vec![
                    serde_json::json!("seek"),
                    serde_json::json!(start),
                    serde_json::json!("absolute"),
                ])
                .map(|_| ())
            });
        }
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
            let r = ear::play::resume_session(&base, &cfg, &sid).and_then(|next| match next {
                Some(from) => ear::play::continue_session(&base, &cfg, &sid, from),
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
        let ctx = &ui.ctx().clone();
        self.refresh();
        self.apply_first_run_zoom(ctx);

        egui::Panel::top("player").show(ui, |ui| ui_player_bar(ui, self));
        if !self.setup_ok {
            egui::Panel::top("setup_banner").show(ui, |ui| ui_setup_banner(ui, self));
        }
        egui::Panel::bottom("status")
            .show(ui, |ui| ui.label(egui::RichText::new(&self.status).weak()));
        egui::Panel::bottom("capture").show(ui, |ui| ui_capture(ui, self));
        egui::Panel::left("library")
            .default_size(260.0)
            .size_range(120.0..=600.0)
            .show(ui, |ui| ui_library(ui, self));
        egui::CentralPanel::default().show(ui, |ui| ui_reader(ui, self));

        for f in ctx.input(|i| i.raw.dropped_files.clone()) {
            self.spawn_inputs(vec![f.path().display().to_string()], false);
        }

        self.file_dialog.update(ctx);
        if let Some(path) = self.file_dialog.take_picked() {
            self.capture_path = path.display().to_string();
        }

        self.last_current = self.world.current;
    }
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

fn ui_player_bar(ui: &mut egui::Ui, app: &mut Desk) {
    // horizontal_wrapped: at high zoom the bar flows onto a second line
    // instead of pushing controls off the window edge.
    ui.horizontal_wrapped(|ui| {
        let world = app.world.clone();
        let icon = if world.snap.paused || world.snap.pos < 0 { "▶" } else { "⏸" };
        if ui.button(icon).clicked() {
            app.mpv_do(|m| m.toggle());
        }
        if ui.button("⏮¶").clicked() {
            app.mpv_do(|m| m.prev());
        }
        if ui.button("⏭¶").clicked() {
            app.mpv_do(|m| m.next());
        }
        match (&world.doc, world.current) {
            (Some(doc), cur) => {
                ui.scope(|ui| {
                    ui.set_max_width(280.0);
                    ui.add(egui::Label::new(egui::RichText::new(&doc.title).strong()).truncate())
                        .on_hover_text(&doc.title);
                });
                if let Some(c) = cur {
                    ui.label(format!("¶ {}/{}", c + 1, doc.texts.len()));
                }
            }
            (None, _) => {
                ui.label(egui::RichText::new("idle").weak());
            }
        }
        ui.separator();
        let mut speed = world.snap.speed as f32;
        if ui
            .add(egui::Slider::new(&mut speed, 0.5..=3.0).text("speed"))
            .drag_stopped()
        {
            app.mpv_do(move |m| m.set_speed(speed as f64));
        }
        let mut vol = world.snap.volume as f32;
        if ui
            .add(egui::Slider::new(&mut vol, 0.0..=130.0).text("vol"))
            .drag_stopped()
        {
            app.mpv_do(move |m| m.set_volume(vol as f64));
        }
        ui.checkbox(&mut app.follow, "follow");
    });
}

fn ui_reader(ui: &mut egui::Ui, app: &mut Desk) {
    let world = app.world.clone();
    let Some(doc) = world.doc.as_ref() else {
        ui.centered_and_justified(|ui| {
            ui.label(
                egui::RichText::new("nothing playing — capture below, or pick from the library")
                    .weak(),
            );
        });
        return;
    };
    let texts = Arc::clone(&doc.texts);
    let cur = world.current;
    let moved = world.current != app.last_current;
    let family = egui::FontFamily::Proportional;
    let mut clicked: Option<usize> = None;
    let scrolled = ui.input(|i| {
        i.events.iter().any(|e| {
            matches!(e, egui::Event::MouseWheel { delta, modifiers, .. } if delta.y != 0.0 && !modifiers.shift)
        })
    });
    if scrolled {
        app.follow = false;
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false; 2])
        .show(ui, |ui| {
            ui.add_space(8.0);
            for (i, text) in texts.iter().enumerate() {
                let is_cur = Some(i) == cur;
                let rt = egui::RichText::new(text).font(egui::FontId::new(17.0, family.clone()));
                let rt = if is_cur { rt.strong() } else { rt.weak() };
                let label = egui::Label::new(rt).wrap().sense(egui::Sense::click());
                let resp = if is_cur {
                    egui::Frame::new()
                        .fill(ui.visuals().selection.bg_fill.gamma_multiply(0.25))
                        .inner_margin(6.0)
                        .corner_radius(4.0)
                        .show(ui, |ui| ui.add(label))
                        .inner
                } else {
                    ui.add(label)
                };
                if is_cur && app.follow && moved {
                    resp.scroll_to_me(Some(egui::Align::Center));
                }
                if resp.clicked() {
                    clicked = Some(i);
                }
                ui.add_space(10.0);
            }
        });
    if let Some(i) = clicked {
        app.seek_paragraph(i);
    }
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
