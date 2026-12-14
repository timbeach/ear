//! The composer: one box for text, a link or a file, shown as the front door
//! when nothing is loaded and as a sheet over the reader while something is.

use crate::icons;
use crate::prefs::Prefs;
use crate::theme::{Tokens, BOLD};
use eframe::egui::{
    self, text::LayoutJob, Align, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame,
    Galley, Id, Key, Layout, Margin, Order, Painter, Pos2, Rect, RichText, Role, ScrollArea, Sense,
    Stroke, StrokeKind, TextEdit, TextFormat, UiBuilder, Vec2, WidgetInfo,
};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Words a minute a typical voice reads at.
const WORDS_PER_MIN: f64 = 165.0;
/// How much of a file is read to tell whether it is text.
const SNIFF_BYTES: u64 = 8192;

/// What the box holds, as the composer tells the user before anything is sent.
#[derive(Clone, PartialEq, Debug)]
pub enum Detected {
    Empty,
    Text { minutes: u32 },
    Link,
    File { name: String },
    Files { count: usize },
    Unsupported { name: String },
}

/// True when ear can read the file at `path`: a PDF, or a file whose start
/// is text (no NUL byte, valid UTF-8 apart from a character cut off at the
/// end of what was read). False for a folder or a file that cannot be read.
pub fn can_read(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
        return true;
    }
    let Ok(f) = std::fs::File::open(path) else { return false };
    let mut head = Vec::new();
    if f.take(SNIFF_BYTES).read_to_end(&mut head).is_err() {
        return false;
    }
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(&head) {
        Ok(_) => true,
        // `None` means the bytes ran out mid-character, which the sniff cut.
        Err(e) => e.error_len().is_none(),
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// `text` as a path, with a leading `~/` replaced by `home`.
fn expand(text: &str, home: Option<&Path>) -> PathBuf {
    match (text.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(text),
    }
}

fn is_link(t: &str) -> bool {
    (t.starts_with("http://") || t.starts_with("https://")) && !t.chars().any(char::is_whitespace)
}

/// Decides what the box holds: staged files first, then a link, then a
/// path naming a file, else text with its length in minutes.
pub fn detect(
    text: &str,
    staged: &[PathBuf],
    is_file: &dyn Fn(&Path) -> bool,
    readable: &dyn Fn(&Path) -> bool,
    home: Option<&Path>,
) -> Detected {
    let one = |p: &Path| {
        let name = file_name(p);
        if readable(p) {
            Detected::File { name }
        } else {
            Detected::Unsupported { name }
        }
    };
    match staged {
        [] => {}
        [p] => return one(p),
        many => {
            return match many.iter().find(|p| !readable(p)) {
                Some(p) => Detected::Unsupported { name: file_name(p) },
                None => Detected::Files { count: many.len() },
            }
        }
    }
    let t = text.trim();
    if t.is_empty() {
        return Detected::Empty;
    }
    let single = !t.contains(['\n', '\r']);
    if single && is_link(t) {
        return Detected::Link;
    }
    if single {
        let p = expand(t, home);
        if is_file(&p) {
            return one(&p);
        }
    }
    let words = t.split_whitespace().count() as f64;
    Detected::Text { minutes: (words / WORDS_PER_MIN).round() as u32 }
}

/// The words in the pill under the box.
pub fn detected_label(d: &Detected) -> String {
    match d {
        Detected::Empty => String::new(),
        Detected::Text { minutes: 0 } => "Text, under a minute".into(),
        Detected::Text { minutes } => format!("Text, about {minutes} min"),
        Detected::Link => "Link".into(),
        Detected::File { name } => format!("File: {name}"),
        Detected::Files { count } => format!("{count} files"),
        Detected::Unsupported { .. } => "ear can't read that kind of file yet.".into(),
    }
}

/// What Enter does in the box.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum EnterDoes {
    Listen,
    Shelf,
    Newline,
}

/// Ctrl and Shift together save to the shelf, Ctrl alone listens, Shift
/// alone starts a new line. A bare Enter listens while the box holds one
/// line, and starts a new line once it holds more.
pub fn enter_does(text: &str, ctrl: bool, shift: bool) -> EnterDoes {
    match (ctrl, shift) {
        (true, true) => EnterDoes::Shelf,
        (true, false) => EnterDoes::Listen,
        (false, true) => EnterDoes::Newline,
        (false, false) if text.trim().contains('\n') => EnterDoes::Newline,
        (false, false) => EnterDoes::Listen,
    }
}

/// What a submission hands to the engine.
#[derive(Clone, PartialEq, Debug)]
pub enum Payload {
    Text(String),
    /// Paths or a link, in order, as the engine's inputs.
    Inputs(Vec<String>),
}

/// What the person asked the composer for.
#[derive(Clone, PartialEq, Debug)]
pub enum ComposerEvent {
    Listen(Payload),
    Shelf(Payload),
    Paste,
    PickFile,
    Close,
    ContinueLast,
}

/// The box's contents and whether it is open as a sheet.
#[derive(Default)]
pub struct Composer {
    pub text: String,
    /// Files chosen or dropped; the box then shows their name, not the path.
    pub staged: Vec<PathBuf>,
        pub sheet_open: bool,
    /// Give the box keyboard focus the next time it is drawn.
        focus_wanted: bool,
    /// The last detection and what it was made from, so the file system is
    /// asked again only when the box changes.
        seen: Option<(String, Vec<PathBuf>, Detected)>,
}

impl Composer {
    /// Puts chosen or dropped files in the box, in place of what it held.
    pub fn stage(&mut self, paths: Vec<PathBuf>) {
        self.text = match paths.as_slice() {
            [one] => file_name(one),
            _ => String::new(),
        };
        self.staged = paths;
    }

    /// The user edited the box: what they typed replaces any chosen file.
    pub fn typed(&mut self) {
        self.staged.clear();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.staged.clear();
    }

    /// Opens the sheet with the caret in the box.
        pub fn open_sheet(&mut self) {
        self.sheet_open = true;
        self.focus_box();
    }

    /// Puts the caret in the box the next time it is drawn.
        pub fn focus_box(&mut self) {
        self.focus_wanted = true;
    }

    /// What the box holds, asking the file system only when it changed.
        fn detected(&mut self, home: Option<&Path>) -> Detected {
        if let Some((text, staged, d)) = &self.seen {
            if *text == self.text && *staged == self.staged {
                return d.clone();
            }
        }
        let d = detect(&self.text, &self.staged, &|p| p.is_file(), &can_read, home);
        self.seen = Some((self.text.clone(), self.staged.clone(), d.clone()));
        d
    }

    /// What to send, or `None` while there is nothing ear can read.
        pub fn payload(&self, home: Option<&Path>) -> Option<Payload> {
        let d = detect(&self.text, &self.staged, &|p| p.is_file(), &can_read, home);
        self.payload_for(&d, home)
    }

        fn payload_for(&self, d: &Detected, home: Option<&Path>) -> Option<Payload> {
        let paths = || self.staged.iter().map(|p| p.display().to_string()).collect();
        match &d {
            Detected::Empty | Detected::Unsupported { .. } => None,
            Detected::Files { .. } => Some(Payload::Inputs(paths())),
            Detected::File { .. } if !self.staged.is_empty() => Some(Payload::Inputs(paths())),
            Detected::File { .. } => {
                let p = expand(self.text.trim(), home);
                Some(Payload::Inputs(vec![p.display().to_string()]))
            }
            Detected::Link => Some(Payload::Inputs(vec![self.text.trim().to_string()])),
            Detected::Text { .. } => Some(Payload::Text(self.text.clone())),
        }
    }
}

// ---------------------------------------------------------------- the views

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

const SHEET_W: f32 = 640.0;
const SHEET_TOP: f32 = 70.0;
/// The sheet leaves this much of the main area showing, side to side.
const SHEET_MARGIN: f32 = 32.0;
const SHEET_PAD: i8 = 18;
const SHEET_PAD_BOTTOM: i8 = 16;
const SHEET_RADIUS: u8 = 14;
const SHEET_TITLE_PT: f32 = 19.0;
const HEAD_H: f32 = 36.0;
const HEAD_GAP: f32 = 8.0;
/// How far the sheet rises as it fades in.
const SHEET_RISE: f32 = 10.0;

/// How strongly a disabled button is drawn.
const DISABLED: f32 = 0.38;

const HINT: &str = "Paste or type here. Text, a link, or a file.";
const NEEDS_SOMETHING: &str = "Paste or type something first.";
const NEEDS_VOICES: &str = "Download the voices first.";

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
enum Kind {
    /// Inside the box: a thin outline, the quieter text colour.
    Ghost,
    /// A secondary action: outlined.
    Outline,
    /// The primary action: filled with the accent.
    Primary,
    /// New: an accent outline and accent words.
    New,
}

struct Btn<'a> {
    kind: Kind,
    label: &'a str,
    icon: Option<fn(&Painter, Rect, Color32)>,
    key: Option<&'a str>,
    hover: &'a str,
    enabled: bool,
}

impl Kind {
    fn font(self) -> FontId {
        match self {
            Kind::Ghost => regular(15.0),
            Kind::Outline => regular(16.0),
            Kind::Primary | Kind::New => bold(16.0),
        }
    }
    fn pad(self) -> f32 {
        match self {
            Kind::Ghost => 12.0,
            Kind::Outline => 18.0,
            Kind::Primary => 22.0,
            Kind::New => 14.0,
        }
    }
    fn icon_gap(self) -> f32 {
        if self == Kind::Ghost { 8.0 } else { 10.0 }
    }
    fn radius(self) -> u8 {
        match self {
            Kind::Ghost | Kind::New => 8,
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

fn btn_width(ui: &egui::Ui, b: &Btn) -> f32 {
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
fn button(ui: &mut egui::Ui, rect: Rect, id: Id, b: &Btn, t: &Tokens) -> bool {
    let sense = if b.enabled { Sense::click() } else { Sense::hover() };
    let resp = ui.interact(rect, id, sense);
    let mut painter = ui.painter().clone();
    if !b.enabled {
        painter.multiply_opacity(DISABLED);
    }
    let hot = b.enabled && resp.hovered();
    let k = b.kind;
    let radius = CornerRadius::same(k.radius());
    let (fill, edge, ink, key_ink, key_edge) = match k {
        Kind::Ghost => (
            hot.then_some(t.raised),
            Stroke::new(1.0, t.edge),
            if hot { t.text } else { t.text2 },
            t.dim,
            t.line,
        ),
        Kind::Outline => (hot.then_some(t.raised), Stroke::new(1.5, t.edge), t.text, t.dim, t.line),
        Kind::Primary => (
            Some(t.accent),
            Stroke::new(1.5, t.accent),
            t.on_accent,
            t.on_accent,
            t.on_accent.gamma_multiply(0.7),
        ),
        Kind::New => (
            hot.then_some(t.lit_fill),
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
        painter.rect_stroke(rect, radius, Stroke::new(2.0, t.accent), StrokeKind::Outside);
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
    let (rect, bg) = ui.allocate_exact_size(Vec2::new(w, box_h), Sense::click());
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
    if std::mem::take(&mut c.focus_wanted) {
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

/// The front door: the heading, the box, the actions and, when there is
/// one, the most recent item to pick up again. `last` is its title and the
/// line saying where it stopped.
pub fn show_front_door(
    ui: &mut egui::Ui,
    c: &mut Composer,
    last: Option<(&str, &str)>,
    voices_ok: bool,
    t: &Tokens,
    _prefs: &Prefs,
) -> Option<ComposerEvent> {
    ScrollArea::vertical()
        .id_salt("front_door")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let avail = ui.available_width();
            let w = (avail - 2.0 * COL_PAD_X).min(COL_MAX - 2.0 * COL_PAD_X).max(0.0).floor();
            let left = ui.max_rect().left() + ((avail - w) / 2.0).round();
            let col = Rect::from_min_size(Pos2::new(left, ui.cursor().top()), Vec2::new(w, f32::INFINITY));
            ui.scope_builder(UiBuilder::new().max_rect(col).layout(Layout::top_down(Align::Min)), |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                ui.add_space(DOOR_TOP);
                ui.add(
                    egui::Label::new(
                        RichText::new("What would you like to hear?").font(bold(HEADING_PT)).color(t.text),
                    )
                    .wrap(),
                );
                ui.add_space(HEADING_GAP);
                let mut event = body(ui, c, DOOR_TEXT_H, "Or drop a file here.", voices_ok, t);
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
                event
            })
            .inner
        })
        .inner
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
    let meta_g = one_line(ui, meta, regular(CARD_META_PT), t.dim, text_w);
    let gap = 2.0;
    let top = (rect.center().y - (title_g.size().y + gap + meta_g.size().y) / 2.0).round();
    let painter = ui.painter();
    painter.galley(Pos2::new(text_left, top), title_g.clone(), t.text);
    painter.galley(Pos2::new(text_left, top + title_g.size().y + gap), meta_g, t.dim);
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
    let w = SHEET_W.min(area.width() - SHEET_MARGIN).max(0.0).floor();
    let card_left = (area.center().x - w / 2.0).round();
    let card_top = (area.top() + SHEET_TOP + (1.0 - alpha) * SHEET_RISE).round();

    egui::Area::new(id)
        .order(Order::Middle)
        .fixed_pos(area.min)
        .constrain(false)
        .fade_in(false)
        .interactable(open)
        .show(ctx, |ui| {
            ui.multiply_opacity(alpha);
            let (_, scrim) = ui.allocate_exact_size(area.size(), Sense::click());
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
                            if let Some(e) = body(ui, c, SHEET_TEXT_H, "Audio keeps playing.", voices_ok, t) {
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
    use std::path::{Path, PathBuf};

    fn d(text: &str, staged: &[&str]) -> Detected {
        let staged: Vec<PathBuf> = staged.iter().map(PathBuf::from).collect();
        let is_file = |p: &Path| matches!(p.to_str().unwrap(),
            "/home/u/a.pdf" | "/home/u/notes.md" | "/home/u/photo.png" | "/abs/b.txt");
        let readable = |p: &Path| !p.to_str().unwrap().ends_with(".png");
        detect(text, &staged, &is_file, &readable, Some(Path::new("/home/u")))
    }

    #[test]
    fn detects_what_the_box_holds() {
        assert_eq!(d("", &[]), Detected::Empty);
        assert_eq!(d("   \n \t", &[]), Detected::Empty);
        assert_eq!(d("https://example.org/a?b=1", &[]), Detected::Link);
        assert_eq!(d("  https://example.org/a  ", &[]), Detected::Link);
        assert!(matches!(d("https://example.org/a and more words", &[]), Detected::Text { .. }));
        assert_eq!(d("~/a.pdf", &[]), Detected::File { name: "a.pdf".into() });
        assert_eq!(d("/abs/b.txt", &[]), Detected::File { name: "b.txt".into() });
        assert_eq!(d("~/photo.png", &[]), Detected::Unsupported { name: "photo.png".into() });
        assert!(matches!(d("/no/such/file.pdf", &[]), Detected::Text { .. }), "a missing file is just text");
        assert!(matches!(d("/home/u", &[]), Detected::Text { .. }), "a folder is just text");
        assert_eq!(d("ignored", &["/home/u/notes.md"]), Detected::File { name: "notes.md".into() });
        assert_eq!(d("", &["/home/u/a.pdf", "/home/u/notes.md"]), Detected::Files { count: 2 });
        assert_eq!(d("", &["/home/u/a.pdf", "/home/u/photo.png"]), Detected::Unsupported { name: "photo.png".into() });
    }

    #[test]
    fn text_length_becomes_minutes() {
        let words = |n: usize| vec!["word"; n].join(" ");
        assert_eq!(d(&words(40), &[]), Detected::Text { minutes: 0 });
        assert_eq!(d(&words(165), &[]), Detected::Text { minutes: 1 });
        assert_eq!(d(&words(500), &[]), Detected::Text { minutes: 3 });
        assert_eq!(detected_label(&Detected::Text { minutes: 0 }), "Text, under a minute");
        assert_eq!(detected_label(&Detected::Text { minutes: 3 }), "Text, about 3 min");
        assert_eq!(detected_label(&Detected::File { name: "a.pdf".into() }), "File: a.pdf");
        assert_eq!(detected_label(&Detected::Files { count: 3 }), "3 files");
        assert_eq!(detected_label(&Detected::Empty), "");
    }

    #[test]
    fn enter_rules() {
        use EnterDoes::*;
        assert_eq!(enter_does("one line", false, false), Listen);
        assert_eq!(enter_does("two\nlines", false, false), Newline);
        assert_eq!(enter_does("two\nlines", true, false), Listen);
        assert_eq!(enter_does("one line", false, true), Newline);
        assert_eq!(enter_does("anything", true, true), Shelf);
    }

    #[test]
    fn the_box_holds_one_thing_and_the_newer_input_wins() {
        let mut c = Composer::default();
        c.text = "some typed words".into();
        c.stage(vec![PathBuf::from("/home/u/a.pdf")]);
        assert_eq!(c.text, "a.pdf");
        assert_eq!(c.staged.len(), 1);
        c.text.push('x');
        c.typed();
        assert!(c.staged.is_empty(), "typing after choosing a file drops the file");
        c.stage(vec![PathBuf::from("/x/1.md"), PathBuf::from("/x/2.md")]);
        assert_eq!(c.text, "");
        c.clear();
        assert!(c.text.is_empty() && c.staged.is_empty());
    }

    #[test]
    fn can_read_sniffs_content() {
        let dir = tempfile::tempdir().unwrap();
        let p = |n: &str, bytes: &[u8]| { let f = dir.path().join(n); std::fs::write(&f, bytes).unwrap(); f };
        assert!(can_read(&p("a.txt", b"plain words")));
        assert!(can_read(&p("noext", "caf\u{e9} na\u{ef}ve".as_bytes())));
        assert!(can_read(&p("scan.PDF", b"%PDF-1.7 \x00\x01")));
        assert!(!can_read(&p("img.png", b"\x89PNG\r\n\x1a\n\x00\x00")));
        assert!(!can_read(&p("bad.txt", b"\xff\xfe\xfd")));
        assert!(!can_read(dir.path()));
        assert!(!can_read(&dir.path().join("missing")));
    }
}
