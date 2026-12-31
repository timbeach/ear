//! The shelf panel on the left: New, then what is getting ready, what to
//! continue and what is on the shelf, as two-line rows.

use crate::composer;
use crate::data::{display_title, ReaderDoc};
use crate::icons;
use crate::notices::plain_error;
use crate::poll::{Phase, World};
use crate::prefs::{Motion, Prefs};
use crate::theme::{self, Tokens, BOLD, ROW_MIN};
use ear::continued::Item;
use eframe::egui::{
    self, text::LayoutJob, text::TextWrapping, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Galley,
    Id, Margin, Popup, PopupCloseBehavior, Pos2, Rect, RectAlign, Role, ScrollArea, Sense, Stroke, StrokeKind,
    TextEdit, TextFormat, UiBuilder, Vec2, WidgetInfo,
};
use std::cmp::Reverse;
use std::sync::Arc;
use std::time::Duration;

/// What a row stands for.
#[derive(Clone, PartialEq, Debug)]
pub enum RowKind {
    /// A shelf item being made; `failed` holds the reason it stopped.
    Render { failed: Option<String> },
    Session,
    Shelf,
}

/// One row of the panel, ready to draw.
#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    /// `render:<slug>`, `session:<id>` or `shelf:<slug>`.
    pub key: String,
    pub title: String,
    pub meta: String,
    /// How far along, 0 to 1, when there is a place to show.
    pub progress: Option<f32>,
    /// The item the player holds or is getting ready.
    pub now: bool,
    pub kind: RowKind,
}

/// The rows of each group, in the order they show.
#[derive(Default, Clone, PartialEq, Debug)]
pub struct Groups {
    pub getting_ready: Vec<Row>,
    pub cont: Vec<Row>,
    pub shelf: Vec<Row>,
    /// The loaded item has been heard to the end: its row keeps its place
    /// and tint but no longer shows it playing.
    pub now_ended: bool,
}

/// The item a row's key names, if it is one that can be played.
pub fn item_of(key: &str) -> Option<Item> {
    match key.split_once(':')? {
        ("session", id) => Some(Item::Session(id.to_string())),
        ("shelf", slug) => Some(Item::Shelf(slug.to_string())),
        _ => None,
    }
}

/// A length in words: "under a minute", "12 min", "1 h", "6 h 20 min".
pub fn fmt_dur(secs: f64) -> String {
    let secs = secs.max(0.0);
    if secs < 60.0 {
        return "under a minute".to_string();
    }
    let mins = ((secs / 60.0).round() as u64).max(1);
    match (mins / 60, mins % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// A shelf item's second line: its length, or how far in and how much is left.
pub fn shelf_meta(duration: Option<f64>, pos: Option<f64>) -> String {
    match (duration, pos) {
        (None, None) => String::new(),
        (Some(d), None) => fmt_dur(d),
        (Some(d), Some(p)) => format!("{} in, {} left", fmt_dur(p), fmt_dur(d - p)),
        (None, Some(p)) => format!("{} in", fmt_dur(p)),
    }
}

/// A session's second line and progress, at paragraph `idx` of `total`.
fn session_meta(idx: usize, total: usize) -> (String, Option<f32>) {
    if total == 0 {
        return (format!("\u{b6} {}", idx + 1), None);
    }
    let n = (idx + 1).min(total);
    (format!("\u{b6} {n} of {total}"), Some(n as f32 / total as f32))
}

fn fraction(pos: f64, duration: Option<f64>) -> Option<f32> {
    duration.filter(|d| *d > 0.0).map(|d| (pos / d).clamp(0.0, 1.0) as f32)
}

/// The item the player holds, is getting ready or has just finished. An
/// item named by an old state that the player does not hold is not loaded.
fn loaded(world: &World) -> Option<&ReaderDoc> {
    world.doc.as_deref().filter(|_| world.phase != Phase::Nothing)
}

pub fn doc_key(d: &ReaderDoc) -> String {
    if d.session {
        format!("session:{}", d.key)
    } else {
        format!("shelf:{}", d.key)
    }
}

/// The loaded item's row, from what the player says now.
fn now_row(world: &World, d: &ReaderDoc) -> Row {
    let lib = &world.lib;
    // Heard to the end: the line is full.
    let ended = world.phase == Phase::Ended;
    if d.session {
        let saved = lib.resume.iter().find(|r| r.session == d.key).map(|r| r.chunk_idx);
        // Heard to the end: on its last paragraph.
        let last = ended.then(|| d.texts.len().saturating_sub(1));
        let idx = world.current.or(last).or(saved).unwrap_or(0);
        let (meta, progress) = session_meta(idx, d.texts.len());
        Row {
            key: doc_key(d),
            title: display_title(&d.title),
            meta,
            progress: if ended { Some(1.0) } else { progress.or(Some(0.0)) },
            now: true,
            kind: RowKind::Session,
        }
    } else {
        let item = lib.shelf.iter().find(|s| s.slug == d.key);
        let duration = item.and_then(|s| s.duration).or(d.total_secs);
        // The player's time while it holds the item, else the saved place.
        let pos = if world.snap.mpv_up && world.snap.pos >= 0 {
            Some(world.snap.time_pos)
        } else {
            item.and_then(|s| s.resume_secs)
        };
        let title = item.map_or(d.title.as_str(), |s| s.title.as_str());
        Row {
            key: doc_key(d),
            title: display_title(title),
            meta: shelf_meta(duration, pos),
            progress: Some(if ended { 1.0 } else { pos.and_then(|p| fraction(p, duration)).unwrap_or(0.0) }),
            now: true,
            kind: RowKind::Shelf,
        }
    }
}

/// Sorts newest first by `at`, then by title, then by key, so rows with
/// the same time never swap places between looks.
fn sort_rows(rows: &mut [(u64, Row)]) {
    rows.sort_by(|(a_at, a), (b_at, b)| {
        (Reverse(*a_at), a.title.to_lowercase(), &a.key).cmp(&(Reverse(*b_at), b.title.to_lowercase(), &b.key))
    });
}

/// The panel's rows from one look at the world, leaving out what is `gone`.
/// A shelf item out of Continue is back among the shelf's rows.
pub fn groups(world: &World, gone: &Gone) -> Groups {
    let lib = &world.lib;
    let shown = |r: &Row| !gone.trashed.contains(&r.key);

    let getting_ready = lib
        .rendering
        .iter()
        .map(|j| {
            let failed = j.stalled.then(|| {
                j.error.clone().filter(|e| !e.trim().is_empty()).unwrap_or_else(|| NO_REASON.to_string())
            });
            let meta = if failed.is_some() {
                "Stopped part way.".to_string()
            } else {
                format!("{} of {} paragraphs", j.done, j.total)
            };
            Row {
                key: format!("render:{}", j.slug),
                title: display_title(&j.title),
                meta,
                progress: (j.total > 0).then(|| (j.done as f32 / j.total as f32).min(1.0)),
                now: false,
                kind: RowKind::Render { failed },
            }
        })
        .filter(shown)
        .collect();

    let now = loaded(world).filter(|d| !d.session || !gone.left.iter().any(|(k, _)| *k == doc_key(d)));
    let now_key = now.map(doc_key);
    let not_now = |key: &str| now_key.as_deref() != Some(key);

    let mut saved: Vec<(u64, Row)> = Vec::new();
    for r in &lib.resume {
        let key = format!("session:{}", r.session);
        if not_now(&key) && !gone.place(&key, r.saved_at) {
            let (meta, progress) = session_meta(r.chunk_idx, r.total);
            let row = Row { key, title: display_title(&r.title), meta, progress, now: false, kind: RowKind::Session };
            saved.push((r.saved_at, row));
        }
    }
    let mut fresh: Vec<(u64, Row)> = Vec::new();
    for s in &lib.shelf {
        let key = format!("shelf:{}", s.slug);
        if !not_now(&key) {
            continue;
        }
        let title = display_title(&s.title);
        match s.resume_secs.filter(|_| !gone.place(&key, s.resume_at)) {
            Some(pos) => {
                let meta = shelf_meta(s.duration, Some(pos));
                let progress = Some(fraction(pos, s.duration).unwrap_or(0.0));
                saved.push((s.resume_at, Row { key, title, meta, progress, now: false, kind: RowKind::Shelf }));
            }
            None => {
                let meta = s.duration.map(fmt_dur).unwrap_or_default();
                fresh.push((s.created_at, Row { key, title, meta, progress: None, now: false, kind: RowKind::Shelf }));
            }
        }
    }
    sort_rows(&mut saved);
    sort_rows(&mut fresh);

    let cont = now
        .map(|d| now_row(world, d))
        .into_iter()
        .chain(saved.into_iter().map(|(_, r)| r))
        .filter(shown)
        .collect();
    let shelf = fresh.into_iter().map(|(_, r)| r).filter(shown).collect();
    let now_ended = now.is_some() && world.phase == Phase::Ended;
    Groups { getting_ready, cont, shelf, now_ended }
}

/// What removals leave out of the rows until the library, which is read
/// once a second, no longer has it.
#[derive(Default, Clone, PartialEq, Debug)]
pub struct Gone {
    /// Rows of items taken off the shelf.
    pub trashed: Vec<String>,
    /// Rows taken out of Continue, and the epoch second each left. A place
    /// saved after that is a new one, and shows.
    pub left: Vec<(String, u64)>,
}

impl Gone {
    /// Whether the place saved at `saved_at` for the row `key` was removed.
    fn place(&self, key: &str, saved_at: u64) -> bool {
        self.left.iter().any(|(k, at)| k == key && saved_at <= *at)
    }
}

/// What the panel asks the desk to do.
#[derive(Clone, PartialEq, Debug)]
pub enum ShelfEvent {
    New,
    /// Play the row with this key.
    Play(String),
    /// Give the row with this key a new title.
    Rename { key: String, title: String },
    /// Remove the row with this key: a session from Continue, a shelf item
    /// from the shelf.
    Remove(String),
    /// Take the row with this key out of Continue; a shelf item stays on the shelf.
    Leave(String),
    /// Take every row out of Continue but the loaded one.
    ClearContinue,
    /// Save the session with this key to the shelf.
    SaveToShelf(String),
    /// Start the failed render of this slug again.
    TryAgain(String),
    /// Give up on the failed render of this slug.
    RemoveRender(String),
}

/// What the panel keeps between frames.
#[derive(Default)]
pub struct ShelfState {
    /// The key of the row whose title is being edited, and the title as typed.
    renaming: Option<(String, String)>,
    /// The edit has just begun: the field takes the caret and selects the title.
    rename_started: bool,
    /// A new title sent to the desk, shown on its row until the shelf has it.
    renamed: Option<(String, String)>,
    /// The row whose menu is open, and the rect the menu opens beside.
    menu: Option<OpenMenu>,
    /// The menu was opened from the keyboard: its first line takes the focus.
    menu_focus: bool,
    /// The order of the rows when a row was last clicked to play.
    order_at_click: Option<Vec<String>>,
    /// A row was removed from the keyboard; once it goes, the focus moves on.
    refocus: Option<Refocus>,
    /// The row the focus moved on to, while it stays there.
    refocused: Option<Id>,
}

struct OpenMenu {
    row: Row,
    /// What the menu opens beside.
    anchor: Rect,
    in_continue: bool,
}

/// Where the focus goes once a row removed from the keyboard is gone.
struct Refocus {
    /// The keys of the group's rows when it was removed.
    group: Vec<String>,
    /// The row to go to.
    to: String,
    /// The button pressed, which holds the focus until its row goes.
    from: Id,
}

impl ShelfState {
    /// A rename did not take: the row shows its old title again.
    pub fn rename_failed(&mut self) {
        self.renamed = None;
    }

    /// A title is being edited.
    pub fn renaming(&self) -> bool {
        self.renaming.is_some()
    }

    /// Leaves the edit, keeping the old title.
    pub fn cancel_rename(&mut self) {
        self.renaming = None;
    }

    /// Notes that the row `key` is being removed by a press of a key on
    /// `from`: when it goes, the focus goes to the row that takes its place
    /// in `group`, or to the one above if it was the last.
    fn removed_by_key(&mut self, key: &str, group: &[Row], from: Id) {
        self.refocus = neighbour(group, key).map(|to| Refocus {
            group: group.iter().map(|r| r.key.clone()).collect(),
            to: to.to_string(),
            from,
        });
    }

    /// The row to give the focus to now, if a removed one has just gone. A
    /// focus the person has moved elsewhere meanwhile is left where it is.
    fn refocus_due(&mut self, g: &Groups, focused: Option<Id>) -> Option<String> {
        let r = self.refocus.as_ref()?;
        if focused.is_some_and(|f| f != r.from) {
            self.refocus = None;
            return None;
        }
        let as_it_was = |rows: &[Row]| rows.iter().map(|r| &r.key).eq(r.group.iter());
        if as_it_was(&g.cont) || as_it_was(&g.shelf) {
            return None;
        }
        self.refocus.take().map(|r| r.to)
    }

    /// A row was removed from the keyboard and the focus stays among the rows.
    pub fn keeps_focus(&self, ctx: &egui::Context) -> bool {
        let focused = ctx.memory(|m| m.focused());
        self.refocus.is_some() || (focused.is_some() && focused == self.refocused)
    }

    /// The panel is not drawn: an edit or a row menu it had open goes, so
    /// nothing waits on a panel that cannot be seen.
    pub fn put_away(&mut self, ctx: &egui::Context) {
        self.renaming = None;
        self.refocus = None;
        if self.menu.take().is_some() {
            Popup::close_id(ctx, menu_id());
        }
    }
}

/// The panel's width when the desk first opens.
pub const WIDTH: f32 = 276.0;
/// The strip that stands in for the panel when it is not docked.
pub const STRIP_H: f32 = 52.0;
const STRIP_PAD_X: f32 = 10.0;
const STRIP_BTN_H: f32 = 36.0;
const STRIP_GAP: f32 = 8.0;
/// The slid-in panel leaves at least this much of the window showing.
const SLIDE_MARGIN: f32 = 56.0;
const PAD_L: f32 = 14.0;
const PAD_R: f32 = 10.0;
const PAD_T: f32 = 9.0;
const PAD_B: f32 = 11.0;
const TITLE_PT: f32 = 15.0;
const TITLE_LINE: f32 = 19.5;
const META_PT: f32 = 13.0;
const META_GAP: f32 = 3.0;
const GROUP_PT: f32 = 13.0;
const GROUP_TOP: f32 = 20.0;
const GROUP_BOTTOM: f32 = 6.0;
/// Space between New and the scrolling rows.
const SCROLL_TOP: f32 = 6.0;
const ROW_GAP: f32 = 2.0;
const ROW_RADIUS: u8 = 8;
const MORE_W: f32 = 32.0;
const MORE_H: f32 = 36.0;
const MORE_GAP: f32 = 6.0;
/// The remove button on a Continue row: a full target round a small mark.
const REMOVE: f32 = 36.0;
const REMOVE_ICON: f32 = 12.0;
/// How far the fill behind a hovered button on a Continue row stays inside
/// its target, so it never covers a long second line.
const FILL_INSET: f32 = 5.0;
/// Between the remove button's target and the row's edge, and the more button's.
const REMOVE_EDGE: f32 = 2.0;
const REMOVE_GAP: f32 = 8.0;
/// Height of the Clear control's target on the Continue heading.
const CLEAR_H: f32 = 36.0;
const MORE_ICON: f32 = 18.0;
const PROG_H: f32 = 3.0;
const PROG_BOTTOM: f32 = 4.0;
const MARK_W: f32 = 3.0;
const MARK_INSET: f32 = 8.0;
const BARS: f32 = 16.0;
const BARS_GAP: f32 = 4.0;
const WARN: f32 = 15.0;
const BTN_H: f32 = 36.0;
const BTN_PAD: f32 = 12.0;
const BTN_GAP: f32 = 8.0;
const RENAME_H: f32 = 36.0;
const MENU_W: f32 = 168.0;
const MENU_ROW: f32 = 36.0;
/// A failed render's reason when its log says nothing.
const NO_REASON: &str = "It stopped without saying why.";
/// How often the level bars step while playing with Motion Full. Each step
/// redraws the whole window, so this sets most of what a playing desk costs.
/// Measured in the release build playing a large book (the desk's own
/// threads, percent of one core): about 6 at ten steps a second, about 3.5
/// at four, about 1.4 with the bars still. Four is the chosen rule: half the
/// cost of ten, and a calmer pulse.
const LEVEL_FRAME: Duration = Duration::from_millis(250);
/// One rise and fall of the level bars, in seconds.
const LEVEL_PERIOD: f64 = 1.1;

fn regular(pt: f32) -> FontId {
    FontId::new(pt, FontFamily::Proportional)
}

fn bold(pt: f32) -> FontId {
    FontId::new(pt, FontFamily::Name(BOLD.into()))
}

/// The second line's colour on a row's background: dim only on the panel.
fn meta_color(t: &Tokens, on_panel: bool) -> Color32 {
    if on_panel { t.dim } else { t.text2 }
}

/// `text` wrapped to `width` on at most `rows` lines, the last cut short
/// with an ellipsis.
fn wrapped(ui: &egui::Ui, text: &str, font: FontId, color: Color32, width: f32, rows: usize, line: Option<f32>) -> Arc<Galley> {
    let mut format = TextFormat::simple(font, color);
    format.line_height = line;
    let mut job = LayoutJob::single_section(text.to_string(), format);
    job.wrap = TextWrapping { max_width: width.max(1.0), max_rows: rows, break_anywhere: false, overflow_character: Some('\u{2026}') };
    ui.painter().layout_job(job)
}

/// When the level bars want their next step: only while playing, with
/// Motion Full, and while their row can be seen (the panel itself is drawn
/// only when the window is wide enough). Otherwise they stand still and ask
/// for nothing.
fn level_step(moving: bool, visible: bool) -> Option<Duration> {
    (moving && visible).then_some(LEVEL_FRAME)
}

/// Whether the level bars move at all: while playing, with Motion Full.
fn bars_move(playing: bool, motion: Motion) -> bool {
    playing && motion == Motion::Full
}

/// The level bars' heights: rising and falling in turn while `moving`,
/// else a still glyph.
fn level_heights(time: f64, moving: bool) -> [f32; 3] {
    if !moving {
        return [0.4, 1.0, 0.65];
    }
    let bar = |delay: f64| {
        let phase = ((time - delay) / LEVEL_PERIOD).rem_euclid(1.0);
        (0.3 + 0.7 * (0.5 - 0.5 * (std::f64::consts::TAU * phase).cos())) as f32
    };
    [bar(0.0), bar(0.25), bar(0.5)]
}

/// Draws the panel: New, then each group that has rows. `playing` says
/// the loaded item's audio is playing now.
pub fn show(ui: &mut egui::Ui, st: &mut ShelfState, g: &Groups, playing: bool, t: &Tokens, prefs: &Prefs) -> Option<ShelfEvent> {
    let mut event = None;
    if composer::new_button(ui, t) {
        event = Some(ShelfEvent::New);
    }
    let order: Vec<String> = g.getting_ready.iter().chain(&g.cont).chain(&g.shelf).map(|r| r.key.clone()).collect();
    // A row that went away takes its rename with it.
    if st.renaming.as_ref().is_some_and(|(k, _)| !order.contains(k)) {
        st.renaming = None;
    }
    // A title the shelf now has needs no echo.
    if let Some((key, title)) = &st.renamed {
        let rows = g.getting_ready.iter().chain(&g.cont).chain(&g.shelf);
        if rows.clone().any(|r| &r.key == key && r.title == display_title(title)) || !rows.clone().any(|r| &r.key == key) {
            st.renamed = None;
        }
    }
    if let Some(key) = st.refocus_due(g, ui.memory(|m| m.focused())) {
        let id = row_id(&key);
        ui.memory_mut(|m| m.request_focus(id));
        st.refocused = Some(id);
    }
    let moving = bars_move(playing, prefs.motion);
    // Rows scrolled up stop short of New.
    ui.add_space(SCROLL_TOP);
    ScrollArea::vertical()
        .id_salt("shelf_rows")
        .animated(prefs.motion.scrolls())
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(0.0, ROW_GAP);
            let mut any = false;
            for (name, rows) in [("Getting ready", &g.getting_ready), ("Continue", &g.cont), ("Shelf", &g.shelf)] {
                if rows.is_empty() {
                    continue;
                }
                let in_continue = name == "Continue";
                let above = if any { GROUP_TOP } else { GROUP_TOP - SCROLL_TOP };
                if group_name(ui, name, above, in_continue && clear_offered(rows), t) {
                    event = Some(ShelfEvent::ClearContinue);
                }
                any = true;
                for row in rows {
                    let level = if g.now_ended { None } else { Some(moving) };
                    if let Some(ev) = row_ui(ui, st, row, rows, in_continue, level, &order, t) {
                        event = Some(ev);
                    }
                }
            }
            if !any {
                ui.add_space(GROUP_TOP);
                let w = ui.available_width() - 12.0;
                let g = wrapped(ui, "Nothing here yet. What you save to the shelf shows here.", regular(14.0), t.dim, w, 4, None);
                let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), g.size().y), Sense::hover());
                ui.painter().galley(rect.min + Vec2::new(6.0, 0.0), g, t.dim);
            }
        });
    if let Some(ev) = menu(ui, st, g, t) {
        event = Some(ev);
    }
    event
}

/// What the strip asks for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum StripEvent {
    Shelf,
    New,
}

/// The strip at the top of the main area while the panel is not docked:
/// Shelf, which brings the panel, and New.
pub fn strip(ui: &mut egui::Ui, t: &Tokens) -> Option<StripEvent> {
    let full = ui.max_rect();
    ui.allocate_rect(full, Sense::hover());
    let line = Rect::from_min_max(Pos2::new(full.left(), full.bottom() - 1.0), full.max);
    ui.painter().rect_filled(line, 0.0, t.line);
    let shelf = composer::Btn {
        kind: composer::Kind::Strip,
        label: "Shelf",
        icon: Some(icons::list),
        key: None,
        hover: "Show the shelf (Ctrl B)",
        enabled: true,
    };
    let new = composer::Btn {
        kind: composer::Kind::New,
        label: "New",
        icon: Some(icons::plus),
        key: None,
        hover: "New (Ctrl N)",
        enabled: true,
    };
    let top = (full.top() + (STRIP_H - 1.0 - STRIP_BTN_H) / 2.0).round();
    let mut x = full.left() + STRIP_PAD_X;
    let mut event = None;
    for (b, ev) in [(&shelf, StripEvent::Shelf), (&new, StripEvent::New)] {
        let r = Rect::from_min_size(Pos2::new(x, top), Vec2::new(composer::btn_width(ui, b), STRIP_BTN_H));
        if composer::button(ui, r, ui.scope_id().with(b.label), b, t) {
            event = Some(ev);
        }
        x = r.right() + STRIP_GAP;
    }
    event
}

/// What happened to the slid-in panel this frame.
pub struct Slid {
    pub event: Option<ShelfEvent>,
    /// The backdrop beside the panel was clicked.
    pub dismissed: bool,
}

/// The panel slid in from the left over `area`, the main area, with the
/// backdrop over the rest. Call every frame: it slides out by itself once
/// closed, and is not drawn at all once out.
#[allow(clippy::too_many_arguments)]
pub fn slide_in(
    ctx: &egui::Context,
    area: Rect,
    open: bool,
    st: &mut ShelfState,
    g: &Groups,
    playing: bool,
    t: &Tokens,
    prefs: &Prefs,
) -> Slid {
    let id = Id::unique("ear_shelf_slide");
    let shown = ctx.animate_bool_with_time(id.with("slide"), open, prefs.motion.dur(0.18));
    if shown <= 0.0 {
        return Slid { event: None, dismissed: false };
    }
    let w = WIDTH.min(area.width() - SLIDE_MARGIN).max(0.0).floor();
    let left = (area.left() - (1.0 - shown) * w).round();
    egui::Area::new(id)
        .order(egui::Order::Middle)
        .fixed_pos(area.min)
        .constrain(false)
        .fade_in(false)
        .interactable(open)
        .show(ctx, |ui| {
            // A click target only: Tab never stops on the backdrop.
            let (_, scrim) = ui.allocate_exact_size(area.size(), Sense::CLICK);
            ui.painter().rect_filled(area, 0.0, t.scrim.gamma_multiply(shown));
            let panel = Rect::from_min_size(Pos2::new(left, area.top()), Vec2::new(w, area.height()));
            ui.painter().rect_filled(panel, 0.0, t.panel);
            let edge = Rect::from_min_max(Pos2::new(panel.right() - 1.0, panel.top()), panel.max);
            ui.painter().rect_filled(edge, 0.0, t.edge);
            let inner = Rect::from_min_max(
                Pos2::new(panel.left() + 12.0, panel.top() + 14.0),
                Pos2::new(panel.right() - 12.0, panel.bottom() - 14.0),
            );
            let event = ui
                .scope_builder(UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
                    show(ui, st, g, playing, t, prefs)
                })
                .inner;
            let outside = ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| !panel.contains(p));
            Slid {
                event: event.filter(|_| open),
                dismissed: open && scrim.clicked() && outside,
            }
        })
        .inner
}

/// Clear is offered when it would remove two rows or more; one has its own
/// button. The loaded row stays, so it does not count.
fn clear_offered(rows: &[Row]) -> bool {
    rows.iter().filter(|r| !r.now).count() >= 2
}

/// A group's name, in the dim colour, sentence case; with `clear`, the Clear
/// control at its right. True when that was pressed.
fn group_name(ui: &mut egui::Ui, name: &str, above: f32, clear: bool, t: &Tokens) -> bool {
    ui.add_space(above - ROW_GAP);
    let g = ui.painter().layout_no_wrap(name.to_string(), bold(GROUP_PT), t.dim);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), g.size().y), Sense::hover());
    ui.painter().galley(rect.min + Vec2::new(6.0, 0.0), g, t.dim);
    let pressed = clear && clear_button(ui, rect, t);
    ui.add_space(GROUP_BOTTOM - ROW_GAP);
    pressed
}

/// Clear, a quiet word on the heading's line `line`. Its target reaches up
/// into the space above, where there is nothing else to press.
fn clear_button(ui: &mut egui::Ui, line: Rect, t: &Tokens) -> bool {
    let word = |c: Color32| ui.painter().layout_no_wrap("Clear".to_string(), regular(GROUP_PT), c);
    let w = word(t.dim).size().x + 2.0 * BTN_PAD;
    let hit = Rect::from_min_max(Pos2::new(line.right() - w, line.bottom() + 4.0 - CLEAR_H), Pos2::new(line.right(), line.bottom() + 4.0));
    let resp = ui.interact(hit, Id::unique("ear_shelf_clear"), Sense::click());
    if resp.gained_focus() {
        resp.scroll_to_me(None);
    }
    let ink = if resp.hovered() || resp.has_focus() { t.text } else { t.dim };
    let g = word(ink);
    let at = Pos2::new(hit.right() - BTN_PAD - g.size().x, line.top());
    if resp.has_focus() {
        let ring = Rect::from_min_size(at, g.size()).expand2(Vec2::new(6.0, 3.0));
        ui.painter().rect_stroke(ring, CornerRadius::same(6), Stroke::new(2.0, t.accent), StrokeKind::Inside);
    }
    ui.painter().galley(at, g, ink);
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Clear Continue"));
    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Clear Continue").clicked()
}

/// One row: title, second line, progress, and the more button; under
/// Continue (`in_continue`) the remove button too.
/// `group` is every row of its group.
/// `level` is the loaded row's level glyph: moving, still, or none at all
/// once the item has been heard to the end. `order` is every row's key, top
/// to bottom.
#[allow(clippy::too_many_arguments)]
fn row_ui(
    ui: &mut egui::Ui,
    st: &mut ShelfState,
    row: &Row,
    group: &[Row],
    in_continue: bool,
    level: Option<bool>,
    order: &[String],
    t: &Tokens,
) -> Option<ShelfEvent> {
    let mut event = None;
    let id = row_id(&row.key);
    let w = ui.available_width();
    // What stands to the right of the more button.
    let more_inset = if in_continue { REMOVE_EDGE + REMOVE + REMOVE_GAP } else { PAD_R };
    let text_w = w - PAD_L - more_inset - MORE_W - MORE_GAP;
    let failed = match &row.kind {
        RowKind::Render { failed } => failed.as_deref(),
        _ => None,
    };
    let playable = matches!(row.kind, RowKind::Session | RowKind::Shelf);
    let renaming = st.renaming.as_ref().is_some_and(|(k, _)| k == &row.key);
    let menu_here = st.menu.as_ref().is_some_and(|m| m.row.key == row.key);

    let shown_title = match &st.renamed {
        Some((k, title)) if k == &row.key => display_title(title),
        _ => row.title.clone(),
    };
    let title = wrapped(ui, &shown_title, regular(TITLE_PT), t.text, text_w, 2, Some(TITLE_LINE));
    // The field takes no less room than the title, so nothing below moves.
    let title_h = if renaming { title.size().y.max(RENAME_H) } else { title.size().y };
    let meta_h = ui.fonts_mut(|f| f.row_height(&regular(META_PT)));
    // The row says why in plain words; the engine's own words show on hover.
    let plain = failed.map(|raw| if raw == NO_REASON { raw.to_string() } else { plain_error(raw, None).text });
    let reason = plain.map(|r| wrapped(ui, &r, regular(META_PT), t.text2, w - PAD_L - PAD_R, 3, None));
    let mut h = PAD_T + title_h + META_GAP + meta_h + PAD_B;
    if let Some(r) = &reason {
        h += META_GAP + r.size().y + BTN_GAP + BTN_H;
    }
    let h = h.max(ROW_MIN).ceil();

    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let sense = if playable && !renaming { Sense::click() } else { Sense::hover() };
    let resp = ui.interact(rect, id, sense);
    let hovered = ui.rect_contains_pointer(rect);
    let on_panel = !row.now && !(hovered && playable) && !menu_here;
    let painter = ui.painter().clone();
    let radius = CornerRadius::same(ROW_RADIUS);
    if row.now {
        painter.rect_filled(rect, radius, t.accent_soft);
        let mark = Rect::from_min_max(
            Pos2::new(rect.left() + 4.0, rect.top() + MARK_INSET),
            Pos2::new(rect.left() + 4.0 + MARK_W, rect.bottom() - MARK_INSET),
        );
        painter.rect_filled(mark, CornerRadius::same(2), t.accent);
    } else if (hovered && playable) || menu_here {
        painter.rect_filled(rect, radius, t.raised);
    }

    // Line one: the title, or the field to rename it.
    let title_pos = Pos2::new(rect.left() + PAD_L, rect.top() + PAD_T);
    if renaming {
        // No buttons show meanwhile: under Continue, where they take the most,
        // the field has their room.
        let field_w = if in_continue { w - PAD_L - PAD_R } else { text_w };
        if let Some(ev) = rename_field(ui, st, row, Rect::from_min_size(title_pos, Vec2::new(field_w, RENAME_H)), t) {
            event = Some(ev);
        }
    } else {
        painter.galley(title_pos, title, t.text);
    }

    // Line two: the level bars on the loaded row, then the words.
    let quiet = meta_color(t, on_panel);
    let meta_ink = if failed.is_some() { t.danger } else { quiet };
    let mut x = rect.left() + PAD_L;
    let meta_y = title_pos.y + title_h + META_GAP;
    let mid = meta_y + meta_h / 2.0;
    if let (true, Some(moving)) = (row.now, level) {
        let time = ui.input(|i| i.time);
        let r = Rect::from_center_size(Pos2::new(x + BARS / 2.0 - 2.5, mid), Vec2::splat(BARS));
        icons::level(&painter, r, t.accent, level_heights(time, moving));
        x += BARS - 2.5 + BARS_GAP;
        if let Some(after) = level_step(moving, ui.is_rect_visible(r)) {
            ui.ctx().request_repaint_after(after);
        }
    }
    if failed.is_some() {
        icons::warning(&painter, Rect::from_center_size(Pos2::new(x + WARN / 2.0, mid), Vec2::splat(WARN)), t.danger);
        x += WARN + 6.0;
    }
    theme::paint_tabular(&painter, Pos2::new(x, meta_y), &row.meta, regular(META_PT), meta_ink);

    // A failed render: its reason, then what can be done.
    if let (Some(r), RowKind::Render { .. }) = (reason, &row.kind) {
        let slug = row.key.trim_start_matches("render:").to_string();
        let y = meta_y + meta_h + META_GAP;
        let reason_rect = Rect::from_min_size(Pos2::new(rect.left() + PAD_L, y), r.size());
        painter.galley(reason_rect.min, r.clone(), t.text2);
        if let Some(raw) = failed.filter(|raw| *raw != NO_REASON) {
            ui.interact(reason_rect, id.with("reason"), Sense::hover()).on_hover_ui(|ui| {
                ui.set_max_width(420.0);
                ui.label(egui::RichText::new("Details").font(bold(META_PT + 1.0)).color(t.text));
                ui.label(egui::RichText::new(raw).font(regular(META_PT + 1.0)).color(t.text2));
            });
        }
        let mut bx = rect.left() + PAD_L;
        let by = y + r.size().y + BTN_GAP;
        for (label, ev) in [("Try again", ShelfEvent::TryAgain(slug.clone())), ("Remove", ShelfEvent::RemoveRender(slug))] {
            let bw = (ui.painter().layout_no_wrap(label.into(), regular(TITLE_PT), t.text).size().x + 2.0 * BTN_PAD).ceil();
            let b = Rect::from_min_size(Pos2::new(bx, by), Vec2::new(bw, BTN_H));
            if small_button(ui, b, id.with(label), label, t) {
                event = Some(ev);
            }
            bx += bw + BTN_GAP;
        }
    }

    // The progress line along the bottom.
    if let Some(p) = row.progress {
        let line = Rect::from_min_max(
            Pos2::new(rect.left() + PAD_L, rect.bottom() - PROG_BOTTOM - PROG_H),
            Pos2::new(rect.right() - PAD_R, rect.bottom() - PROG_BOTTOM),
        );
        painter.rect_filled(line, CornerRadius::same(2), t.line);
        let fill = Rect::from_min_max(line.min, Pos2::new(line.left() + line.width() * p.clamp(0.0, 1.0), line.bottom()));
        if fill.width() > 0.0 {
            painter.rect_filled(fill, CornerRadius::same(2), if row.now { t.accent } else { t.dim });
        }
    }

    // The more button, its room always kept; shown on hover or focus.
    if playable && !renaming {
        let btn_top = rect.top() + (PAD_T - 4.0).max(2.0);
        let more = Rect::from_min_size(Pos2::new(rect.right() - more_inset - MORE_W, btn_top), Vec2::new(MORE_W, MORE_H));
        let mresp = ui.interact(more, id.with("more"), Sense::click());
        let more_focus = mresp.has_focus();
        if hovered || resp.has_focus() || more_focus || menu_here {
            let hot = mresp.hovered() || menu_here;
            if hot {
                let fill = if in_continue { more.shrink2(Vec2::new(0.0, FILL_INSET)) } else { more };
                painter.rect_filled(fill, CornerRadius::same(6), if row.now { t.raised } else { t.panel });
            }
            let icon = Rect::from_center_size(more.center(), Vec2::splat(MORE_ICON));
            icons::more(&painter, icon, if hot { t.text } else { t.text2 });
        }
        if more_focus {
            painter.rect_stroke(more, CornerRadius::same(6), Stroke::new(2.0, t.accent), StrokeKind::Inside);
        }
        mresp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "More"));
        let mresp = mresp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("More");
        if mresp.clicked() {
            open_menu(ui, st, row, more, in_continue);
            // A press of the mouse gives a button no focus: this was a key.
            st.menu_focus = more_focus;
        }
        if in_continue {
            let r = Rect::from_min_size(Pos2::new(rect.right() - REMOVE_EDGE - REMOVE, btn_top), Vec2::splat(REMOVE));
            let resp = remove_button(ui, r, id.with("remove"), quiet, row.now, t);
            if resp.clicked() && first_click(st, &resp, order) {
                if resp.has_focus() {
                    st.removed_by_key(&row.key, group, resp.id);
                }
                event = Some(ShelfEvent::Leave(row.key.clone()));
            }
        }
    }

    if resp.has_focus() {
        painter.rect_stroke(rect, radius, Stroke::new(2.0, t.accent), StrokeKind::Inside);
    }
    // A row the keyboard reaches, itself or one of its buttons, comes into view.
    let stops = [id, id.with("more"), id.with("remove"), id.with("Try again"), id.with("Remove")];
    if ui.memory(|m| stops.iter().any(|s| m.has_focus(*s) && !m.had_focus_last_frame(*s))) {
        ui.scroll_to_rect(rect, None);
    }
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, playable, row.title.as_str()));
    if playable && !renaming {
        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
        if resp.clicked() {
            // The played row moves to the top of Continue. Any click but a
            // stray second one plays its row.
            if first_click(st, &resp, order) {
                event = Some(ShelfEvent::Play(row.key.clone()));
                // Played from the keyboard, the row lets go of it, so Space
                // pauses and plays again as it does everywhere else.
                resp.surrender_focus();
            }
        }
        if resp.secondary_clicked() {
            let at = resp.interact_pointer_pos().unwrap_or(rect.center());
            open_menu(ui, st, row, Rect::from_pos(at), in_continue);
        }
    }
    event
}

/// Whether a click on a row or its remove button is meant for it. Both make
/// the rows move, so the second click of a double click can land on another
/// row than the first: that one is let go.
fn first_click(st: &mut ShelfState, resp: &egui::Response, order: &[String]) -> bool {
    click_counts(st, resp.double_clicked() || resp.triple_clicked(), order)
}

/// `first_click`, where `again` says the click followed another at once.
fn click_counts(st: &mut ShelfState, again: bool, order: &[String]) -> bool {
    let moved = st.order_at_click.as_deref().is_some_and(|o| o != order);
    st.order_at_click = Some(order.to_vec());
    !(moved && again)
}

/// The small x at the right edge of a Continue row: `quiet` until the
/// pointer or the keyboard is on it.
fn remove_button(ui: &egui::Ui, rect: Rect, id: Id, quiet: Color32, on_now: bool, t: &Tokens) -> egui::Response {
    let resp = ui.interact(rect, id, Sense::click());
    let radius = CornerRadius::same(6);
    let hot = resp.hovered();
    if hot {
        ui.painter().rect_filled(rect.shrink(FILL_INSET), radius, if on_now { t.raised } else { t.panel });
    }
    let icon = Rect::from_center_size(rect.center(), Vec2::splat(REMOVE_ICON));
    icons::close(ui.painter(), icon, if hot || resp.has_focus() { t.text } else { quiet });
    if resp.has_focus() {
        ui.painter().rect_stroke(rect, radius, Stroke::new(2.0, t.accent), StrokeKind::Inside);
    }
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Remove from Continue"));
    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Remove from Continue")
}

fn row_id(key: &str) -> Id {
    Id::unique(("ear_shelf_row", key))
}

/// The key of the row after `key` in `rows`, or of the one before it when it
/// is the last.
fn neighbour<'a>(rows: &'a [Row], key: &str) -> Option<&'a str> {
    let i = rows.iter().position(|r| r.key == key)?;
    rows.get(i + 1).or_else(|| rows.get(i.checked_sub(1)?)).map(|r| r.key.as_str())
}

fn menu_id() -> Id {
    Id::unique("ear_shelf_row_menu")
}

fn open_menu(ui: &egui::Ui, st: &mut ShelfState, row: &Row, anchor: Rect, in_continue: bool) {
    st.menu = Some(OpenMenu { row: row.clone(), anchor, in_continue });
    st.menu_focus = false;
    Popup::open_id(ui.ctx(), menu_id());
}

/// The open row menu: Play, Save to shelf (sessions), Rename, Remove.
fn menu(ui: &mut egui::Ui, st: &mut ShelfState, g: &Groups, t: &Tokens) -> Option<ShelfEvent> {
    let id = menu_id();
    let OpenMenu { row, anchor, in_continue } = st.menu.as_ref()?;
    let (row, anchor, in_continue) = (row.clone(), *anchor, *in_continue);
    if !Popup::is_id_open(ui.ctx(), id) {
        st.menu = None;
        return None;
    }
    let frame = Frame::new()
        .fill(t.raised)
        .stroke(Stroke::new(1.0, t.edge))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(6));
    let mut chosen = None;
    Popup::new(id, ui.ctx().clone(), anchor, ui.layer_id())
        .open_memory(None)
        .align(RectAlign::BOTTOM_END)
        .gap(4.0)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .frame(frame)
        .width(MENU_W)
        .show(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 2.0);
            let play = menu_item(ui, "Play", std::mem::take(&mut st.menu_focus), t);
            if play.clicked() {
                chosen = Some(ShelfEvent::Play(row.key.clone()));
            }
            let mut lines = vec![play.id];
            if row.kind == RowKind::Session {
                let save = menu_item(ui, "Save to shelf", false, t);
                if save.clicked() {
                    chosen = Some(ShelfEvent::SaveToShelf(row.key.clone()));
                }
                lines.push(save.id);
            }
            let rename = menu_item(ui, "Rename", false, t);
            lines.push(rename.id);
            if rename.clicked() {
                st.renaming = Some((row.key.clone(), row.title.clone()));
                st.rename_started = true;
                ui.ctx().request_repaint();
                Popup::close_id(ui.ctx(), id);
            }
            let remove = menu_item(ui, remove_label(&row.kind, in_continue), false, t);
            if remove.clicked() {
                if remove.has_focus() {
                    let group = if in_continue { &g.cont } else { &g.shelf };
                    st.removed_by_key(&row.key, group, remove.id);
                }
                chosen = Some(ShelfEvent::Remove(row.key.clone()));
            }
            lines.push(remove.id);
            keep_focus_in_menu(ui, &lines);
        });
    if chosen.is_some() {
        Popup::close_id(ui.ctx(), id);
    }
    if !Popup::is_id_open(ui.ctx(), id) {
        st.menu = None;
    }
    chosen
}

/// What the menu calls removing a row. On a shelf item under Continue it
/// says from where: the x beside the menu only takes it out of Continue.
fn remove_label(kind: &RowKind, in_continue: bool) -> &'static str {
    if in_continue && *kind == RowKind::Shelf { "Remove from shelf" } else { "Remove" }
}

/// While a line of the menu has the keyboard, Up, Down and Tab go round the
/// menu's `lines` only, so they cannot reach the rows behind it.
fn keep_focus_in_menu(ui: &egui::Ui, lines: &[Id]) {
    use egui::{Key, Modifiers};
    let Some(at) = ui.memory(|m| m.focused()).and_then(|f| lines.iter().position(|id| *id == f)) else { return };
    let keys = egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: false };
    ui.memory_mut(|m| m.set_focus_lock_filter(lines[at], keys));
    let (back, on) = ui.input_mut(|i| {
        let mut n = |modifiers, key| i.count_and_consume_key(modifiers, key);
        // With Shift first: a plain Tab also matches one pressed with Shift.
        let back = n(Modifiers::SHIFT, Key::Tab) + n(Modifiers::NONE, Key::ArrowUp);
        (back, n(Modifiers::NONE, Key::Tab) + n(Modifiers::NONE, Key::ArrowDown))
    });
    let n = lines.len();
    let to = (at + on + n * back - back) % n;
    if to != at {
        ui.memory_mut(|m| m.request_focus(lines[to]));
    }
}

/// One line of the menu; with `take_focus` it takes the keyboard.
fn menu_item(ui: &mut egui::Ui, label: &str, take_focus: bool, t: &Tokens) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), MENU_ROW), Sense::click());
    if take_focus {
        resp.request_focus();
    }
    if resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(rect, CornerRadius::same(6), t.panel);
    }
    let g = ui.painter().layout_no_wrap(label.to_string(), regular(TITLE_PT), t.text);
    ui.painter().galley(Pos2::new(rect.left() + 12.0, rect.center().y - g.size().y / 2.0), g, t.text);
    if resp.has_focus() {
        ui.painter().rect_stroke(rect, CornerRadius::same(6), Stroke::new(2.0, t.accent), StrokeKind::Inside);
    }
    resp.widget_info(|| WidgetInfo::labeled(Role::MenuItem, true, label));
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// A small outlined button on a failed render's row.
fn small_button(ui: &mut egui::Ui, rect: Rect, id: Id, label: &str, t: &Tokens) -> bool {
    let resp = ui.interact(rect, id, Sense::click());
    let radius = CornerRadius::same(8);
    if resp.hovered() {
        ui.painter().rect_filled(rect, radius, t.raised);
    }
    ui.painter().rect_stroke(rect, radius, Stroke::new(1.0, t.edge), StrokeKind::Inside);
    let g = ui.painter().layout_no_wrap(label.to_string(), regular(TITLE_PT), t.text);
    ui.painter().galley(rect.center() - g.size() / 2.0, g, t.text);
    if resp.has_focus() {
        ui.painter().rect_stroke(rect.expand(3.0), CornerRadius::same(11), Stroke::new(2.0, t.accent), StrokeKind::Outside);
    }
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// The title as a text field. Enter keeps the new title; Escape or a
/// click anywhere else leaves the old one.
fn rename_field(ui: &mut egui::Ui, st: &mut ShelfState, row: &Row, rect: Rect, t: &Tokens) -> Option<ShelfEvent> {
    let id = Id::unique(("ear_shelf_rename", &row.key));
    let (_, draft) = st.renaming.as_mut()?;
    if std::mem::take(&mut st.rename_started) {
        let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
        state.cursor.set_char_range(Some(egui::text::CCursorRange::select_all_str(draft)));
        state.store(ui.ctx(), id);
        ui.memory_mut(|m| m.request_focus(id));
    }
    let edit = TextEdit::singleline(draft)
        .id(id)
        .font(regular(TITLE_PT))
        .text_color(t.text)
        .margin(Margin::symmetric(6, 4))
        .align(egui::Align2::LEFT_CENTER)
        .min_size(rect.size())
        .desired_width(rect.width());
    // A child that takes no room in `ui`: the row's rect is already taken.
    let resp = ui.new_child(UiBuilder::new().max_rect(rect)).add(edit);
    if resp.lost_focus() {
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        let (key, title) = st.renaming.take()?;
        let title = title.trim().to_string();
        if enter && title != row.title {
            if !title.is_empty() {
                st.renamed = Some((key.clone(), title.clone()));
            }
            return Some(ShelfEvent::Rename { key, title });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{Library, RenderJob, ReaderDoc, ResumeRow, ShelfItem, Snapshot};
    use crate::poll::{Phase, World};
    use ear::session::{ResumePoint, State};
    use std::sync::Arc;

    fn item(slug: &str, title: &str, created_at: u64, pos: Option<(f64, u64)>) -> ShelfItem {
        ShelfItem {
            slug: slug.into(),
            title: title.into(),
            resume_secs: pos.map(|p| p.0),
            has_sidecar: true,
            duration: Some(600.0),
            created_at,
            resume_at: pos.map_or(0, |p| p.1),
        }
    }

    fn point(id: &str, title: &str, chunk_idx: usize, total: usize, saved_at: u64) -> ResumeRow {
        let point = ResumePoint { session: id.into(), chunk_idx, secs: 0.0, title: title.into(), saved_at };
        ResumeRow { session: id.into(), title: title.into(), chunk_idx, total, saved_at, point }
    }

    /// Shelf items a to e, two sessions with a saved place, one render, and
    /// shelf item b loaded and playing.
    fn world() -> World {
        let lib = Library {
            rendering: vec![RenderJob {
                slug: "r".into(), title: "Render".into(), done: 12, total: 40, stalled: false, error: None,
            }],
            shelf: vec![
                item("a", "Aspen", 10, None),
                item("b", "Birch", 30, None),
                item("c", "Cedar", 5, Some((60.0, 100))),
                item("d", "Delta", 6, Some((30.0, 0))),
                item("e", "Echo", 7, Some((30.0, 0))),
            ],
            resume: vec![point("s1", "Zed", 2, 10, 200), point("s2", "Alpha", 0, 4, 0)],
        };
        let mut state = State::default();
        state.active_shelf = Some("b".into());
        let mut snap = Snapshot::player_down(state);
        snap.mpv_up = true;
        snap.pos = 0;
        snap.time_pos = 90.0;
        let doc = ReaderDoc {
            key: "b".into(), title: "Birch".into(), session: false,
            texts: vec!["one".to_string(), "two".to_string()].into(),
            times: vec![(0.0, 300.0), (300.0, 600.0)], kinds: Vec::new(), chars: vec![3, 3],
            durations: vec![Some(300.0), Some(300.0)], total_secs: Some(600.0), source: String::new(),
        };
        World { snap, lib, doc: Some(Arc::new(doc)), current: Some(0), phase: Phase::Playing, voices_ok: true }
    }

    #[test]
    fn arrows_and_tab_stay_inside_an_open_menu() {
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        let t = Tokens::of(theme::Look::Night);
        let row = Row {
            key: "session:s".into(), title: "S".into(), meta: String::new(), progress: None, now: false,
            kind: RowKind::Session,
        };
        let mut st = ShelfState::default();
        let mut opened = false;
        let mut behind = None;
        let mut time = 0.0;
        // One press, then a few frames for the focus to settle. True while
        // the button behind the menu does not have the focus.
        let mut press = |key: Option<egui::Key>, modifiers: egui::Modifiers| {
            for n in 0..4 {
                time += 0.1;
                let mut input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0))),
                    time: Some(time),
                    ..Default::default()
                };
                if let Some(key) = key.filter(|_| n == 0) {
                    input.events.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
                }
                ctx.run_ui(input, |ui| {
                    behind = Some(ui.button("behind").id);
                    if !opened {
                        open_menu(ui, &mut st, &row, Rect::from_min_size(Pos2::new(200.0, 60.0), Vec2::splat(30.0)), true);
                        st.menu_focus = true;
                        opened = true;
                    }
                    menu(ui, &mut st, &Groups::default(), &t);
                })
                .textures_delta
                .clear();
            }
            ctx.memory(|m| m.focused()).expect("something keeps the focus")
        };
        use egui::{Key, Modifiers};
        let play = press(None, Modifiers::NONE);
        let remove = press(Some(Key::ArrowUp), Modifiers::NONE);
        assert_ne!(remove, play, "up from the first line goes to the last");
        assert_eq!(press(Some(Key::ArrowDown), Modifiers::NONE), play, "and down from the last to the first");
        assert_eq!(press(Some(Key::Tab), Modifiers::SHIFT), remove);
        assert_eq!(press(Some(Key::Tab), Modifiers::NONE), play);
        assert_eq!(press(Some(Key::ArrowLeft), Modifiers::NONE), play);
        let save = press(Some(Key::ArrowDown), Modifiers::NONE);
        let rename = press(Some(Key::ArrowDown), Modifiers::NONE);
        assert_eq!(press(Some(Key::ArrowDown), Modifiers::NONE), remove);
        let behind = behind.unwrap();
        assert!([play, save, rename, remove].iter().all(|id| *id != behind));
    }

    #[test]
    fn a_row_the_keyboard_reaches_scrolls_into_view() {
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        let t = Tokens::of(theme::Look::Night);
        let prefs = Prefs::default();
        let row = |i: usize| Row {
            key: format!("session:{i}"), title: format!("Row {i}"), meta: String::new(), progress: None, now: false,
            kind: RowKind::Session,
        };
        let g = Groups { cont: (0..20).map(row).collect(), ..Default::default() };
        let mut st = ShelfState::default();
        let mut time = 0.0;
        let mut shown_at = |focus: Id| {
            for n in 0..30 {
                time += 0.1;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(280.0, 400.0))),
                    time: Some(time),
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| {
                    if n == 1 {
                        ui.memory_mut(|m| m.request_focus(focus));
                    }
                    show(ui, &mut st, &g, false, &t, &prefs);
                })
                .textures_delta
                .clear();
            }
            ctx.read_response(focus).expect("the row is drawn").rect
        };
        let last = shown_at(row_id("session:19"));
        assert!(last.bottom() <= 400.0, "the last row is in view: {last:?}");
        let top = shown_at(row_id("session:0").with("remove"));
        assert!(top.top() >= 50.0, "back up to the first row, below New: {top:?}");
        let clear = shown_at(Id::unique("ear_shelf_clear"));
        assert!(clear.top() >= 50.0, "and Clear with it: {clear:?}");
    }

    #[test]
    fn the_shelf_glides_to_a_row_only_in_full_motion() {
        use crate::prefs::Motion;
        let t = Tokens::of(theme::Look::Night);
        let row = |i: usize| Row {
            key: format!("session:{i}"), title: format!("Row {i}"), meta: String::new(), progress: None, now: false,
            kind: RowKind::Session,
        };
        let g = Groups { cont: (0..20).map(row).collect(), ..Default::default() };
        let last = row_id("session:19");
        for motion in [Motion::Full, Motion::Reduced, Motion::Off] {
            let ctx = egui::Context::default();
            theme::install_fonts(&ctx);
            let prefs = Prefs { motion, ..Prefs::default() };
            let mut st = ShelfState::default();
            // Where the last row is drawn in each frame; the keyboard
            // reaches it in frame 2.
            let tops: Vec<f32> = (0..60)
                .map(|n| {
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(280.0, 400.0))),
                        time: Some(n as f64 / 60.0),
                        ..Default::default()
                    };
                    ctx.run_ui(input, |ui| {
                        if n == 2 {
                            ui.memory_mut(|m| m.request_focus(last));
                        }
                        show(ui, &mut st, &g, false, &t, &prefs);
                    })
                    .textures_delta
                    .clear();
                    ctx.read_response(last).map_or(f32::INFINITY, |r| r.rect.top())
                })
                .collect();
            assert!(tops[59] < 400.0, "{motion:?}: the row came into view");
            let between = tops.iter().any(|y| *y != tops[2] && *y != tops[59]);
            assert_eq!(between, motion.scrolls(), "{motion:?}: {tops:?}");
        }
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(fmt_dur(20.0), "under a minute");
        assert_eq!(fmt_dur(89.0), "1 min");
        assert_eq!(fmt_dur(180.0), "3 min");
        assert_eq!(fmt_dur(3600.0), "1 h");
        assert_eq!(fmt_dur(6720.0), "1 h 52 min");
        assert_eq!(shelf_meta(Some(6720.0), None), "1 h 52 min");
        assert_eq!(shelf_meta(Some(25860.0), Some(3060.0)), "51 min in, 6 h 20 min left");
        assert_eq!(shelf_meta(None, Some(3060.0)), "51 min in");
        assert_eq!(shelf_meta(None, None), "");
    }

    #[test]
    fn groups_sort_stably_and_put_the_loaded_item_first() {
        let w = world();
        let g = groups(&w, &Gone::default());
        assert_eq!(g.getting_ready.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["render:r"]);
        assert_eq!(g.getting_ready[0].meta, "12 of 40 paragraphs");
        assert_eq!(g.cont.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
            ["shelf:b", "session:s1", "shelf:c", "session:s2", "shelf:d", "shelf:e"],
            "loaded first, then newest saved; the three with no timestamp fall back to title order");
        assert!(g.cont[0].now && g.cont[1..].iter().all(|r| !r.now));
        assert_eq!(g.cont[1].meta, "¶ 3 of 10");
        assert_eq!(g.shelf.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["shelf:a"]);
        assert_eq!(groups(&w, &Gone::default()), g, "same world, same order");

        let trashed = Gone { trashed: vec!["shelf:c".into()], ..Gone::default() };
        let g = groups(&w, &trashed);
        assert!(g.cont.iter().chain(&g.shelf).all(|r| r.key != "shelf:c"));
    }

    #[test]
    fn what_left_continue_is_not_shown_there_again_unless_saved_since() {
        let w = world();
        let left = |keys: &[(&str, u64)]| Gone {
            trashed: Vec::new(),
            left: keys.iter().map(|(k, at)| (k.to_string(), *at)).collect(),
        };
        let g = groups(&w, &left(&[("session:s1", 200), ("shelf:c", 150)]));
        assert!(g.cont.iter().all(|r| r.key != "session:s1" && r.key != "shelf:c"));
        let c = g.shelf.iter().find(|r| r.key == "shelf:c").expect("the shelf item is back on the shelf");
        assert_eq!((c.meta.as_str(), c.progress), ("10 min", None));
        // s1 was saved again at 200, after it left at 199: that place shows.
        assert!(groups(&w, &left(&[("session:s1", 199)])).cont.iter().any(|r| r.key == "session:s1"));
        // A loaded shelf item is drawn as loaded for as long as it is.
        assert_eq!(groups(&w, &left(&[("shelf:b", 999)])).cont[0].key, "shelf:b");
    }

    #[test]
    fn clear_is_offered_for_two_rows_or_more_besides_the_loaded_one() {
        let w = world();
        let rows = groups(&w, &Gone::default()).cont;
        assert!(rows[0].now);
        assert!(!clear_offered(&rows[..1]) && !clear_offered(&rows[..2]));
        assert!(clear_offered(&rows[..3]) && clear_offered(&rows[1..3]));
    }

    #[test]
    fn the_second_click_of_a_double_click_does_not_reach_a_row_that_moved_up() {
        let keys = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (three, two) = (keys(&["a", "b", "c"]), keys(&["b", "c"]));
        let mut st = ShelfState::default();
        assert!(click_counts(&mut st, false, &three), "the first click removes a");
        assert!(!click_counts(&mut st, true, &two), "the second landed on b");
        assert!(click_counts(&mut st, false, &two), "a click of its own counts");
        let mut st = ShelfState::default();
        assert!(click_counts(&mut st, false, &three));
        assert!(click_counts(&mut st, true, &three), "nothing moved: it was meant for this row");
    }

    #[test]
    fn a_row_removed_by_key_hands_the_focus_to_the_one_that_takes_its_place() {
        let before = groups(&world(), &Gone::default());
        let (first, last) = (before.cont[1].key.clone(), before.cont.last().unwrap().key.clone());
        let n = before.cont.len();
        assert_eq!(neighbour(&before.cont, &first), Some(before.cont[2].key.as_str()));
        assert_eq!(neighbour(&before.cont, &last), Some(before.cont[n - 2].key.as_str()));
        assert_eq!(neighbour(&before.cont[..1], &before.cont[0].key), None);

        let x = Id::unique("x");
        let mut after = before.clone();
        after.cont.remove(1);
        let mut st = ShelfState::default();
        st.removed_by_key(&first, &before.cont, x);
        assert_eq!(st.refocus_due(&before, Some(x)), None, "not before the row has gone");
        assert_eq!(st.refocus_due(&after, None), Some(before.cont[2].key.clone()));
        assert_eq!(st.refocus_due(&after, None), None, "once");
        // The person moved on before it went.
        st.removed_by_key(&first, &before.cont, x);
        assert_eq!(st.refocus_due(&before, Some(Id::unique("elsewhere"))), None);
        assert_eq!(st.refocus_due(&after, None), None);
    }

    #[test]
    fn a_shelf_item_under_continue_says_what_its_menu_removes_it_from() {
        assert_eq!(remove_label(&RowKind::Shelf, true), "Remove from shelf");
        assert_eq!(remove_label(&RowKind::Shelf, false), "Remove");
        assert_eq!(remove_label(&RowKind::Session, true), "Remove");
    }

    #[test]
    fn a_failed_render_says_so_and_why() {
        let mut w = world();
        w.lib.rendering = vec![
            RenderJob { slug: "x".into(), title: "x".into(), done: 3, total: 9, stalled: true, error: Some("kokoro died".into()) },
            RenderJob { slug: "y".into(), title: "y".into(), done: 0, total: 0, stalled: true, error: None },
        ];
        let g = groups(&w, &Gone::default());
        assert_eq!(g.getting_ready[0].meta, "Stopped part way.");
        assert_eq!(g.getting_ready[0].kind, RowKind::Render { failed: Some("kokoro died".into()) });
        assert_eq!(g.getting_ready[1].kind, RowKind::Render { failed: Some("It stopped without saying why.".into()) });
        assert_eq!(g.getting_ready[1].progress, None);
    }

    #[test]
    fn the_loaded_session_shows_the_live_paragraph_and_keeps_its_place() {
        let mut w = world();
        let doc = ReaderDoc {
            key: "s2".into(), title: "Alpha".into(), session: true,
            texts: (0..4).map(|i| i.to_string()).collect::<Vec<_>>().into(), times: Vec::new(),
            kinds: Vec::new(), chars: Vec::new(), durations: Vec::new(), total_secs: None, source: String::new(),
        };
        w.doc = Some(Arc::new(doc));
        w.current = Some(2);
        let g = groups(&w, &Gone::default());
        assert_eq!(g.cont[0].key, "session:s2");
        assert_eq!(g.cont[0].meta, "\u{b6} 3 of 4");
        assert_eq!(g.cont[0].progress, Some(0.75));
        assert_eq!(g.shelf.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["shelf:b", "shelf:a"]);
        // paused, the same: the row does not move
        w.phase = Phase::Paused;
        assert_eq!(groups(&w, &Gone::default()).cont[0].key, "session:s2");
        assert!(!groups(&w, &Gone::default()).now_ended);
        // heard to the end: the row keeps its place, marked as ended
        w.phase = Phase::Ended;
        let g = groups(&w, &Gone::default());
        assert!(g.now_ended && g.cont[0].key == "session:s2" && g.cont[0].now);
        assert_eq!(g.cont[0].progress, Some(1.0));
        // with the player let go, it reads as on its last paragraph
        w.current = None;
        assert_eq!(groups(&w, &Gone::default()).cont[0].meta, "\u{b6} 4 of 4");
        // an old state the player does not hold marks nothing
        w.phase = Phase::Nothing;
        assert!(groups(&w, &Gone::default()).cont.iter().all(|r| !r.now));
    }

    #[test]
    fn the_level_bars_ask_for_a_step_only_while_playing_in_full_motion_and_in_view() {
        assert_eq!(LEVEL_FRAME, Duration::from_millis(250), "four steps a second");
        assert!(bars_move(true, Motion::Full));
        assert!(!bars_move(false, Motion::Full), "paused or stopped");
        assert!(!bars_move(true, Motion::Reduced));
        assert!(!bars_move(true, Motion::Off));
        assert_eq!(level_step(true, true), Some(LEVEL_FRAME));
        assert_eq!(level_step(false, true), None);
        assert_eq!(level_step(true, false), None, "the row is scrolled out of view");
    }

    #[test]
    fn the_level_bars_stand_still_unless_moving() {
        assert_eq!(level_heights(3.7, false), level_heights(9.1, false));
        assert_ne!(level_heights(0.0, true), level_heights(0.4, true));
        assert!(level_heights(0.0, true).iter().all(|h| (0.3..=1.0).contains(h)));
    }

    #[test]
    fn row_colours_are_readable() {
        use crate::theme::{contrast, Look};
        for look in [Look::Night, Look::Paper] {
            let t = Tokens::of(look);
            let now = t.accent_soft;
            let at_least = |a, b, min: f32, what: &str| {
                let c = contrast(a, b);
                assert!(c >= min, "{look:?} {what}: {c:.2} < {min}");
            };
            at_least(t.text, now, 4.5, "title on the loaded row");
            at_least(meta_color(&t, false), now, 4.5, "meta on the loaded row");
            at_least(meta_color(&t, false), t.raised, 4.5, "meta on a hovered row");
            at_least(meta_color(&t, true), t.panel, 4.5, "meta on the panel");
            at_least(t.accent, now, 3.0, "marker and bars on the loaded row");
            at_least(t.danger, t.panel, 4.5, "a failed render's words");
            at_least(t.text2, t.panel, 4.5, "a failed render's reason");
            at_least(t.edge, t.panel, 3.0, "button outline");
            at_least(t.text, t.raised, 4.5, "menu words");
        }
    }
}
