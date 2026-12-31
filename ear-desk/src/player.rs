//! The player docked at the bottom of the desk: where you are in the item,
//! about how long is left, the transport, speed, volume and the reading
//! settings. It only draws and reports; the desk carries out what it reports.

use crate::data::{display_title, source_label, ReaderDoc, Snapshot};
use crate::icons;
use crate::poll::{Phase, World};
use crate::prefs::{self, LineWidth, Motion, Prefs};
use crate::theme::{self, Look, Tokens, BOLD, CTL_SIZE, PLAY_SIZE};
use eframe::egui::{
    self, text::LayoutJob, Align, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame,
    Id, Layout, Margin, Painter, Popup, PopupCloseBehavior, Pos2, Rect, RectAlign, Response,
    Role, Sense, Shape, Stroke, StrokeKind, TextFormat, UiBuilder, Vec2, WidgetInfo,
};
use std::time::Duration;

/// Height of the player.
pub const HEIGHT: f32 = 96.0;
/// Space inside the player's left and right edges.
const PAD_X: f32 = 18.0;
/// Space above the top line.
const PAD_TOP: f32 = 8.0;
/// Height of the top line, which is the progress bar's hit area.
const TOP_H: f32 = 28.0;
/// Space between the top line and the controls.
const ROW_GAP: f32 = 8.0;
/// Space between the count, the bar and the time left.
const LINE_GAP: f32 = 14.0;
const COUNT_MIN_W: f32 = 92.0;
const LEFT_MIN_W: f32 = 150.0;
const RAIL_H: f32 = 5.0;
const KNOB: f32 = 13.0;
/// Space between previous, play and next.
const MID_GAP: f32 = 14.0;
const MID_GAP_NARROW: f32 = 8.0;
/// Space between the groups on the right.
const RIGHT_GAP: f32 = 12.0;
/// Least space between the title and the transport.
const TITLE_GAP: f32 = 16.0;
const ICON: f32 = 22.0;
const SQ_RADIUS: u8 = 10;
const STEPPER_H: f32 = 38.0;
const STEP_W: f32 = 34.0;
/// Space between the stepper's three targets.
const STEP_GAP: f32 = 8.0;
const SPEAKER: f32 = 18.0;
const VOLUME_W: f32 = 70.0;
const VOLUME_RAIL_H: f32 = 4.0;
const VOLUME_KNOB: f32 = 10.0;
/// Height of the volume slider's hit area: no target under 36 points.
const VOLUME_HIT_H: f32 = 36.0;
/// The spinner ring around play: how far it stands out and how thick it is.
const RING_OUT: f32 = 5.0;
const RING_W: f32 = 3.0;
const RING_TURN_SECS: f64 = 0.9;
/// Shrink of a held button.
const PRESSED: f32 = 0.94;
const MENU_W: f32 = 330.0;
/// The menu's frame: its inner margin, and the least space it leaves to
/// the window's left edge.
const MENU_MARGIN: i8 = 14;
const MENU_EDGE: f32 = 8.0;
/// The anchor's distance from the window's right edge.
const MENU_RIGHT: f32 = 16.0;
const MENU_LABEL_W: f32 = 84.0;
const MENU_OPT_H: f32 = 36.0;
/// How long a control shows a value it asked for before trusting the player again.
const PENDING_SECS: f64 = 1.5;

const NOTHING_HINT: &str = "Pick something from the shelf, or paste some text.";

/// What the person asked the player to do.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum PlayerEvent {
    Toggle,
    Prev,
    Next,
    SeekPara(usize),
    SeekSecs(f64),
    Speed(f64),
    Volume(f64),
}

/// True while the player holds the item, playing or paused: only then do the
/// transport, the progress bar and their keys act.
pub fn transport_live(phase: Phase) -> bool {
    matches!(phase, Phase::Playing | Phase::Paused)
}

/// Whether play takes a press (or Space): while the player holds the item,
/// at the end (to listen again), and with nothing loaded when there is
/// something to continue.
pub fn play_enabled(phase: Phase, can_continue: bool) -> bool {
    transport_live(phase) || phase == Phase::Ended || (phase == Phase::Nothing && can_continue)
}

/// Where a point on the progress bar leads.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum SeekTarget {
    Para(usize),
    Secs(f64),
}

/// The speed `steps` tenths away from `cur`, kept within 0.5 to 3.0.
pub fn step_speed(cur: f64, steps: i32) -> f64 {
    let v = ((cur + 0.1 * steps as f64) * 10.0).round() / 10.0;
    v.clamp(0.5, 3.0)
}

/// The paragraph number the count shows, from 1: the current one, or the last
/// once the item is finished and the player holds nothing. None shows no
/// count: nothing has been heard yet, or the item has no paragraph text.
fn count_shown(phase: Phase, current: Option<usize>, paragraphs: usize) -> Option<usize> {
    if paragraphs == 0 {
        None
    } else if phase == Phase::Ended {
        Some(paragraphs)
    } else {
        current.map(|c| c + 1)
    }
}

/// How far through the item playback is, from 0.0 to 1.0: by time for an item
/// whose length is known, otherwise by paragraph.
pub fn progress(doc: &ReaderDoc, current: Option<usize>, time_pos: f64) -> f32 {
    let frac = match (doc.total_secs, current) {
        (Some(total), _) if total > 0.0 => time_pos / total,
        (_, Some(c)) if !doc.texts.is_empty() => (c + 1) as f64 / doc.texts.len() as f64,
        _ => 0.0,
    };
    frac.clamp(0.0, 1.0) as f32
}

/// The progress fill glides only across a jump at least this wide, in
/// points: a seek or a new paragraph. Playback creeping on is drawn where
/// it is, since a glide restarted by every look would never settle and the
/// window would draw at the screen's rate the whole time it plays.
const GLIDE_MIN: f32 = 4.0;

/// How long the fill takes to move from `shown` to `target` on a rail
/// `rail_w` wide: `secs` across a visible jump, else no time at all.
pub fn progress_glide(shown: f32, target: f32, rail_w: f32, secs: f32) -> f32 {
    if (target - shown).abs() * rail_w >= GLIDE_MIN { secs } else { 0.0 }
}

/// Where a click at `frac` along the bar should go.
pub fn seek_target(doc: &ReaderDoc, frac: f32) -> SeekTarget {
    let frac = frac.clamp(0.0, 1.0);
    match doc.total_secs {
        Some(total) if total > 0.0 => SeekTarget::Secs(frac as f64 * total),
        _ => {
            let n = doc.texts.len();
            let i = (frac * n as f32).floor() as usize;
            SeekTarget::Para(i.min(n.saturating_sub(1)))
        }
    }
}

/// Whether a session has a paragraph before (`dir < 0`) or after the
/// current one, of `len`: the player is asked to step only then, since a
/// step past either end is an error to it. With no current paragraph the
/// player decides.
pub fn session_step(current: Option<usize>, len: usize, dir: i32) -> bool {
    match current {
        Some(c) if dir < 0 => c > 0,
        Some(c) => c + 1 < len,
        None => true,
    }
}

/// Start time of the paragraph before (`dir < 0`) or after the current one,
/// for a shelf item; `None` at either end or with no current paragraph.
pub fn neighbour_start(times: &[(f64, f64)], current: Option<usize>, dir: i32) -> Option<f64> {
    let c = current?;
    let i = if dir < 0 { c.checked_sub(1)? } else { c + 1 };
    times.get(i).map(|t| t.0)
}

/// About how long is left at the current speed, in words; empty with no
/// current paragraph. An item with no paragraph text goes by its length.
pub fn time_left(doc: &ReaderDoc, current: Option<usize>, snap: &Snapshot) -> String {
    if let (true, Some(total)) = (doc.texts.is_empty(), doc.total_secs) {
        let speed = if snap.speed > 0.0 { snap.speed } else { 1.0 };
        return ear::timeleft::label((total - snap.time_pos).max(0.0) / speed);
    }
    let Some(c) = current else { return String::new() };
    let pos = if doc.session {
        snap.time_pos
    } else {
        snap.time_pos - doc.times.get(c).map_or(snap.time_pos, |t| t.0)
    };
    ear::timeleft::label(ear::timeleft::remaining_secs(
        &doc.chars,
        &doc.durations,
        c,
        pos.max(0.0),
        snap.speed,
    ))
}

/// A time as the bar's hover shows it: `12:40` or `1:02:05`.
fn clock(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A value a control asked the player for that the poller has not reported
/// back yet. The control shows it instead of jumping back meanwhile.
#[derive(Clone, Copy)]
struct Pending {
    value: f32,
    at: f64,
}

fn set_pending(ui: &egui::Ui, id: Id, value: f32) {
    let at = ui.input(|i| i.time);
    ui.data_mut(|d| d.insert_temp(id, Pending { value, at }));
    // Look again once it has lapsed, even if nothing else wakes the window.
    ui.ctx()
        .request_repaint_after(Duration::from_secs_f64(PENDING_SECS + 0.05));
}

/// The pending value, until the player reports something within `tol` of it
/// or it lapses.
fn pending(ui: &egui::Ui, id: Id, reported: f32, tol: f32) -> Option<f32> {
    let p = ui.data(|d| d.get_temp::<Pending>(id))?;
    let now = ui.input(|i| i.time);
    if (p.value - reported).abs() <= tol || now - p.at > PENDING_SECS {
        ui.data_mut(|d| d.remove::<Pending>(id));
        return None;
    }
    Some(p.value)
}

/// The phase the player shows: getting ready from the moment the desk
/// starts something (`starting`) until the player has it.
pub fn shown_phase(phase: Phase, starting: bool) -> Phase {
    if starting && phase == Phase::Nothing { Phase::Preparing } else { phase }
}

/// Draws the player into `ui`, which should be the bottom panel, and returns
/// what the person asked for this frame. `starting` says the desk has a
/// start under way that the player does not hold yet.
pub fn show(
    ui: &mut egui::Ui,
    world: &World,
    starting: bool,
    narrow: bool,
    t: &Tokens,
    prefs: &mut Prefs,
    continue_title: Option<&str>,
) -> Vec<PlayerEvent> {
    let mut events = Vec::new();
    let full = ui.max_rect();
    ui.allocate_rect(full, Sense::hover());
    let inner = Rect::from_min_max(
        Pos2::new(full.left() + PAD_X, full.top() + PAD_TOP),
        Pos2::new(full.right() - PAD_X, full.bottom()),
    );
    let doc = world.doc.as_deref().filter(|_| world.phase != Phase::Nothing);
    let phase = shown_phase(world.phase, starting);
    let current = doc.and(world.current);

    // Top line: count, progress bar, time left.
    let top = Rect::from_min_size(inner.min, Vec2::new(inner.width(), TOP_H));
    let count_font = FontId::new(15.0, FontFamily::Proportional);
    let count_w = doc.map_or(COUNT_MIN_W, |d| {
        let n = d.texts.len();
        let widest = format!("¶ {} / {n}", "0".repeat(n.to_string().len()));
        let w = ui.painter().layout_no_wrap(widest, count_font.clone(), t.text).size().x;
        COUNT_MIN_W.max(w.ceil() + 2.0)
    });
    let count_rect = Rect::from_min_size(top.min, Vec2::new(count_w, TOP_H));
    let paragraphs = doc.map_or(0, |d| d.texts.len());
    if let Some(n) = count_shown(phase, current, paragraphs) {
        let text = format!("¶ {n} / {paragraphs}");
        in_rect(ui, count_rect, Layout::left_to_right(Align::Center), |ui| {
            theme::tabular(ui, &text, count_font.clone(), t.text);
        });
    }
    let left_text = match phase {
        Phase::Nothing => String::new(),
        Phase::Preparing => "getting ready".to_string(),
        Phase::Ended => "finished".to_string(),
        Phase::Playing | Phase::Paused => doc.map_or(String::new(), |d| time_left(d, current, &world.snap)),
    };
    let mut bar_right = top.right();
    if !narrow {
        let left_rect = Rect::from_min_max(
            Pos2::new(top.right() - LEFT_MIN_W, top.top()),
            top.max,
        );
        if !left_text.is_empty() {
            in_rect(ui, left_rect, Layout::right_to_left(Align::Center), |ui| {
                theme::tabular(ui, &left_text, FontId::new(14.0, FontFamily::Proportional), t.text2);
            });
        }
        bar_right = left_rect.left() - LINE_GAP;
    }
    let bar_rect = Rect::from_min_max(
        Pos2::new(count_rect.right() + LINE_GAP, top.top()),
        Pos2::new(bar_right, top.bottom()),
    );
    if bar_rect.width() > KNOB * 2.0 {
        progress_bar(ui, bar_rect, world, doc, current, t, prefs.motion, &mut events);
    }

    // Bottom line: title, transport, speed and the rest.
    let row = Rect::from_min_max(
        Pos2::new(inner.left(), top.bottom() + ROW_GAP),
        Pos2::new(inner.right(), top.bottom() + ROW_GAP + PLAY_SIZE),
    );
    let mid_gap = if narrow { MID_GAP_NARROW } else { MID_GAP };
    let mid_w = CTL_SIZE + mid_gap + PLAY_SIZE + mid_gap + CTL_SIZE;
    // Three targets, the gaps between them, and the outline on each side.
    let stepper_w = STEP_W * 3.0 + STEP_GAP * 2.0 + 2.0;
    let volume_w = SPEAKER + 8.0 + VOLUME_W;
    let right_w = stepper_w + RIGHT_GAP + if narrow { 0.0 } else { volume_w + RIGHT_GAP } + CTL_SIZE;
    let mid_left = if narrow {
        row.left()
    } else {
        // Centred, unless the right-hand group needs the room.
        (row.center().x - mid_w / 2.0).min(row.right() - right_w - TITLE_GAP - mid_w)
    }
    .round();
    let mid = Rect::from_min_size(Pos2::new(mid_left, row.top()), Vec2::new(mid_w, row.height()));

    if !narrow {
        let title_rect = Rect::from_min_max(row.min, Pos2::new(mid.left() - TITLE_GAP, row.bottom()));
        title_block(ui, title_rect, phase, doc, continue_title, t);
    }

    transport(ui, mid, mid_gap, world, phase, continue_title, t, prefs.motion, &mut events);

    // Right-hand group, laid out from the right edge.
    let cy = row.center().y;
    let mut x = row.right();
    let aa_rect = Rect::from_center_size(Pos2::new(x - CTL_SIZE / 2.0, cy), Vec2::splat(CTL_SIZE));
    x -= CTL_SIZE + RIGHT_GAP;
    if !narrow {
        let vol_rect = Rect::from_min_max(
            Pos2::new(x - volume_w, cy - VOLUME_HIT_H / 2.0),
            Pos2::new(x, cy + VOLUME_HIT_H / 2.0),
        );
        volume(ui, vol_rect, world, t, &mut events);
        x -= volume_w + RIGHT_GAP;
    }
    let stepper_rect = Rect::from_min_max(
        Pos2::new(x - stepper_w, cy - STEPPER_H / 2.0),
        Pos2::new(x, cy + STEPPER_H / 2.0),
    );
    stepper(ui, stepper_rect, world, t, &mut events);
    reading_settings(ui, aa_rect, full, t, prefs);

    events
}

/// Runs `add` in a child Ui confined to `rect`.
fn in_rect<R>(ui: &mut egui::Ui, rect: Rect, layout: Layout, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.scope_builder(UiBuilder::new().max_rect(rect).layout(layout), add).inner
}

#[allow(clippy::too_many_arguments)]
fn progress_bar(
    ui: &mut egui::Ui,
    rect: Rect,
    world: &World,
    doc: Option<&ReaderDoc>,
    current: Option<usize>,
    t: &Tokens,
    motion: Motion,
    events: &mut Vec<PlayerEvent>,
) {
    let id = ui.scope_id().with("progress");
    let doc = doc.filter(|d| d.total_secs.is_some_and(|s| s > 0.0) || !d.texts.is_empty());
    // Without a loaded item there is nothing to seek in: the bar only draws.
    let live = transport_live(world.phase);
    let sense = if doc.is_some() && live { Sense::CLICK | Sense::DRAG } else { Sense::hover() };
    let resp = ui.interact(rect, id, sense);
    // The rail stops half a knob short of each end, so the knob stays inside.
    let rail = Rect::from_min_max(
        Pos2::new(rect.left() + KNOB / 2.0, rect.center().y - RAIL_H / 2.0),
        Pos2::new(rect.right() - KNOB / 2.0, rect.center().y + RAIL_H / 2.0),
    );
    let painter = ui.painter();
    painter.rect_filled(rail, CornerRadius::same(3), t.line);
    let Some(doc) = doc else { return };

    let frac_at = |p: Pos2| ((p.x - rail.left()) / rail.width()).clamp(0.0, 1.0);
    let pointer = if live { resp.interact_pointer_pos().or_else(|| resp.hover_pos()) } else { None };
    let held = live && (resp.dragged() || resp.is_pointer_button_down_on());
    // At the end the player holds nothing, so there is no position to read.
    let reported = if world.phase == Phase::Ended {
        1.0
    } else {
        progress(doc, current, world.snap.time_pos)
    };
    let pending_id = id.with("pending");
    if live && (resp.drag_stopped() || resp.clicked()) {
        if let Some(p) = pointer {
            let f = frac_at(p);
            events.push(match seek_target(doc, f) {
                SeekTarget::Para(i) => PlayerEvent::SeekPara(i),
                SeekTarget::Secs(s) => PlayerEvent::SeekSecs(s),
            });
            set_pending(ui, pending_id, f);
        }
    }
    let tol = match doc.total_secs {
        Some(total) if total > 0.0 => (2.0 / total) as f32,
        _ => 1.5 / doc.texts.len().max(1) as f32,
    };
    // A new item starts its own animation, so the fill never glides across items.
    let anim = id.with(&doc.key);
    let shown = match (held, pointer) {
        (true, Some(p)) => ui.ctx().animate_value_with_time(anim, frac_at(p), 0.0),
        _ => match pending(ui, pending_id, reported, tol) {
            Some(v) => ui.ctx().animate_value_with_time(anim, v, 0.0),
            None => {
                let was = ui.data(|d| d.get_temp::<f32>(anim.with("shown"))).unwrap_or(reported);
                let secs = progress_glide(was, reported, rail.width(), motion.dur(0.25));
                ui.ctx().animate_value_with_time(anim, reported, secs)
            }
        },
    };
    ui.data_mut(|d| d.insert_temp(anim.with("shown"), shown));

    let x = rail.left() + shown * rail.width();
    let fill = Rect::from_min_max(rail.min, Pos2::new(x, rail.max.y));
    painter.rect_filled(fill, CornerRadius::same(3), t.accent);
    painter.circle_filled(Pos2::new(x, rail.center().y), KNOB / 2.0, t.accent);

    resp.widget_info(|| WidgetInfo::slider(live, shown as f64, "Position"));
    if !live {
        return;
    }
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if let Some(p) = resp.hover_pos().or(pointer) {
        let tip = match seek_target(doc, frac_at(p)) {
            SeekTarget::Para(i) => format!("¶ {}", i + 1),
            SeekTarget::Secs(s) => clock(s),
        };
        resp.on_hover_text_at_pointer(tip);
    }
}

/// The title on one line, cut short with an ellipsis, and under it the kind
/// of source. With nothing loaded: "Nothing playing yet", and what play
/// would continue.
fn title_block(
    ui: &mut egui::Ui,
    rect: Rect,
    phase: Phase,
    doc: Option<&ReaderDoc>,
    continue_title: Option<&str>,
    t: &Tokens,
) {
    if rect.width() < 40.0 {
        return;
    }
    let (title, sub) = match doc {
        Some(d) if phase != Phase::Nothing => (
            display_title(&d.title),
            Some(source_label(&d.source, !d.session).to_string()),
        ),
        _ if phase == Phase::Preparing => ("Getting ready".to_string(), None),
        _ => (
            "Nothing playing yet".to_string(),
            continue_title.map(|c| format!("Press play to continue {}", display_title(c))),
        ),
    };
    let one_line = |text: String, size: f32, color: Color32| {
        let mut job = LayoutJob::single_section(
            text,
            TextFormat::simple(FontId::new(size, FontFamily::Proportional), color),
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width());
        ui.painter().layout_job(job)
    };
    let title_g = one_line(title.clone(), 16.0, t.text);
    let sub_g = sub.map(|s| one_line(s, 13.0, t.dim));
    let gap = 2.0;
    let h = title_g.size().y + sub_g.as_ref().map_or(0.0, |g| gap + g.size().y);
    let top = (rect.center().y - h / 2.0).round();
    let title_pos = Pos2::new(rect.left(), top);
    let elided = title_g.elided;
    let title_rect = Rect::from_min_size(title_pos, title_g.size());
    ui.painter().galley(title_pos, title_g.clone(), t.text);
    if let Some(g) = sub_g {
        ui.painter()
            .galley(Pos2::new(rect.left(), top + title_g.size().y + gap), g, t.dim);
    }
    if elided {
        ui.interact(title_rect, ui.scope_id().with("title"), Sense::hover())
            .on_hover_text(title);
    }
}

/// Previous, play or pause, next.
#[allow(clippy::too_many_arguments)]
fn transport(
    ui: &mut egui::Ui,
    mid: Rect,
    gap: f32,
    world: &World,
    phase: Phase,
    continue_title: Option<&str>,
    t: &Tokens,
    motion: Motion,
    events: &mut Vec<PlayerEvent>,
) {
    let live = transport_live(world.phase);
    let cy = mid.center().y;
    let prev = Rect::from_center_size(Pos2::new(mid.left() + CTL_SIZE / 2.0, cy), Vec2::splat(CTL_SIZE));
    let play = Rect::from_center_size(
        Pos2::new(prev.right() + gap + PLAY_SIZE / 2.0, cy),
        Vec2::splat(PLAY_SIZE),
    );
    let next = Rect::from_center_size(
        Pos2::new(play.right() + gap + CTL_SIZE / 2.0, cy),
        Vec2::splat(CTL_SIZE),
    );
    if square_button(ui, prev, "prev", live, t, "Back one paragraph (Left)", "Previous paragraph", icons::prev_para) {
        events.push(PlayerEvent::Prev);
    }
    if play_button(ui, play, world, phase, continue_title, t, motion) {
        events.push(PlayerEvent::Toggle);
    }
    if square_button(ui, next, "next", live, t, "Next paragraph (Right)", "Next paragraph", icons::next_para) {
        events.push(PlayerEvent::Next);
    }
}

/// Paints a focus ring when `resp` has keyboard focus.
fn focus_ring(painter: &Painter, resp: &Response, rect: Rect, radius: CornerRadius, t: &Tokens) {
    if resp.has_focus() {
        painter.rect_stroke(rect, radius, Stroke::new(2.0, t.accent), StrokeKind::Outside);
    }
}

/// An icon button with no fill until hovered. True when clicked.
#[allow(clippy::too_many_arguments)]
fn square_button(
    ui: &mut egui::Ui,
    rect: Rect,
    salt: &str,
    enabled: bool,
    t: &Tokens,
    hover: &str,
    name: &str,
    icon: fn(&Painter, Rect, Color32),
) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let resp = ui.interact(rect, ui.scope_id().with(salt), sense);
    let painter = ui.painter();
    let hot = enabled && resp.hovered();
    let radius = CornerRadius::same(SQ_RADIUS);
    if hot {
        painter.rect_filled(rect, radius, t.raised);
    }
    let color = if !enabled {
        t.dim
    } else if hot {
        t.text
    } else {
        t.text2
    };
    let scale = if enabled && resp.is_pointer_button_down_on() { PRESSED } else { 1.0 };
    icon(painter, Rect::from_center_size(rect.center(), Vec2::splat(ICON * scale)), color);
    focus_ring(painter, &resp, rect, radius, t);
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, name));
    let resp = if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
    let resp = resp.on_hover_text(hover);
    enabled && resp.clicked()
}

/// The big round play or pause button, with a spinner ring while preparing.
/// With nothing loaded it continues the most recent item, and at the end it
/// starts the item again.
fn play_button(
    ui: &mut egui::Ui,
    rect: Rect,
    world: &World,
    phase: Phase,
    continue_title: Option<&str>,
    t: &Tokens,
    motion: Motion,
) -> bool {
    let enabled = play_enabled(phase, continue_title.is_some());
    // Drawn as live from the moment an item is chosen, or while a press
    // would start one, but it only takes a press when `enabled`.
    let shown_live = phase != Phase::Nothing || enabled;
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let resp = ui.interact(rect, ui.scope_id().with("play"), sense);
    let painter = ui.painter();
    let scale = if enabled && resp.is_pointer_button_down_on() { PRESSED } else { 1.0 };
    let r = PLAY_SIZE / 2.0 * scale;
    let c = rect.center();
    let playing = phase == Phase::Playing || (phase == Phase::Preparing && !world.snap.paused);
    let icon_rect = Rect::from_center_size(c, Vec2::splat(ICON * scale));
    if shown_live {
        painter.circle_filled(c, r, t.accent);
        if playing {
            icons::pause(painter, icon_rect, t.on_accent);
        } else {
            icons::play(painter, icon_rect, t.on_accent);
        }
    } else {
        painter.circle(c, r - 0.5, t.raised, Stroke::new(1.0, t.edge));
        icons::play(painter, icon_rect, t.dim);
    }
    if phase == Phase::Preparing && motion != Motion::Off {
        spinner_ring(ui, c, t);
    }
    if resp.has_focus() {
        painter.circle_stroke(c, PLAY_SIZE / 2.0 + 2.0, Stroke::new(2.0, t.accent));
    }
    let (name, hover) = match (phase, continue_title) {
        (Phase::Ended, _) => ("Listen again".to_string(), "Listen again (Space)".to_string()),
        (Phase::Nothing, Some(c)) => {
            let c = display_title(c);
            (format!("Continue {c}"), format!("Continue {c} (Space)"))
        }
        _ if playing => ("Pause".to_string(), "Play or pause (Space)".to_string()),
        _ => ("Play".to_string(), "Play or pause (Space)".to_string()),
    };
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, &name));
    let resp = match phase {
        _ if enabled => resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(hover),
        Phase::Preparing => resp.on_hover_text("Getting ready"),
        _ => resp.on_hover_text(NOTHING_HINT),
    };
    enabled && resp.clicked()
}

/// A turning quarter ring around play. While shown it steps about twenty
/// times a second.
fn spinner_ring(ui: &egui::Ui, c: Pos2, t: &Tokens) {
    let painter = ui.painter();
    let radius = PLAY_SIZE / 2.0 + RING_OUT - RING_W / 2.0;
    painter.circle_stroke(c, radius, Stroke::new(RING_W, t.line));
    let start = crate::reader::spin_turn(ui, RING_TURN_SECS) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
    let points = (0..=16)
        .map(|i| {
            let a = start + std::f32::consts::FRAC_PI_2 * i as f32 / 16.0;
            Pos2::new(c.x + radius * a.cos(), c.y + radius * a.sin())
        })
        .collect();
    painter.add(Shape::line(points, Stroke::new(RING_W, t.accent)));
}

/// Minus, the speed, plus, in one outlined group.
fn stepper(ui: &mut egui::Ui, rect: Rect, world: &World, t: &Tokens, events: &mut Vec<PlayerEvent>) {
    let enabled = world.snap.mpv_up;
    let speed = world.snap.speed;
    let radius = CornerRadius::same(SQ_RADIUS);
    ui.painter().rect_stroke(rect, radius, Stroke::new(1.0, t.edge), StrokeKind::Inside);
    let inner = rect.shrink(1.0);
    let cell = |i: usize| {
        Rect::from_min_size(
            Pos2::new(inner.left() + (STEP_W + STEP_GAP) * i as f32, inner.top()),
            Vec2::new(STEP_W, inner.height()),
        )
    };
    let button = |ui: &mut egui::Ui, r: Rect, salt: &str, hover: &str, name: &str| -> Response {
        let sense = if enabled { Sense::click() } else { Sense::hover() };
        let resp = ui.interact(r, ui.scope_id().with(salt), sense);
        if enabled && resp.hovered() {
            ui.painter().rect_filled(r, CornerRadius::same(SQ_RADIUS - 1), t.raised);
        }
        focus_ring(ui.painter(), &resp, r, CornerRadius::same(SQ_RADIUS - 1), t);
        resp.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, name));
        let resp = if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
        resp.on_hover_text(hover)
    };
    let glyph = |ui: &egui::Ui, r: Rect, s: &str, hot: bool| {
        let color = if !enabled { t.dim } else if hot { t.text } else { t.text2 };
        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, s, FontId::new(18.0, FontFamily::Proportional), color);
    };

    let minus = button(ui, cell(0), "slower", "Slower ([)", "Slower");
    glyph(ui, cell(0), "\u{2212}", minus.hovered());
    if enabled && minus.clicked() {
        events.push(PlayerEvent::Speed(step_speed(speed, -1)));
    }

    let value = button(ui, cell(1), "speed", "Back to 1.0×", "Normal speed");
    let text = format!("{speed:.1}×");
    let color = if enabled { t.text } else { t.dim };
    in_rect(ui, cell(1), Layout::centered_and_justified(egui::Direction::LeftToRight), |ui| {
        theme::tabular(ui, &text, FontId::new(15.0, FontFamily::Proportional), color);
    });
    if enabled && value.clicked() {
        events.push(PlayerEvent::Speed(1.0));
    }

    let plus = button(ui, cell(2), "faster", "Faster (])", "Faster");
    glyph(ui, cell(2), "+", plus.hovered());
    if enabled && plus.clicked() {
        events.push(PlayerEvent::Speed(step_speed(speed, 1)));
    }
}

/// A speaker and a short slider, 0 to 100, applied as it moves.
fn volume(ui: &mut egui::Ui, rect: Rect, world: &World, t: &Tokens, events: &mut Vec<PlayerEvent>) {
    let enabled = world.snap.mpv_up;
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + SPEAKER / 2.0, rect.center().y),
        Vec2::splat(SPEAKER),
    );
    icons::speaker(ui.painter(), icon_rect, if enabled { t.text2 } else { t.dim });
    let hit = Rect::from_min_max(Pos2::new(rect.right() - VOLUME_W, rect.top()), rect.max);
    let id = ui.scope_id().with("volume");
    let sense = if enabled { Sense::click_and_drag() } else { Sense::hover() };
    let resp = ui.interact(hit, id, sense);
    let rail = Rect::from_min_max(
        Pos2::new(hit.left() + VOLUME_KNOB / 2.0, hit.center().y - VOLUME_RAIL_H / 2.0),
        Pos2::new(hit.right() - VOLUME_KNOB / 2.0, hit.center().y + VOLUME_RAIL_H / 2.0),
    );
    let reported = world.snap.volume.clamp(0.0, 100.0) as f32;
    let pending_id = id.with("pending");
    let mut shown = pending(ui, pending_id, reported, 0.5).unwrap_or(reported);
    if enabled && (resp.dragged() || resp.is_pointer_button_down_on()) {
        if let Some(p) = resp.interact_pointer_pos() {
            let v = (((p.x - rail.left()) / rail.width()).clamp(0.0, 1.0) * 100.0).round();
            if v != shown {
                events.push(PlayerEvent::Volume(v as f64));
                set_pending(ui, pending_id, v);
                shown = v;
            }
        }
    }
    let painter = ui.painter();
    let x = rail.left() + shown / 100.0 * rail.width();
    let ink = if enabled { t.text2 } else { t.dim };
    painter.rect_filled(rail, CornerRadius::same(2), t.line);
    painter.rect_filled(Rect::from_min_max(rail.min, Pos2::new(x, rail.max.y)), CornerRadius::same(2), ink);
    painter.circle_filled(Pos2::new(x, rail.center().y), VOLUME_KNOB / 2.0, ink);
    focus_ring(painter, &resp, hit, CornerRadius::same(4), t);
    resp.widget_info(|| WidgetInfo::slider(enabled, shown as f64, "Volume"));
    let resp = if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
    resp.on_hover_text("Volume");
}

/// The `Aa` button and the menu it opens above the player.
fn reading_settings(ui: &mut egui::Ui, rect: Rect, player: Rect, t: &Tokens, prefs: &mut Prefs) {
    let menu_id = ui.scope_id().with("reading_settings");
    let open = Popup::is_id_open(ui.ctx(), menu_id);
    let resp = ui.interact(rect, ui.scope_id().with("aa"), Sense::click());
    let radius = CornerRadius::same(SQ_RADIUS);
    let hot = resp.hovered() || open;
    if hot {
        ui.painter().rect_filled(rect, radius, t.raised);
    }
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "Aa",
        FontId::new(17.0, FontFamily::Name(BOLD.into())),
        if hot { t.text } else { t.text2 },
    );
    focus_ring(ui.painter(), &resp, rect, radius, t);
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Reading settings"));
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Reading settings");
    if resp.clicked() {
        Popup::toggle_id(ui.ctx(), menu_id);
    }

    let anchor = Rect::from_min_size(Pos2::new(player.right() - MENU_RIGHT, player.top()), Vec2::ZERO);
    // Narrower in a narrow window, so it never meets the window's left edge.
    let w = MENU_W.min(player.width() - MENU_RIGHT - MENU_EDGE - 2.0 * MENU_MARGIN as f32).floor();
    let frame = Frame::new()
        .fill(t.panel)
        .stroke(Stroke::new(1.0, t.edge))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(MENU_MARGIN));
    Popup::new(menu_id, ui.ctx().clone(), anchor, ui.layer_id())
        .open_memory(None)
        .align(RectAlign::TOP_END)
        .gap(8.0)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .frame(frame)
        .width(w)
        .show(|ui| menu_rows(ui, w, t, prefs));
}

fn menu_rows(ui: &mut egui::Ui, w: f32, t: &Tokens, prefs: &mut Prefs) {
    ui.set_width(w);
    ui.spacing_mut().item_spacing = Vec2::new(8.0, 12.0);
    let row = |ui: &mut egui::Ui, label: &str, add: &mut dyn FnMut(&mut egui::Ui)| {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::new(MENU_LABEL_W, MENU_OPT_H), Sense::hover());
            ui.painter().text(
                Pos2::new(r.left(), r.center().y),
                egui::Align2::LEFT_CENTER,
                label,
                FontId::new(15.0, FontFamily::Proportional),
                t.text,
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| add(ui));
        });
    };

    row(ui, "Text size", &mut |ui| {
        if option(ui, t, "A+", false, prefs.reader_pt < prefs::READER_PT_MAX) {
            prefs.bump_reader(1);
        }
        if option(ui, t, "A\u{2212}", false, prefs.reader_pt > prefs::READER_PT_MIN) {
            prefs.bump_reader(-1);
        }
    });
    row(ui, "Line width", &mut |ui| {
        for (w, name) in [(LineWidth::Wide, "Wide"), (LineWidth::Medium, "Medium"), (LineWidth::Narrow, "Narrow")] {
            if option(ui, t, name, prefs.line_width == w, true) {
                prefs.line_width = w;
            }
        }
    });
    let mut look = prefs.look;
    row(ui, "Look", &mut |ui| {
        for (l, name) in [(Look::Paper, "Paper"), (Look::Night, "Night")] {
            if option(ui, t, name, look == l, true) {
                look = l;
            }
        }
    });
    if look != prefs.look {
        prefs.look = look;
        theme::apply(ui.ctx(), &Tokens::of(look), prefs.motion);
    }
    row(ui, "Motion", &mut |ui| {
        for (m, name) in [(Motion::Off, "Off"), (Motion::Reduced, "Reduced"), (Motion::Full, "Full")] {
            if option(ui, t, name, prefs.motion == m, true) && prefs.motion != m {
                prefs.motion = m;
                theme::apply_motion(ui.ctx(), m);
            }
        }
    });
}

/// One choice in the menu: outlined, in the accent when chosen.
fn option(ui: &mut egui::Ui, t: &Tokens, text: &str, on: bool, enabled: bool) -> bool {
    let font = FontId::new(15.0, FontFamily::Proportional);
    let color = if !enabled {
        t.dim
    } else if on {
        t.accent
    } else {
        t.text2
    };
    let g = ui.painter().layout_no_wrap(text.to_string(), font, color);
    let size = Vec2::new((g.size().x + 20.0).max(40.0).round(), MENU_OPT_H);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let radius = CornerRadius::same(8);
    if enabled && resp.hovered() {
        ui.painter().rect_filled(rect, radius, t.raised);
    }
    let edge = if on { t.accent } else { t.edge };
    ui.painter().rect_stroke(rect, radius, Stroke::new(if on { 1.5 } else { 1.0 }, edge), StrokeKind::Inside);
    ui.painter().galley(rect.center() - g.size() / 2.0, g, color);
    focus_ring(ui.painter(), &resp, rect, radius, t);
    resp.widget_info(|| WidgetInfo::selected(Role::Button, enabled, on, text));
    enabled && resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(n: usize, total: Option<f64>) -> ReaderDoc {
        let times = if total.is_some() { (0..n).map(|i| (i as f64 * 10.0, i as f64 * 10.0 + 10.0)).collect() } else { vec![] };
        ReaderDoc {
            key: "k".into(), title: "t".into(), session: total.is_none(), source: "s".into(),
            texts: (0..n).map(|i| format!("p{i}")).collect::<Vec<_>>().into(),
            kinds: vec![], chars: vec![100; n], durations: vec![None; n], total_secs: total, times,
        }
    }

    #[test]
    fn a_start_under_way_shows_as_getting_ready() {
        assert_eq!(shown_phase(Phase::Nothing, true), Phase::Preparing);
        assert_eq!(shown_phase(Phase::Nothing, false), Phase::Nothing);
        // Once the player has it, the player's own phase rules.
        assert_eq!(shown_phase(Phase::Playing, true), Phase::Playing);
        assert_eq!(shown_phase(Phase::Ended, true), Phase::Ended);
    }

    #[test]
    fn a_finished_item_counts_all_its_paragraphs() {
        assert_eq!(count_shown(Phase::Playing, Some(4), 9), Some(5));
        assert_eq!(count_shown(Phase::Preparing, None, 9), None, "not started yet");
        assert_eq!(count_shown(Phase::Ended, None, 9), Some(9));
        assert_eq!(count_shown(Phase::Ended, None, 0), None, "no paragraph text");
        assert_eq!(count_shown(Phase::Playing, Some(0), 0), None, "no paragraph text");
    }

    #[test]
    fn speed_steps_and_clamps() {
        assert_eq!(step_speed(1.0, 1), 1.1);
        assert_eq!(step_speed(1.1, -1), 1.0);
        assert_eq!(step_speed(0.5, -1), 0.5);
        assert_eq!(step_speed(3.0, 1), 3.0);
        assert_eq!(step_speed(0.2, 1), 0.5, "a value below the range comes back into it");
        assert_eq!(step_speed(1.2000000001, 1), 1.3);
    }

    #[test]
    fn the_progress_fill_glides_only_across_a_visible_jump() {
        // Playback creeping on by a fraction of a pixel per look: no glide,
        // or the glide never settles and the window draws every frame.
        assert_eq!(progress_glide(0.25, 0.25 + 3e-6, 770.0, 0.25), 0.0);
        assert_eq!(progress_glide(0.25, 0.2513, 770.0, 0.25), 0.0, "one pixel");
        // A seek or a new paragraph moves it visibly: glide.
        assert_eq!(progress_glide(0.25, 0.5, 770.0, 0.25), 0.25);
        assert_eq!(progress_glide(0.5, 0.25, 770.0, 0.25), 0.25, "either way");
        // With Motion Off there is nothing to glide.
        assert_eq!(progress_glide(0.25, 0.5, 770.0, 0.0), 0.0);
    }

    #[test]
    fn progress_by_paragraph_or_by_time() {
        assert_eq!(progress(&doc(4, None), Some(1), 0.0), 0.5);
        assert_eq!(progress(&doc(4, None), None, 0.0), 0.0);
        assert_eq!(progress(&doc(4, Some(40.0)), Some(1), 10.0), 0.25);
        assert_eq!(progress(&doc(4, Some(40.0)), Some(3), 400.0), 1.0);
        assert_eq!(progress(&doc(0, None), None, 0.0), 0.0);
    }

    #[test]
    fn seek_targets_stay_in_range() {
        assert_eq!(seek_target(&doc(4, None), 0.0), SeekTarget::Para(0));
        assert_eq!(seek_target(&doc(4, None), 0.5), SeekTarget::Para(2));
        assert_eq!(seek_target(&doc(4, None), 1.0), SeekTarget::Para(3));
        assert_eq!(seek_target(&doc(4, None), 7.0), SeekTarget::Para(3));
        assert_eq!(seek_target(&doc(4, Some(40.0)), 0.25), SeekTarget::Secs(10.0));
        assert_eq!(seek_target(&doc(4, Some(40.0)), -1.0), SeekTarget::Secs(0.0));
    }

    #[test]
    fn neighbours_for_shelf_items() {
        let d = doc(3, Some(30.0));
        assert_eq!(neighbour_start(&d.times, Some(1), 1), Some(20.0));
        assert_eq!(neighbour_start(&d.times, Some(1), -1), Some(0.0));
        assert_eq!(neighbour_start(&d.times, Some(0), -1), None);
        assert_eq!(neighbour_start(&d.times, Some(2), 1), None);
        assert_eq!(neighbour_start(&d.times, None, 1), None);
    }

    #[test]
    fn a_session_steps_only_to_a_paragraph_that_exists() {
        assert!(session_step(Some(1), 3, 1));
        assert!(session_step(Some(1), 3, -1));
        assert!(!session_step(Some(2), 3, 1), "the last paragraph has no next");
        assert!(!session_step(Some(0), 3, -1), "the first has no previous");
        assert!(session_step(None, 3, 1), "with no current paragraph the player decides");
    }

    #[test]
    fn play_takes_a_press_to_continue_or_to_listen_again() {
        assert!(play_enabled(Phase::Playing, false));
        assert!(play_enabled(Phase::Paused, false));
        assert!(play_enabled(Phase::Ended, false), "Listen again");
        assert!(play_enabled(Phase::Nothing, true), "continues the most recent item");
        assert!(!play_enabled(Phase::Nothing, false), "nothing to continue");
        assert!(!play_enabled(Phase::Preparing, true));
    }

    #[test]
    fn the_transport_is_live_only_while_something_is_loaded() {
        assert!(transport_live(Phase::Playing));
        assert!(transport_live(Phase::Paused));
        assert!(!transport_live(Phase::Nothing));
        assert!(!transport_live(Phase::Preparing));
        assert!(!transport_live(Phase::Ended));
    }

    fn snap_at(time_pos: f64) -> Snapshot {
        let mut s = Snapshot::player_down(Default::default());
        s.mpv_up = true;
        s.pos = 0;
        s.time_pos = time_pos;
        s
    }

    #[test]
    fn time_left_on_a_shelf_item_counts_from_inside_the_current_paragraph() {
        // three paragraphs of ten minutes each; 15 minutes in is 5 minutes into the second
        let mut d = doc(3, Some(1800.0));
        d.times = vec![(0.0, 600.0), (600.0, 1200.0), (1200.0, 1800.0)];
        d.durations = vec![Some(600.0); 3];
        assert_eq!(time_left(&d, Some(1), &snap_at(900.0)), "about 15 min left");
    }

    #[test]
    fn time_left_without_paragraph_text_comes_from_the_length() {
        let mut fast = snap_at(300.0);
        fast.speed = 2.0;
        assert_eq!(time_left(&doc(0, Some(1500.0)), None, &snap_at(300.0)), "about 20 min left");
        assert_eq!(time_left(&doc(0, Some(1500.0)), None, &fast), "about 10 min left");
        assert_eq!(time_left(&doc(0, None), None, &fast), "", "length unknown");
    }

    #[test]
    fn time_left_is_empty_with_no_current_paragraph() {
        assert_eq!(time_left(&doc(3, Some(30.0)), None, &snap_at(5.0)), "");
    }
}
