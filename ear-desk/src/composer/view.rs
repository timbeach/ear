//! The composer's views: the front door, the sheet and the New button.

use super::{details_text, detected_label, enter_does, Composer, ComposerEvent, Detected, EnterDoes, Focus, Setup};
use crate::icons;
use crate::notices::VOICES_NEEDED;
use crate::prefs::{Motion, Prefs};
use crate::theme::{Tokens, BOLD};
use eframe::egui::{
    self, text::LayoutJob, Align, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame,
    Galley, Id, Key, Layout, Margin, Order, Painter, Pos2, Rect, RichText, Role, ScrollArea, Sense,
    Stroke, StrokeKind, TextEdit, TextFormat, UiBuilder, Vec2, WidgetInfo,
};
use std::path::PathBuf;
use std::sync::Arc;

/// Widest the front door's column grows, with its side padding.
const COL_MAX: f32 = 660.0;
const COL_PAD_X: f32 = 28.0;
const DOOR_TOP: f32 = 44.0;
const DOOR_BOTTOM: f32 = 28.0;
const HEADING_PT: f32 = 27.0;
const HEADING_GAP: f32 = 18.0;

const BOX_RADIUS: u8 = 12;
const BOX_EDGE: f32 = 1.5;
/// Space between the box's outline and what it holds.
const BOX_PAD: f32 = 4.0;
const TEXT_PT: f32 = 18.0;
/// Height of the typing area, with its own padding: the front door's and the sheet's.
const DOOR_TEXT_H: f32 = 148.0;
const SHEET_TEXT_H: f32 = 120.0;
/// The row of buttons inside the box's bottom edge: space above, below and at the sides.
const FOOT_TOP: f32 = 6.0;
const FOOT_BOTTOM: f32 = 8.0;
const FOOT_X: f32 = 8.0;

const GHOST_H: f32 = 36.0;
const BTN_H: f32 = 44.0;
const ICON: f32 = 18.0;
/// Space between neighbouring buttons.
const GAP: f32 = 10.0;
const KEY_PT: f32 = 13.0;
const KEY_PAD_X: f32 = 6.0;
const KEY_PAD_Y: f32 = 1.0;
const KEY_GAP: f32 = 8.0;

const ACTIONS_TOP: f32 = 14.0;
const HINT_PT: f32 = 14.0;
const CHIP_PT: f32 = 13.0;
const CHIP_PAD_X: f32 = 12.0;
const CHIP_PAD_Y: f32 = 4.0;
const CHIP_MAX_W: f32 = 250.0;
/// Height of the hint's own line when the buttons need the whole row.
const HINT_ROW: f32 = 28.0;

const CONT_TOP: f32 = 34.0;
const CONT_PAD: f32 = 20.0;
const LABEL_PT: f32 = 13.0;
const LABEL_GAP: f32 = 10.0;
const CARD_PAD_X: f32 = 16.0;
const CARD_PAD_Y: f32 = 14.0;
const CARD_GAP: f32 = 16.0;
const CARD_RADIUS: u8 = 12;
const ROUND: f32 = 44.0;
const CARD_TITLE_PT: f32 = 17.0;
const CARD_META_PT: f32 = 14.0;
/// The voices card: its words, the gap after its icon, the gap above its
/// button, and the space between it and the heading.
const VOICES_PT: f32 = 16.0;
const VOICES_ICON_GAP: f32 = 12.0;
const VOICES_BTN_TOP: f32 = 14.0;
const VOICES_BELOW: f32 = 28.0;
/// After a failure: the line saying how to run setup by hand and the
/// details, smaller, with the gaps above them, and at most six lines of
/// details.
const VOICES_SMALL_PT: f32 = 13.0;
const VOICES_LINE_GAP: f32 = 4.0;
const VOICES_DETAIL_TOP: f32 = 12.0;
const VOICES_DETAIL_ROWS: usize = 6;

const SHEET_W: f32 = 640.0;
const SHEET_TOP: f32 = 70.0;
/// In a short window: the least space kept above and below the sheet, and
/// the least height its typing area shrinks to before the sheet scrolls.
const SHEET_EDGE: f32 = 8.0;
const SHEET_TEXT_MIN: f32 = 44.0;
/// The sheet leaves this much of the main area showing, side to side.
const SHEET_MARGIN: f32 = 32.0;
const SHEET_PAD: i8 = 18;
/// With `RING_ROOM` above it, 16 points below the buttons.
const SHEET_PAD_BOTTOM: i8 = 11;
const SHEET_RADIUS: u8 = 14;
const SHEET_TITLE_PT: f32 = 19.0;
const HEAD_H: f32 = 36.0;
const HEAD_GAP: f32 = 8.0;
/// How far the sheet rises as it fades in.
const SHEET_RISE: f32 = 10.0;

/// Space between a focused button and its focus ring.
const FOCUS_GAP: f32 = 3.0;
/// Room under the sheet's buttons for a focus ring (its gap and its line),
/// inside the scrolled body, which cuts off what is drawn past its edge.
const RING_ROOM: f32 = FOCUS_GAP + 2.0;

/// How strongly a disabled button is drawn.
const DISABLED: f32 = 0.38;

const HINT: &str = "Paste or type here. Text, a link, or a file.";
const NEEDS_SOMETHING: &str = "Paste or type something first.";
const NEEDS_VOICES: &str = "Download the voices first.";
const VOICES_RUNNING: &str = "Downloading voices. About 400 MB, so give it a few minutes.";
const VOICES_FAILED: &str = "The voices didn't install. Check your connection and try again.";
const VOICES_BY_HAND: &str = "Or run: ear-cli setup";
const VOICES_SIZE: &str = "The download is about 400 MB.";

/// The box's id, the same in the front door and the sheet.
pub fn box_id() -> Id {
    Id::unique("ear_composer_box")
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn regular(pt: f32) -> FontId {
    FontId::new(pt, FontFamily::Proportional)
}

fn bold(pt: f32) -> FontId {
    FontId::new(pt, FontFamily::Name(BOLD.into()))
}

fn galley(ui: &egui::Ui, text: &str, font: FontId, color: Color32) -> Arc<Galley> {
    ui.painter().layout_no_wrap(text.to_string(), font, color)
}

/// `text` on one line, cut short with an ellipsis to fit `width`.
fn one_line(ui: &egui::Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(text.to_string(), TextFormat::simple(font, color));
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    ui.painter().layout_job(job)
}

/// The look of a button.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    /// Inside the box: a thin outline, the quieter text colour.
    Ghost,
    /// A secondary action: outlined.
    Outline,
    /// The narrow strip's Shelf: filled with `raised`, a thin `line` border.
    Strip,
    /// The primary action: filled with the accent.
    Primary,
    /// New: an accent outline and accent words.
    New,
}

pub(crate) struct Btn<'a> {
    pub kind: Kind,
    pub label: &'a str,
    pub icon: Option<fn(&Painter, Rect, Color32)>,
    pub key: Option<&'a str>,
    pub hover: &'a str,
    pub enabled: bool,
}

impl Kind {
    fn font(self) -> FontId {
        match self {
            Kind::Ghost => regular(15.0),
            Kind::Outline | Kind::Strip => regular(16.0),
            Kind::Primary | Kind::New => bold(16.0),
        }
    }
    fn pad(self) -> f32 {
        match self {
            Kind::Ghost => 12.0,
            Kind::Outline => 18.0,
            Kind::Strip => 12.0,
            Kind::Primary => 22.0,
            Kind::New => 14.0,
        }
    }
    fn icon_gap(self) -> f32 {
        if matches!(self, Kind::Ghost | Kind::Strip) { 8.0 } else { 10.0 }
    }
    fn radius(self) -> u8 {
        match self {
            Kind::Ghost | Kind::New | Kind::Strip => 8,
            Kind::Outline | Kind::Primary => 10,
        }
    }
}

fn keycap_size(ui: &egui::Ui, key: &str) -> Vec2 {
    let g = galley(ui, key, regular(KEY_PT), Color32::PLACEHOLDER);
    Vec2::new(g.size().x + 2.0 * KEY_PAD_X, g.size().y + 2.0 * KEY_PAD_Y).ceil()
}

/// A key's name in a small outlined cap, its left edge at `left`.
fn keycap(painter: &Painter, ui: &egui::Ui, key: &str, left: f32, cy: f32, text: Color32, edge: Color32) -> Rect {
    let size = keycap_size(ui, key);
    let rect = Rect::from_min_size(Pos2::new(left, (cy - size.y / 2.0).round()), size);
    painter.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, edge), StrokeKind::Inside);
    let g = galley(ui, key, regular(KEY_PT), text);
    painter.galley(rect.center() - g.size() / 2.0, g, text);
    rect
}

pub(crate) fn btn_width(ui: &egui::Ui, b: &Btn) -> f32 {
    let k = b.kind;
    let mut w = 2.0 * k.pad() + galley(ui, b.label, k.font(), Color32::PLACEHOLDER).size().x;
    if b.icon.is_some() {
        w += ICON + k.icon_gap();
    }
    if let Some(key) = b.key {
        w += KEY_GAP + keycap_size(ui, key).x;
    }
    w.ceil()
}

/// Draws a button in `rect`. True when it was pressed.
pub(crate) fn button(ui: &mut egui::Ui, rect: Rect, id: Id, b: &Btn, t: &Tokens) -> bool {
    let sense = if b.enabled { Sense::click() } else { Sense::hover() };
    let resp = ui.interact(rect, id, sense);
    // In a sheet that scrolls, a button reached with Tab comes into view.
    if resp.gained_focus() {
        resp.scroll_to_me(None);
    }
    let mut painter = ui.painter().clone();
    if !b.enabled {
        painter.multiply_opacity(DISABLED);
    }
    let hot = b.enabled && resp.hovered();
    let k = b.kind;
    let radius = CornerRadius::same(k.radius());
    let (fill, edge, ink, key_ink, key_edge) = match k {
        // Dim words are kept to the page and the panel: on the raised fill
        // of a hovered button, key caps take the next token up.
        Kind::Ghost => (
            hot.then_some(t.raised),
            Stroke::new(1.0, t.edge),
            if hot { t.text } else { t.text2 },
            if hot { t.text2 } else { t.dim },
            t.line,
        ),
        Kind::Outline => (
            hot.then_some(t.raised),
            Stroke::new(1.5, t.edge),
            t.text,
            if hot { t.text2 } else { t.dim },
            t.line,
        ),
        // Its raised fill hardly stands off the page, so its border is
        // `edge`, and darker still when hovered.
        Kind::Strip => (Some(t.raised), Stroke::new(1.0, if hot { t.text2 } else { t.edge }), t.text, t.text2, t.line),
        Kind::Primary => (
            Some(t.accent),
            Stroke::new(1.5, t.accent),
            t.on_accent,
            t.on_accent,
            t.on_accent.gamma_multiply(0.7),
        ),
        Kind::New => (
            hot.then_some(t.accent_soft),
            Stroke::new(1.5, t.accent),
            t.accent,
            t.accent,
            t.accent.gamma_multiply(0.75),
        ),
    };
    if let Some(fill) = fill {
        painter.rect_filled(rect, radius, fill);
    }
    painter.rect_stroke(rect, radius, edge, StrokeKind::Inside);

    let cy = rect.center().y;
    let label = galley(ui, b.label, k.font(), ink);
    let key_w = b.key.map_or(0.0, |key| KEY_GAP + keycap_size(ui, key).x);
    let icon_w = if b.icon.is_some() { ICON + k.icon_gap() } else { 0.0 };
    // New spreads out: its key sits at the right edge. The others centre.
    let mut x = if k == Kind::New {
        rect.left() + k.pad()
    } else {
        (rect.center().x - (icon_w + label.size().x + key_w) / 2.0).round()
    };
    if let Some(icon) = b.icon {
        icon(&painter, Rect::from_center_size(Pos2::new(x + ICON / 2.0, cy), Vec2::splat(ICON)), ink);
        x += icon_w;
    }
    painter.galley(Pos2::new(x, (cy - label.size().y / 2.0).round()), label.clone(), ink);
    x += label.size().x;
    if let Some(key) = b.key {
        let left = if k == Kind::New {
            rect.right() - k.pad() - keycap_size(ui, key).x
        } else {
            x + KEY_GAP
        };
        keycap(&painter, ui, key, left, cy, key_ink, key_edge);
    }
    if resp.has_focus() {
        // Set apart by a gap, so the ring shows around the accent fill too.
        let ring = CornerRadius::same(k.radius() + FOCUS_GAP as u8);
        painter.rect_stroke(rect.expand(FOCUS_GAP), ring, Stroke::new(2.0, t.accent), StrokeKind::Outside);
    }
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, b.enabled, b.label));
    let resp = if b.enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
    let resp = resp.on_hover_text(b.hover);
    b.enabled && resp.clicked()
}

/// The New button, as wide as `ui`. True when pressed.
pub fn new_button(ui: &mut egui::Ui, t: &Tokens) -> bool {
    let b = Btn {
        kind: Kind::New,
        label: "New",
        icon: Some(icons::plus),
        key: Some("Ctrl N"),
        hover: "New (Ctrl N)",
        enabled: true,
    };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), BTN_H), Sense::hover());
    button(ui, rect, ui.scope_id().with("new"), &b, t)
}

/// Takes the Enter presses that send what the box holds, before the box
/// sees them; the ones that start a new line are left to it.
fn take_enter(ui: &egui::Ui, text: &str) -> Option<EnterDoes> {
    ui.input_mut(|i| {
        let mut does = None;
        i.events.retain(|e| match e {
            egui::Event::Key { key: Key::Enter, pressed: true, modifiers, .. } => {
                match enter_does(text, modifiers.command || modifiers.ctrl, modifiers.shift) {
                    EnterDoes::Newline => true,
                    d => {
                        does = does.or(Some(d));
                        false
                    }
                }
            }
            _ => true,
        });
        does
    })
}

/// The box and the row of actions under it, filling the width of `ui`.
fn body(
    ui: &mut egui::Ui,
    c: &mut Composer,
    text_h: f32,
    idle_hint: &str,
    voices_ok: bool,
    t: &Tokens,
    motion: Motion,
) -> Option<ComposerEvent> {
    let home = home();
    let mut event = None;
    let id = box_id();

    // Enter is read before the box is drawn, so the box never sees the
    // presses that send.
    let enter = if ui.memory(|m| m.has_focus(id)) { take_enter(ui, &c.text) } else { None };

    let w = ui.available_width();
    let foot_h = FOOT_TOP + GHOST_H + FOOT_BOTTOM;
    let box_h = 2.0 * BOX_PAD + text_h + foot_h;
    // Clicking anywhere in the box puts the caret in it; Tab never stops here.
    let (rect, bg) = ui.allocate_exact_size(Vec2::new(w, box_h), Sense::CLICK);
    let radius = CornerRadius::same(BOX_RADIUS);
    ui.painter().rect_filled(rect, radius, t.page);

    let text_rect = Rect::from_min_size(
        rect.min + Vec2::splat(BOX_PAD),
        Vec2::new(w - 2.0 * BOX_PAD, text_h),
    );
    let font = regular(TEXT_PT);
    // A child that takes no room in `ui`: the box's rect is already taken.
    let mut inside = ui.new_child(UiBuilder::new().max_rect(text_rect));
    let edit = ScrollArea::vertical()
        .id_salt("composer_scroll")
        .animated(motion.scrolls())
        .max_height(text_h)
        .auto_shrink([false, false])
        .show(&mut inside, |ui| {
            ui.add(
                TextEdit::multiline(&mut c.text)
                    .id(id)
                    .frame(Frame::new().inner_margin(Margin::symmetric(16, 14)))
                    .font(font.clone())
                    .text_color(t.text)
                    .hint_text(RichText::new(HINT).font(font.clone()).color(t.dim))
                    .desired_width(f32::INFINITY)
                    .min_size(Vec2::new(0.0, text_h)),
            )
        })
        .inner;
    if edit.changed() {
        c.typed();
    }
    // The first time the sheet shows, egui draws it once unseen to measure it,
    // with every control disabled. Focus given then does not last, so it waits
    // for the frame that is really drawn.
    let focus = if ui.is_sizing_pass() { None } else { c.focus_wanted.take() };
    if focus == Some(Focus::Box) {
        edit.request_focus();
        caret_to_end(ui.ctx(), id, &c.text);
    } else if bg.clicked() {
        edit.request_focus();
    }
    if !c.staged.is_empty() {
        let paths: Vec<String> = c.staged.iter().map(|p| p.display().to_string()).collect();
        edit.clone().on_hover_text(paths.join("\n"));
    }
    let focused = edit.has_focus() || ui.memory(|m| m.has_focus(id));
    let edge = if focused { t.accent } else { t.edge };
    ui.painter().rect_stroke(rect, radius, Stroke::new(BOX_EDGE, edge), StrokeKind::Inside);

    // Paste and Open a file, inside the box's bottom edge.
    let foot = Rect::from_min_max(
        Pos2::new(rect.left() + BOX_PAD + FOOT_X, text_rect.bottom() + FOOT_TOP),
        Pos2::new(rect.right() - BOX_PAD - FOOT_X, text_rect.bottom() + FOOT_TOP + GHOST_H),
    );
    let mut paste = Btn {
        kind: Kind::Ghost,
        label: "Paste",
        icon: Some(icons::clipboard),
        key: Some("Ctrl V"),
        hover: "Paste what you copied (Ctrl V)",
        enabled: true,
    };
    let mut open = Btn {
        kind: Kind::Ghost,
        label: "Open a file\u{2026}",
        icon: Some(icons::folder),
        key: Some("Ctrl O"),
        hover: "Open a file (Ctrl O)",
        enabled: true,
    };
    // In a narrow box the keys give way first; the hover text still names them.
    if btn_width(ui, &paste) + GAP + btn_width(ui, &open) > foot.width() {
        paste.key = None;
        open.key = None;
    }
    let mut x = foot.left();
    for (b, ev, salt) in [(&paste, ComposerEvent::Paste, "paste"), (&open, ComposerEvent::PickFile, "open")] {
        let bw = btn_width(ui, b).min(foot.right() - x);
        if bw <= 0.0 {
            break;
        }
        let r = Rect::from_min_size(Pos2::new(x, foot.top()), Vec2::new(bw, GHOST_H));
        if button(ui, r, id.with(salt), b, t) {
            event = Some(ev);
        }
        x = r.right() + GAP;
    }

    // What the box holds, then Save to shelf and Listen now.
    let detected = c.detected(home.as_deref());
    let nothing = matches!(detected, Detected::Empty | Detected::Unsupported { .. });
    let why_not = if !voices_ok {
        Some(NEEDS_VOICES)
    } else if nothing {
        Some(NEEDS_SOMETHING)
    } else {
        None
    };
    let mut listen = Btn {
        kind: Kind::Primary,
        label: "Listen now",
        icon: Some(icons::play),
        key: Some("Enter"),
        hover: why_not.unwrap_or("Listen now (Enter)"),
        enabled: why_not.is_none(),
    };
    let save = Btn {
        kind: Kind::Outline,
        label: "Save to shelf",
        icon: None,
        key: None,
        hover: why_not.unwrap_or("Save to listen later (Ctrl Shift Enter)"),
        enabled: why_not.is_none(),
    };
    ui.add_space(ACTIONS_TOP);
    let w = ui.available_width();
    if btn_width(ui, &save) + GAP + btn_width(ui, &listen) > w {
        listen.key = None;
    }
    let buttons_w = btn_width(ui, &save) + GAP + btn_width(ui, &listen);
    let label = detected_label(&detected);
    let left_w = if label.is_empty() {
        galley(ui, idle_hint, regular(HINT_PT), t.dim).size().x
    } else {
        let g = galley(ui, &label, regular(CHIP_PT), t.text2);
        (g.size().x + 2.0 * CHIP_PAD_X).min(CHIP_MAX_W)
    };
    // The words go on their own line when the buttons need the whole row.
    let stacked = left_w + GAP + buttons_w > w;
    let row_h = if stacked { HINT_ROW + 8.0 + BTN_H } else { BTN_H };
    let (row, _) = ui.allocate_exact_size(Vec2::new(w, row_h), Sense::hover());
    let words_rect = if stacked {
        Rect::from_min_size(row.min, Vec2::new(w, HINT_ROW))
    } else {
        Rect::from_min_size(row.min, Vec2::new(w - buttons_w - GAP, BTN_H))
    };
    if label.is_empty() {
        let g = one_line(ui, idle_hint, regular(HINT_PT), t.dim, words_rect.width());
        let pos = Pos2::new(words_rect.left(), (words_rect.center().y - g.size().y / 2.0).round());
        ui.painter().galley(pos, g, t.dim);
    } else {
        chip(ui, words_rect, &label, c, t);
    }
    let btn_top = row.bottom() - BTN_H;
    let listen_r = Rect::from_min_size(
        Pos2::new(row.right() - btn_width(ui, &listen), btn_top),
        Vec2::new(btn_width(ui, &listen), BTN_H),
    );
    let save_r = Rect::from_min_size(
        Pos2::new(listen_r.left() - GAP - btn_width(ui, &save), btn_top),
        Vec2::new(btn_width(ui, &save), BTN_H),
    );
    // After a file is chosen or dropped, Listen now takes the focus so one
    // Enter starts it; while it is disabled the box takes it instead.
    if focus == Some(Focus::Listen) {
        if listen.enabled {
            ui.memory_mut(|m| m.request_focus(id.with("listen")));
        } else {
            edit.request_focus();
            caret_to_end(ui.ctx(), id, &c.text);
        }
    }
    let mut send = None;
    if button(ui, save_r, id.with("save"), &save, t) {
        send = Some(EnterDoes::Shelf);
    }
    if button(ui, listen_r, id.with("listen"), &listen, t) {
        send = Some(EnterDoes::Listen);
    }
    if why_not.is_none() {
        // The file system is asked once more, only now that it matters.
        let payload = send.or(enter).and_then(|_| c.payload(home.as_deref()));
        match (send.or(enter), payload) {
            (Some(EnterDoes::Listen), Some(p)) => event = Some(ComposerEvent::Listen(p)),
            (Some(EnterDoes::Shelf), Some(p)) => event = Some(ComposerEvent::Shelf(p)),
            _ => {}
        }
    }
    event
}

/// Puts the box's caret after the last character, so what is typed next
/// follows what the box already holds.
fn caret_to_end(ctx: &egui::Context, id: Id, text: &str) {
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    let end = egui::text::CCursor::new(text.chars().count());
    state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
    state.store(ctx, id);
}

/// What the box holds, in a pill at the left of `rect`.
fn chip(ui: &mut egui::Ui, rect: Rect, label: &str, c: &Composer, t: &Tokens) {
    let max_text = (rect.width().min(CHIP_MAX_W) - 2.0 * CHIP_PAD_X).max(0.0);
    let g = one_line(ui, label, regular(CHIP_PT), t.text2, max_text);
    let size = Vec2::new(g.size().x + 2.0 * CHIP_PAD_X, g.size().y + 2.0 * CHIP_PAD_Y).ceil();
    let pill = Rect::from_min_size(Pos2::new(rect.left(), (rect.center().y - size.y / 2.0).round()), size);
    let painter = ui.painter();
    let round = CornerRadius::same((size.y / 2.0).ceil() as u8);
    painter.rect_filled(pill, round, t.raised);
    painter.rect_stroke(pill, round, Stroke::new(1.0, t.line), StrokeKind::Inside);
    let elided = g.elided;
    painter.galley(pill.center() - g.size() / 2.0, g, t.text2);
    let full = match c.staged.as_slice() {
        [] => elided.then(|| label.to_string()),
        paths => Some(paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")),
    };
    if let Some(full) = full {
        ui.interact(pill, ui.scope_id().with("chip"), Sense::hover()).on_hover_text(full);
    }
}

/// The front door: the voices card while voices are missing, the heading,
/// the box, the actions and, when there is one, the most recent item to
/// pick up again. `last` is its title and the line saying where it stopped.
pub fn show_front_door(
    ui: &mut egui::Ui,
    c: &mut Composer,
    last: Option<(&str, &str)>,
    voices_ok: bool,
    setup: &Setup,
    t: &Tokens,
    prefs: &Prefs,
) -> Option<ComposerEvent> {
    ScrollArea::vertical()
        .id_salt("front_door")
        .animated(prefs.motion.scrolls())
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let avail = ui.available_width();
            let w = (avail - 2.0 * COL_PAD_X).min(COL_MAX - 2.0 * COL_PAD_X).max(0.0).floor();
            let left = ui.max_rect().left() + ((avail - w) / 2.0).round();
            let col = Rect::from_min_size(Pos2::new(left, ui.cursor().top()), Vec2::new(w, f32::INFINITY));
            ui.scope_builder(UiBuilder::new().max_rect(col).layout(Layout::top_down(Align::Min)), |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                ui.add_space(DOOR_TOP);
                let download = !voices_ok && voices_card(ui, setup, t, prefs);
                if !voices_ok {
                    ui.add_space(VOICES_BELOW);
                }
                ui.add(
                    egui::Label::new(
                        RichText::new("What would you like to hear?").font(bold(HEADING_PT)).color(t.text),
                    )
                    .wrap(),
                );
                ui.add_space(HEADING_GAP);
                let mut event = body(ui, c, DOOR_TEXT_H, "Or drop a file here.", voices_ok, t, prefs.motion);
                if let Some((title, meta)) = last {
                    ui.add_space(CONT_TOP);
                    let (line, _) = ui.allocate_exact_size(Vec2::new(w, 1.0), Sense::hover());
                    ui.painter().rect_filled(line, 0.0, t.line);
                    ui.add_space(CONT_PAD);
                    ui.label(RichText::new("Pick up where you left off").font(bold(LABEL_PT)).color(t.dim));
                    ui.add_space(LABEL_GAP);
                    if continue_card(ui, title, meta, t) {
                        event = Some(ComposerEvent::ContinueLast);
                    }
                }
                ui.add_space(DOOR_BOTTOM);
                if download {
                    event = Some(ComposerEvent::DownloadVoices);
                }
                event
            })
            .inner
        })
        .inner
}

/// The card saying the voices are missing, with the button that downloads
/// them, as wide as `ui`. True when its button was pressed. After a failure
/// it says how to run setup by hand, and a Details button shows what went
/// wrong beneath, for keyboard and screen reader users too.
pub fn voices_card(ui: &mut egui::Ui, s: &Setup, t: &Tokens, prefs: &Prefs) -> bool {
    let (mut say, ink) = match s {
        Setup::Needed => (VOICES_NEEDED.to_string(), t.text),
        Setup::Running => (VOICES_RUNNING.to_string(), t.text),
        Setup::Failed(_) => (VOICES_FAILED.to_string(), t.danger),
        Setup::Ready => return false,
    };
    // The words keep their place whether or not an icon sits beside them.
    let w = ui.available_width();
    let text_left = CARD_PAD_X + ICON + VOICES_ICON_GAP;
    let text_w = (w - text_left - CARD_PAD_X).max(0.0);
    let mut btn = match s {
        Setup::Needed => Some(Btn {
            kind: Kind::Primary,
            label: "Download voices (about 400 MB)",
            icon: None,
            key: None,
            hover: "Downloads the voices ear speaks with.",
            enabled: true,
        }),
        Setup::Failed(_) => Some(Btn {
            kind: Kind::Primary,
            label: "Try again",
            icon: None,
            key: None,
            hover: "Download the voices again, about 400 MB.",
            enabled: true,
        }),
        _ => None,
    };
    // In a narrow window the size moves from the button to the words, so
    // the button is not cut off.
    if let Some(b) = btn.as_mut().filter(|b| *s == Setup::Needed && btn_width(ui, b) > text_w) {
        b.label = "Download voices";
        say = format!("{say} {VOICES_SIZE}");
    }
    let say = say.as_str();
    let failed = match s {
        Setup::Failed(d) => Some(d.as_str()),
        _ => None,
    };
    let open_id = ui.scope_id().with("voices_details_open");
    let open = failed.is_some() && ui.data(|d| d.get_temp::<bool>(open_id).unwrap_or(false));

    // Everything is laid out first, so the card's height is known.
    let words = ui.painter().layout(say.to_string(), regular(VOICES_PT), ink, text_w);
    let first_row = words.rows.first().map_or(ICON, |r| r.rect().height());
    let by_hand = failed.map(|_| ui.painter().layout(VOICES_BY_HAND.to_string(), regular(VOICES_SMALL_PT), t.text2, text_w));
    let detail = failed.filter(|_| open).map(|d| {
        let mut job = LayoutJob::single_section(details_text(d), TextFormat::simple(regular(VOICES_SMALL_PT), t.text2));
        job.wrap = egui::text::TextWrapping {
            max_width: text_w,
            max_rows: VOICES_DETAIL_ROWS,
            break_anywhere: true,
            overflow_character: Some('\u{2026}'),
        };
        ui.painter().layout_job(job)
    });
    let mut h = 2.0 * CARD_PAD_Y + words.size().y.max(ICON);
    if let Some(g) = &by_hand {
        h += VOICES_LINE_GAP + g.size().y;
    }
    if btn.is_some() {
        h += VOICES_BTN_TOP + BTN_H;
    }
    if let Some(g) = &detail {
        h += VOICES_DETAIL_TOP + g.size().y;
    }

    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h.ceil()), Sense::hover());
    let spoken = if failed.is_some() { format!("{say} {VOICES_BY_HAND}") } else { say.to_string() };
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, &spoken));
    let radius = CornerRadius::same(CARD_RADIUS);
    let painter = ui.painter();
    painter.rect_filled(rect, radius, t.raised);
    painter.rect_stroke(rect, radius, Stroke::new(1.0, t.edge), StrokeKind::Inside);

    let left = rect.left() + text_left;
    let mut y = rect.top() + CARD_PAD_Y;
    let mark = Rect::from_center_size(
        Pos2::new(rect.left() + CARD_PAD_X + ICON / 2.0, (y + first_row / 2.0).round()),
        Vec2::splat(ICON),
    );
    match s {
        Setup::Needed => icons::warning(painter, mark, t.text2),
        Setup::Failed(_) => icons::warning(painter, mark, t.danger),
        // With Motion Off the words say it on their own.
        Setup::Running if prefs.motion != Motion::Off => crate::reader::spinner(ui, mark, t, prefs.motion),
        _ => {}
    }
    let words_rect = Rect::from_min_size(Pos2::new(left, y), words.size());
    ui.painter().galley(words_rect.min, words.clone(), ink);
    y += words.size().y.max(ICON);
    if let Some(g) = by_hand {
        y += VOICES_LINE_GAP;
        ui.painter().galley(Pos2::new(left, y), g.clone(), t.text2);
        y += g.size().y;
    }
    let mut pressed = false;
    if let Some(b) = btn {
        y += VOICES_BTN_TOP;
        let bw = btn_width(ui, &b).min(text_w);
        let r = Rect::from_min_size(Pos2::new(left, y), Vec2::new(bw, BTN_H));
        pressed = button(ui, r, ui.scope_id().with("voices_button"), &b, t);
        if failed.is_some() {
            let d = Btn {
                kind: Kind::Ghost,
                label: "Details",
                icon: Some(if open { icons::arrow_up } else { icons::arrow_down }),
                key: None,
                hover: if open { "Hide what went wrong." } else { "Show what went wrong." },
                enabled: true,
            };
            let dw = btn_width(ui, &d);
            let dr = Rect::from_min_size(
                Pos2::new(r.right() + GAP, r.center().y - GHOST_H / 2.0),
                Vec2::new(dw, GHOST_H),
            );
            if button(ui, dr, ui.scope_id().with("voices_details"), &d, t) {
                ui.data_mut(|m| m.insert_temp(open_id, !open));
            }
        }
        y += BTN_H;
    }
    if let Some(g) = detail {
        y += VOICES_DETAIL_TOP;
        ui.painter().galley(Pos2::new(left, y), g, t.text2);
    }
    pressed
}

/// The card for the most recent Continue item. True when pressed.
fn continue_card(ui: &mut egui::Ui, title: &str, meta: &str, t: &Tokens) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, ROUND + 2.0 * CARD_PAD_Y), Sense::click());
    let hot = resp.hovered();
    let radius = CornerRadius::same(CARD_RADIUS);
    let painter = ui.painter();
    painter.rect_filled(rect, radius, if hot { t.raised } else { t.panel });
    painter.rect_stroke(rect, radius, Stroke::new(1.0, t.edge), StrokeKind::Inside);
    let c = Pos2::new(rect.left() + CARD_PAD_X + ROUND / 2.0, rect.center().y);
    let scale = if resp.is_pointer_button_down_on() { 0.94 } else { 1.0 };
    painter.circle_filled(c, ROUND / 2.0 * scale, t.accent);
    icons::play(painter, Rect::from_center_size(c, Vec2::splat(ICON * scale)), t.on_accent);
    let text_left = rect.left() + CARD_PAD_X + ROUND + CARD_GAP;
    let text_w = rect.right() - CARD_PAD_X - text_left;
    let title_g = one_line(ui, title, regular(CARD_TITLE_PT), t.text, text_w);
    // Dim is kept to the page and the panel: hovered, the card is raised.
    let meta_ink = if hot { t.text2 } else { t.dim };
    let meta_g = one_line(ui, meta, regular(CARD_META_PT), meta_ink, text_w);
    let gap = 2.0;
    let top = (rect.center().y - (title_g.size().y + gap + meta_g.size().y) / 2.0).round();
    let painter = ui.painter();
    painter.galley(Pos2::new(text_left, top), title_g.clone(), t.text);
    painter.galley(Pos2::new(text_left, top + title_g.size().y + gap), meta_g, meta_ink);
    if resp.has_focus() {
        painter.rect_stroke(rect, radius, Stroke::new(2.0, t.accent), StrokeKind::Outside);
    }
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Continue {title}")));
    let hover = if title_g.elided { format!("Continue {title}") } else { "Continue".to_string() };
    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(hover).clicked()
}

/// The composer as a sheet over `area`, the main area, while something is
/// loaded. Call every frame: it fades out by itself once closed.
pub fn show_sheet(
    ctx: &egui::Context,
    area: Rect,
    c: &mut Composer,
    voices_ok: bool,
    t: &Tokens,
    prefs: &Prefs,
) -> Option<ComposerEvent> {
    let id = Id::unique("ear_composer_sheet");
    let open = c.sheet_open;
    let alpha = ctx.animate_bool_with_time(id.with("fade"), open, prefs.motion.dur(0.18));
    if alpha <= 0.0 {
        return None;
    }
    // Over the main area; over the whole window when the main area is too
    // short for even the smallest sheet.
    let area = if area.height() >= sheet_least_h() { area } else { ctx.content_rect() };
    let fit = sheet_fit(area.height());
    let w = SHEET_W.min(area.width() - SHEET_MARGIN).max(0.0).floor();
    let card_left = (area.center().x - w / 2.0).round();
    let card_top = (area.top() + fit.top + (1.0 - alpha) * SHEET_RISE).round();
    // What is left for the body below the heading; past that it scrolls, so
    // Listen now and Save to shelf can always be reached.
    let body_max = (area.bottom() - SHEET_EDGE - card_top - sheet_chrome_h()).max(0.0);

    egui::Area::new(id)
        .order(Order::Middle)
        .fixed_pos(area.min)
        .constrain(false)
        .fade_in(false)
        .interactable(open)
        .show(ctx, |ui| {
            ui.multiply_opacity(alpha);
            // A click target only: Tab never stops on the backdrop.
            let (_, scrim) = ui.allocate_exact_size(area.size(), Sense::CLICK);
            ui.painter().rect_filled(area, 0.0, t.scrim);

            let card_area = Rect::from_min_size(
                Pos2::new(card_left, card_top),
                Vec2::new(w, (area.bottom() - card_top).max(0.0)),
            );
            let card = ui
                .scope_builder(UiBuilder::new().max_rect(card_area).layout(Layout::top_down(Align::Min)), |ui| {
                    Frame::new()
                        .fill(t.panel)
                        .stroke(Stroke::new(1.0, t.edge))
                        .corner_radius(CornerRadius::same(SHEET_RADIUS))
                        .inner_margin(Margin {
                            left: SHEET_PAD,
                            right: SHEET_PAD,
                            top: SHEET_PAD,
                            bottom: SHEET_PAD_BOTTOM,
                        })
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            ui.set_width(w - 2.0 * SHEET_PAD as f32);
                            let mut event = sheet_head(ui, t);
                            ui.add_space(HEAD_GAP);
                            let inner_w = ui.available_width();
                            let body_ev = ScrollArea::vertical()
                                .id_salt("composer_sheet_scroll")
                                .animated(prefs.motion.scrolls())
                                .max_height(body_max)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                                    ui.set_width(inner_w);
                                    let ev = body(ui, c, fit.text_h, "Audio keeps playing.", voices_ok, t, prefs.motion);
                                    ui.add_space(RING_ROOM);
                                    ev
                                })
                                .inner;
                            if let Some(e) = body_ev {
                                event = Some(e);
                            }
                            event
                        })
                })
                .inner;
            let pointer = ui.input(|i| i.pointer.interact_pos());
            let outside = pointer.is_some_and(|p| !card.response.rect.contains(p));
            if open && scrim.clicked() && outside {
                return Some(ComposerEvent::Close);
            }
            if open { card.inner } else { None }
        })
        .inner
}

/// Where the sheet sits in a main area `h` points tall, and how tall its
/// typing area is.
#[derive(Clone, Copy, PartialEq, Debug)]
struct SheetFit {
    top: f32,
    text_h: f32,
}

/// The sheet's height apart from its typing area, with the words on their
/// own line above the buttons (the taller case).
fn sheet_fixed_h() -> f32 {
    let box_chrome = 2.0 * BOX_PAD + FOOT_TOP + GHOST_H + FOOT_BOTTOM;
    let actions = ACTIONS_TOP + HINT_ROW + 8.0 + BTN_H;
    sheet_chrome_h() + box_chrome + actions + RING_ROOM
}

/// The sheet's padding and heading: what does not scroll.
fn sheet_chrome_h() -> f32 {
    SHEET_PAD as f32 + HEAD_H + HEAD_GAP + SHEET_PAD_BOTTOM as f32
}

/// The least main area the sheet fits in with its smallest typing area.
fn sheet_least_h() -> f32 {
    sheet_fixed_h() + SHEET_TEXT_MIN + 2.0 * SHEET_EDGE
}

/// In a short main area the sheet first comes up closer to the top, then
/// its typing area shrinks; below that its body scrolls.
fn sheet_fit(h: f32) -> SheetFit {
    let full = sheet_fixed_h() + SHEET_TEXT_H;
    let top = SHEET_TOP.min(((h - full) / 2.0).max(SHEET_EDGE)).round();
    let text_h = (h - top - SHEET_EDGE - sheet_fixed_h()).clamp(SHEET_TEXT_MIN, SHEET_TEXT_H).floor();
    SheetFit { top, text_h }
}

/// "New" and the Esc key that closes the sheet.
fn sheet_head(ui: &mut egui::Ui, t: &Tokens) -> Option<ComposerEvent> {
    let w = ui.available_width();
    let (row, _) = ui.allocate_exact_size(Vec2::new(w, HEAD_H), Sense::hover());
    let title = galley(ui, "New", bold(SHEET_TITLE_PT), t.text);
    let painter = ui.painter();
    painter.galley(Pos2::new(row.left(), (row.center().y - title.size().y / 2.0).round()), title, t.text);
    // The key is small; its target is a full 36 point square or wider.
    let cap = keycap_size(ui, "Esc");
    let hit_w = (cap.x + 16.0).max(HEAD_H);
    let hit = Rect::from_min_max(Pos2::new(row.right() - hit_w, row.top()), row.max);
    let resp = ui.interact(hit, ui.scope_id().with("esc"), Sense::click());
    let radius = CornerRadius::same(8);
    if resp.hovered() {
        ui.painter().rect_filled(hit, radius, t.raised);
    }
    let ink = if resp.hovered() { t.text } else { t.text2 };
    keycap(ui.painter(), ui, "Esc", (hit.center().x - cap.x / 2.0).round(), hit.center().y, ink, t.edge);
    if resp.has_focus() {
        ui.painter().rect_stroke(hit, radius, Stroke::new(2.0, t.accent), StrokeKind::Outside);
    }
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Close"));
    resp.on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text("Close (Esc)")
        .clicked()
        .then_some(ComposerEvent::Close)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_file_puts_the_keyboard_on_listen_now_the_first_time_the_sheet_shows() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let t = Tokens::of(crate::theme::Look::Night);
        let prefs = Prefs::default();
        let mut c = Composer::default();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.md");
        std::fs::write(&file, "A quiet fox walked home.").unwrap();
        c.stage(vec![file]);
        c.open_sheet();
        c.focus_listen();
        for n in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 700.0))),
                time: Some(n as f64),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                let area = ui.max_rect();
                show_sheet(ui.ctx(), area, &mut c, true, &t, &prefs);
            })
            .textures_delta
            .clear();
        }
        assert_eq!(ctx.memory(|m| m.focused()), Some(box_id().with("listen")));
    }

    #[test]
    fn the_sheet_glides_to_a_button_only_in_full_motion() {
        let t = Tokens::of(crate::theme::Look::Night);
        let listen = box_id().with("listen");
        for motion in [Motion::Full, Motion::Reduced, Motion::Off] {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            let prefs = Prefs { motion, ..Prefs::default() };
            let mut c = Composer::default();
            c.text = "A quiet fox walked home.".into();
            c.open_sheet();
            // Where Listen now is drawn in each frame, in a window too short
            // for the sheet. The keyboard reaches it in frame 60, long after
            // the sheet has faded in.
            let tops: Vec<f32> = (0..120)
                .map(|n| {
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 200.0))),
                        time: Some(n as f64 / 60.0),
                        ..Default::default()
                    };
                    ctx.run_ui(input, |ui| {
                        if n == 60 {
                            ui.memory_mut(|m| m.request_focus(listen));
                        }
                        let area = ui.max_rect();
                        show_sheet(ui.ctx(), area, &mut c, true, &t, &prefs);
                    })
                    .textures_delta
                    .clear();
                    ctx.read_response(listen).map_or(f32::INFINITY, |r| r.rect.top())
                })
                .collect();
            assert!(tops[119] < tops[60], "{motion:?}: the button came into view: {tops:?}");
            let between = tops[60..].iter().any(|y| *y != tops[60] && *y != tops[119]);
            assert_eq!(between, motion.scrolls(), "{motion:?}: {tops:?}");
        }
    }

    #[test]
    fn the_sheet_fits_a_short_window() {
        // Tall enough: as designed.
        assert_eq!(sheet_fit(700.0), SheetFit { top: SHEET_TOP, text_h: SHEET_TEXT_H });
        // A 525 point window in the narrow layout leaves 377 for the main
        // area: the sheet comes up higher and keeps its whole typing area.
        let f = sheet_fit(377.0);
        assert!(f.top < SHEET_TOP && f.top >= SHEET_EDGE);
        assert!(f.top + sheet_fixed_h() + f.text_h + SHEET_EDGE <= 377.0, "{f:?}");
        // Shorter: the typing area gives way before anything else.
        let f = sheet_fit(320.0);
        assert_eq!(f.top, SHEET_EDGE);
        assert!(f.text_h < SHEET_TEXT_H && f.text_h >= SHEET_TEXT_MIN);
        assert!(f.top + sheet_fixed_h() + f.text_h + SHEET_EDGE <= 320.0, "{f:?}");
        // Shorter still it stops shrinking; the body scrolls instead.
        assert_eq!(sheet_fit(200.0).text_h, SHEET_TEXT_MIN);
        assert_eq!(sheet_least_h(), sheet_fixed_h() + SHEET_TEXT_MIN + 2.0 * SHEET_EDGE);
    }
}
