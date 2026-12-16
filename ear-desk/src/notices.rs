//! Short notices just above the player: information fades, errors stay
//! until closed and say in plain words what happened and what to do.

use crate::icons;
use crate::prefs::Prefs;
use crate::theme::{Tokens, BOLD};
use eframe::egui::{
    self, CornerRadius, CursorIcon, FontFamily, FontId, Galley, Id, Order, Painter, Pos2,
    Rect, Role, Sense, Stroke, StrokeKind, Vec2, WidgetInfo,
};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone {
    Info,
    Error,
}

#[derive(Clone, PartialEq, Debug)]
pub enum NoticeAction {
    Undo,
    TryAgain,
    CopyCommand(String),
    OpenFile,
    DownloadVoices,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Notice {
    pub tone: Tone,
    pub text: String,
    /// The raw words behind the notice, shown on hover under "Details".
    pub detail: Option<String>,
    pub action: Option<NoticeAction>,
    /// Seconds the notice shows for; `None` stays until closed.
    pub secs: Option<f32>,
}

impl Notice {
    /// Information that fades after 5 seconds.
    pub fn info(text: impl Into<String>) -> Notice {
        Notice { tone: Tone::Info, text: text.into(), detail: None, action: None, secs: Some(5.0) }
    }

    /// Information with an Undo button, showing for 8 seconds.
    pub fn with_undo(text: impl Into<String>) -> Notice {
        Notice { action: Some(NoticeAction::Undo), secs: Some(8.0), ..Notice::info(text) }
    }

    /// Information about work under way: it stays until the desk retires it
    /// when the work ends.
    pub fn working(text: impl Into<String>) -> Notice {
        Notice { secs: None, ..Notice::info(text) }
    }

    /// An error, showing until closed.
    pub fn error(text: impl Into<String>) -> Notice {
        Notice { tone: Tone::Error, text: text.into(), detail: None, action: None, secs: None }
    }
}

/// The one wording for missing voices, wherever it is found missing, so
/// two notices never queue for one cause.
pub const VOICES_NEEDED: &str = "ear needs its voices before it can talk.";

pub fn action_label(a: &NoticeAction) -> &'static str {
    match a {
        NoticeAction::Undo => "Undo",
        NoticeAction::TryAgain => "Try again",
        NoticeAction::CopyCommand(_) => "Copy command",
        NoticeAction::OpenFile => "Open a file\u{2026}",
        NoticeAction::DownloadVoices => "Download voices",
    }
}

/// Plain words, and a next step where there is one, for an engine error.
/// Matches `raw` case-insensitively; the first rule that matches wins.
pub fn plain_error(raw: &str, subject: Option<&str>) -> Notice {
    plain_error_at(raw, subject, None)
}

/// Like [`plain_error`], where the caller also has the full path or link
/// the subject names. Before matching, the path and the subject are taken
/// out of the text, so words inside a file name or link cannot pick the
/// rule. Details keep the raw text as it was.
pub fn plain_error_at(raw: &str, subject: Option<&str>, path: Option<&str>) -> Notice {
    let mut low = raw.to_lowercase();
    for name in [path, subject].into_iter().flatten() {
        low = without_name(&low, &name.to_lowercase());
    }
    let has = |needles: &[&str]| needles.iter().any(|n| low.contains(n));
    let copy = |cmd: &str| Some(NoticeAction::CopyCommand(cmd.to_string()));
    // "reading " names the file the caller tried to open, except where it
    // names the player, the voice helper, the clipboard or standard input.
    let file_read = subject.filter(|_| {
        has(&["reading "]) && !has(&["reading mpv", "reading kokoro", "reading x11", "reading stdin"])
    });
    let (text, action) = if has(&["no tts engine", "kokoro venv"]) {
        (VOICES_NEEDED.to_string(), Some(NoticeAction::DownloadVoices))
    } else if has(&["mpv not found"]) {
        ("ear needs mpv to play sound. Install it with: sudo pacman -S mpv".into(), copy("sudo pacman -S mpv"))
    } else if has(&["pdftotext not found"]) {
        (
            "ear needs poppler to open PDFs. Install it with: sudo pacman -S poppler".into(),
            copy("sudo pacman -S poppler"),
        )
    } else if has(&["ffmpeg not found"]) {
        (
            "ear needs ffmpeg to save to the shelf. Install it with: sudo pacman -S ffmpeg".into(),
            copy("sudo pacman -S ffmpeg"),
        )
    } else if has(&["pdftotext failed"]) {
        ("Couldn't read that PDF. It may be damaged or locked.".into(), None)
    } else if has(&["almost no readable text", "readability extraction failed"]) {
        ("Couldn't find the article on that page. Copy the text and paste it here instead.".into(), None)
    } else if has(&["fetching", "reading response body"]) {
        ("Couldn't reach that page. Check the link or your connection.".into(), Some(NoticeAction::TryAgain))
    } else if has(&["parsing url"]) {
        ("That link doesn't look right. Check it and try again.".into(), None)
    } else if has(&["nothing to speak"]) {
        ("There was no text in that to read.".into(), None)
    } else if let Some(s) = file_read {
        (format!("Couldn't open {s}. Check the name, or use Open a file."), Some(NoticeAction::OpenFile))
    } else if has(&["piper not found"]) {
        ("The quick voice isn't installed.".into(), None)
    } else if has(&["ffmpeg concat failed"]) {
        ("Couldn't save that to the shelf. Try again.".into(), Some(NoticeAction::TryAgain))
    } else if has(&["no resume point", "nothing to resume", "session is not active", "no render marker", "manifest"]) {
        ("That item isn't available any more.".into(), None)
    } else if has(&["kokoro", "piper"]) {
        ("The voice stopped unexpectedly. Try again.".into(), Some(NoticeAction::TryAgain))
    } else if has(&["mpv", "nothing playing"]) {
        ("The player had a problem. Try pressing play again.".into(), None)
    } else if has(&["seek to", "out of range", "chunk audio missing"]) {
        ("Couldn't jump there. The audio may still be getting ready.".into(), None)
    } else if has(&["no shelf item"]) {
        ("That item isn't on the shelf any more.".into(), None)
    } else if has(&["clipboard", "x11 selection"]) {
        ("Couldn't read the clipboard. Copy the text again and retry.".into(), None)
    } else {
        ("Something went wrong.".into(), None)
    };
    Notice { detail: Some(raw.to_string()), action, ..Notice::error(text) }
}

/// `text` without each whole occurrence of `name`: one with no letter or
/// digit right before or after it, so a short name leaves words intact.
fn without_name(text: &str, name: &str) -> String {
    if name.is_empty() {
        return text.to_string();
    }
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(name) {
        let end = i + name.len();
        let whole = !word(rest[..i].chars().next_back()) && !word(rest[end..].chars().next());
        out.push_str(&rest[..i]);
        if !whole {
            out.push_str(name);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Points between the notice and the top of its anchor.
const ABOVE: f32 = 14.0;
/// How far a notice rises as it fades in.
const RISE: f32 = 12.0;
const PAD_X: f32 = 16.0;
const PAD_Y: f32 = 6.0;
const GAP: f32 = 12.0;
/// Height of the buttons, and the least height of the text row.
const ROW: f32 = 36.0;
const ICON: f32 = 18.0;
const CLOSE_ICON: f32 = 14.0;
/// Space either side of an action's word.
const ACTION_PAD: f32 = 10.0;
const MAX_W: f32 = 760.0;
const RADIUS: u8 = 10;
const FONT_PT: f32 = 15.0;

/// Names one pushed notice, so the desk can take it away again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NoticeId(u64);

/// A notice and the job its Try again runs, if it has one.
struct Entry<J> {
    id: NoticeId,
    notice: Notice,
    job: Option<J>,
}

/// The notices waiting to be seen, one shown at a time. `J` is the job a
/// notice's Try again runs; it travels with its notice.
pub struct Notices<J = ()> {
    /// The notice showing and how long it has shown, in seconds.
    shown: Option<(Entry<J>, f32)>,
    queue: VecDeque<Entry<J>>,
    /// Undo notices that went before their time; the next tick reports them.
    gone: Vec<Notice>,
    /// The notice last drawn, kept while it fades out.
    drawn: Option<Notice>,
    /// The job of the notice whose action was pressed last.
    acted: Option<J>,
    /// The id the next pushed notice gets.
    next_id: u64,
}

impl<J> Default for Notices<J> {
    fn default() -> Self {
        Notices {
            shown: None,
            queue: VecDeque::new(),
            gone: Vec::new(),
            drawn: None,
            acted: None,
            next_id: 0,
        }
    }
}

impl<J> Notices<J> {
    /// Pushes a notice. The id names it for `retire`; a duplicate of the
    /// notice showing or last queued is not pushed and gets that one's id.
    pub fn push(&mut self, n: Notice) -> NoticeId {
        self.push_entry(n, None)
    }

    /// Pushes a notice with the job its Try again runs.
    pub fn push_with(&mut self, n: Notice, job: J) -> NoticeId {
        self.push_entry(n, Some(job))
    }

    fn push_entry(&mut self, notice: Notice, job: Option<J>) -> NoticeId {
        let same = |o: &Entry<J>| o.notice.tone == notice.tone && o.notice.text == notice.text;
        if let Some((s, _)) = self.shown.as_ref().filter(|(s, _)| same(s)) {
            return s.id;
        }
        if let Some(q) = self.queue.back().filter(|q| same(q)) {
            return q.id;
        }
        let id = NoticeId(self.next_id);
        self.next_id += 1;
        let e = Entry { id, notice, job };
        match &self.shown {
            None => self.shown = Some((e, 0.0)),
            // An Undo is never pushed aside: what comes now waits its turn.
            // It goes only when it expires, is acted on or is retired.
            Some((cur, _)) if cur.notice.action == Some(NoticeAction::Undo) => self.queue.push_back(e),
            // Nor is it hidden behind an error: it shows now, and the error
            // goes back to the head of the queue, to show again after it.
            Some((cur, _)) if cur.notice.tone == Tone::Error && e.notice.action == Some(NoticeAction::Undo) => {
                if let Some((err, _)) = self.shown.replace((e, 0.0)) {
                    self.queue.push_front(err);
                }
            }
            Some((cur, _)) if cur.notice.tone == Tone::Error => {
                // Plain information would be stale once the error is closed.
                if e.notice.tone == Tone::Error || e.notice.action.is_some() {
                    self.queue.push_back(e);
                }
            }
            Some(_) => {
                if let Some((old, _)) = self.shown.replace((e, 0.0)) {
                    self.went_early(old.notice);
                }
            }
        }
        id
    }

    /// Takes away the notice `id`, showing or waiting, once what it spoke
    /// about is over. The next one in line shows. Nothing if it is gone.
    pub fn retire(&mut self, id: NoticeId) {
        self.queue.retain(|e| e.id != id);
        if self.shown.as_ref().is_some_and(|(e, _)| e.id == id) {
            self.dismiss();
        }
    }

    /// Whether the notice `id` is showing or waiting to show.
    pub fn contains(&self, id: NoticeId) -> bool {
        self.shown.as_ref().is_some_and(|(e, _)| e.id == id) || self.queue.iter().any(|e| e.id == id)
    }

    #[cfg(test)]
    pub fn current(&self) -> Option<&Notice> {
        self.shown.as_ref().map(|(e, _)| &e.notice)
    }

    /// Closes the notice showing, with its job, and shows the next one.
    pub fn dismiss(&mut self) {
        if let Some((old, _)) = self.shown.take() {
            self.went_early(old.notice);
        }
        self.next();
    }

    /// What pressing the showing notice's action does: closes it and
    /// returns its action with its own job. An Undo pressed is not an expiry.
    pub fn take_action(&mut self) -> Option<(NoticeAction, Option<J>)> {
        self.shown.as_ref()?.0.notice.action.as_ref()?;
        let (e, _) = self.shown.take()?;
        self.next();
        e.notice.action.map(|a| (a, e.job))
    }

    /// The job of the notice whose action `show` returned last.
    pub fn acted_job(&mut self) -> Option<J> {
        self.acted.take()
    }

    /// Ages the notice showing by `dt` seconds. Returns the notices that
    /// expired on this tick, including Undo notices replaced since the last.
    pub fn tick(&mut self, dt: f32) -> Vec<Notice> {
        let mut out = std::mem::take(&mut self.gone);
        let due = match &mut self.shown {
            Some((e, age)) => match e.notice.secs {
                Some(secs) => {
                    *age += dt;
                    *age >= secs
                }
                None => false,
            },
            None => false,
        };
        if due {
            out.extend(self.shown.take().map(|(e, _)| e.notice));
            self.next();
        }
        out
    }

    fn next(&mut self) {
        self.shown = self.queue.pop_front().map(|e| (e, 0.0));
    }

    /// An Undo notice closed before its time still counts as expired.
    fn went_early(&mut self, n: Notice) {
        if n.action == Some(NoticeAction::Undo) {
            self.gone.push(n);
        }
    }

    /// Draws the notice showing, centred just above `anchor`. Returns the
    /// action pressed, if any; pressing it closes the notice.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        anchor: Rect,
        t: &Tokens,
        prefs: &Prefs,
    ) -> Option<NoticeAction> {
        let id = Id::unique("ear_notice");
        let live = self.shown.is_some();
        let fade_out = prefs.motion.dur(0.12);
        if let Some((e, age)) = &self.shown {
            if self.drawn.as_ref() != Some(&e.notice) {
                self.drawn = Some(e.notice.clone());
            }
            // An idle desk draws no frames: wake it once when the notice is
            // due to go. The fade out then repaints by itself as it animates.
            if let Some(secs) = e.notice.secs {
                let left = (secs - age).max(0.0) + 0.02;
                ctx.request_repaint_after(Duration::from_secs_f32(left));
            }
        }
        let fade = if live { prefs.motion.dur(0.18) } else { fade_out };
        let alpha = ctx.animate_bool_with_time(id.with("fade"), live, fade);
        if alpha <= 0.0 {
            self.drawn = None;
            return None;
        }
        let notice = self.drawn.clone()?;
        let click = draw(ctx, id, &notice, anchor, alpha, live, t);
        match click {
            Some(Click::Action) => {
                let (action, job) = self.take_action()?;
                self.acted = job;
                Some(action)
            }
            Some(Click::Close) => {
                self.dismiss();
                None
            }
            None => None,
        }
    }
}

enum Click {
    Action,
    Close,
}

fn draw(
    ctx: &egui::Context,
    id: Id,
    n: &Notice,
    anchor: Rect,
    alpha: f32,
    live: bool,
    t: &Tokens,
) -> Option<Click> {
    let error = n.tone == Tone::Error;
    let font = FontId::new(FONT_PT, FontFamily::Proportional);
    let bold = FontId::new(FONT_PT, FontFamily::Name(BOLD.into()));
    let text_color = if error { t.danger } else { t.text };
    let action = n.action.as_ref().map(|a| {
        ctx.fonts_mut(|f| f.layout_no_wrap(action_label(a).to_string(), bold.clone(), t.accent))
    });
    let action_w = action.as_ref().map(|g| g.size().x + 2.0 * ACTION_PAD);
    let icon_part = if error { ICON + GAP } else { 0.0 };
    let close_part = if error { GAP + ROW } else { 0.0 };
    let fit = fit_notice(anchor.width(), 2.0 * PAD_X + icon_part + close_part, action_w);
    let galley: Arc<Galley> =
        ctx.fonts_mut(|f| f.layout(n.text.clone(), font.clone(), text_color, fit.wrap));
    let line_h = galley.size().y.max(ROW);
    let size = if fit.stacked {
        Vec2::new(
            (fit.fixed + galley.size().x).max(2.0 * PAD_X + action_w.unwrap_or(0.0)).ceil(),
            (line_h + ROW + 2.0 * PAD_Y).ceil(),
        )
    } else {
        Vec2::new((fit.fixed + galley.size().x).ceil(), (line_h + 2.0 * PAD_Y).ceil())
    };
    let rise = (1.0 - alpha) * RISE;
    let pos = Pos2::new(
        (anchor.center().x - size.x / 2.0).round(),
        (anchor.top() - ABOVE - size.y + rise).round(),
    );

    egui::Area::new(id)
        .order(Order::Foreground)
        .fixed_pos(pos)
        .fade_in(false)
        .interactable(live)
        .show(ctx, |ui| {
            ui.multiply_opacity(alpha);
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            let painter = ui.painter();
            let radius = CornerRadius::same(RADIUS);
            painter.rect_filled(rect, radius, t.raised);
            painter.rect_stroke(rect, radius, Stroke::new(1.0, t.edge), StrokeKind::Inside);

            // The words' line; a stacked notice has its action on a line below.
            let cy = rect.top() + PAD_Y + line_h / 2.0;
            let mut x = rect.left() + PAD_X;
            if error {
                let r = Rect::from_center_size(Pos2::new(x + ICON / 2.0, cy), Vec2::splat(ICON));
                icons::warning(painter, r, t.danger);
                x += ICON + GAP;
            }
            let text_rect = Rect::from_min_size(Pos2::new(x, cy - galley.size().y / 2.0), galley.size());
            painter.galley(text_rect.min, galley.clone(), text_color);
            if let Some(raw) = &n.detail {
                let resp = ui.interact(text_rect, id.with("text"), Sense::hover());
                resp.on_hover_ui(|ui| {
                    ui.set_max_width(480.0);
                    ui.label(egui::RichText::new("Details").font(bold.clone()).color(t.text));
                    ui.label(egui::RichText::new(raw).color(t.text2));
                });
            }
            x = text_rect.right() + GAP;

            let mut click = None;
            if let (Some(g), Some(w)) = (action, action_w) {
                let r = if fit.stacked {
                    Rect::from_min_size(Pos2::new(rect.right() - PAD_X - w, rect.bottom() - PAD_Y - ROW), Vec2::new(w, ROW))
                } else {
                    Rect::from_min_size(Pos2::new(x, cy - ROW / 2.0), Vec2::new(w, ROW))
                };
                let label = n.action.as_ref().map_or("", action_label);
                if text_button(ui, r, id.with("action"), g, label, live, t) {
                    click = Some(Click::Action);
                }
            }
            if error {
                let r = Rect::from_min_size(Pos2::new(rect.right() - PAD_X - ROW, cy - ROW / 2.0), Vec2::splat(ROW));
                if close_button(ui, r, id.with("close"), live, t) {
                    click = Some(Click::Close);
                }
            }
            click
        })
        .inner
}

/// How a notice fits above an anchor `anchor_w` points wide.
#[derive(Clone, Copy, PartialEq, Debug)]
struct NoticeFit {
    /// The action goes on a line of its own under the words.
    stacked: bool,
    /// The width the words wrap at.
    wrap: f32,
    /// The width of the words' line apart from the words.
    fixed: f32,
    /// The widest the notice may be.
    max_w: f32,
}

/// Fewest points the words get beside the action before the action moves
/// to a line of its own.
const MIN_TEXT_W: f32 = 120.0;

/// Lays out a notice whose words' line has `line_fixed` points of padding,
/// icon and close mark, and whose action, if any, is `action_w` wide. When
/// the action would leave the words too little room, it goes below them, so
/// the notice never grows wider than the window.
fn fit_notice(anchor_w: f32, line_fixed: f32, action_w: Option<f32>) -> NoticeFit {
    let max_w = (anchor_w - 32.0).clamp(240.0, MAX_W).min(anchor_w);
    let beside = line_fixed + action_w.map_or(0.0, |w| GAP + w);
    if action_w.is_none() || max_w - beside >= MIN_TEXT_W {
        return NoticeFit { stacked: false, wrap: (max_w - beside).max(MIN_TEXT_W), fixed: beside, max_w };
    }
    NoticeFit { stacked: true, wrap: (max_w - line_fixed).max(40.0), fixed: line_fixed, max_w }
}

/// The action: its word in the accent, a fill when hovered.
fn text_button(
    ui: &mut egui::Ui,
    rect: Rect,
    id: Id,
    galley: Arc<Galley>,
    label: &str,
    live: bool,
    t: &Tokens,
) -> bool {
    let resp = ui.interact(rect, id, if live { Sense::click() } else { Sense::hover() });
    let painter = ui.painter();
    let radius = CornerRadius::same(8);
    if live && resp.hovered() {
        painter.rect_filled(rect, radius, t.panel);
    }
    painter.galley(rect.center() - galley.size() / 2.0, galley, t.accent);
    focus_ring(painter, &resp, rect, t);
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, live, label));
    live && resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// The close mark of an error.
fn close_button(ui: &mut egui::Ui, rect: Rect, id: Id, live: bool, t: &Tokens) -> bool {
    let resp = ui.interact(rect, id, if live { Sense::click() } else { Sense::hover() });
    let painter = ui.painter();
    let hot = live && resp.hovered();
    if hot {
        painter.rect_filled(rect, CornerRadius::same(8), t.panel);
    }
    let icon = Rect::from_center_size(rect.center(), Vec2::splat(CLOSE_ICON));
    icons::close(painter, icon, if hot { t.text } else { t.text2 });
    focus_ring(painter, &resp, rect, t);
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, live, "Close"));
    live && resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Close").clicked()
}

fn focus_ring(painter: &Painter, resp: &egui::Response, rect: Rect, t: &Tokens) {
    if resp.has_focus() {
        painter.rect_stroke(rect, CornerRadius::same(8), Stroke::new(2.0, t.accent), StrokeKind::Outside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_words_for_known_errors() {
        let e = plain_error("mpv not found: install with pacman", None);
        assert_eq!(e.tone, Tone::Error);
        assert!(e.text.starts_with("ear needs mpv to play sound."));
        assert_eq!(e.action, Some(NoticeAction::CopyCommand("sudo pacman -S mpv".into())));
        assert_eq!(e.detail.as_deref(), Some("mpv not found: install with pacman"));

        assert_eq!(plain_error("nothing to speak", None).text, "There was no text in that to read.");
        assert_eq!(plain_error("reading /home/x/a.pdf: No such file", Some("a.pdf")).text,
                   "Couldn't open a.pdf. Check the name, or use Open a file.");
        assert_eq!(plain_error("fetching https://x.y: timeout", None).action, Some(NoticeAction::TryAgain));
        assert_eq!(plain_error("no TTS engine available, run: ear-cli setup (and install piper)", None).action,
                   Some(NoticeAction::DownloadVoices));
        // One wording for the one cause, as the desk says it elsewhere.
        assert_eq!(plain_error("kokoro venv missing at /x", None).text, VOICES_NEEDED);
        assert_eq!(plain_error("mpv error: property unavailable", None).text,
                   "The player had a problem. Try pressing play again.");
        let u = plain_error("the moon fell over", None);
        assert_eq!(u.text, "Something went wrong.");
        assert_eq!(u.detail.as_deref(), Some("the moon fell over"));
    }

    #[test]
    fn info_fades_error_stays_and_queues() {
        let mut n: Notices = Notices::default();
        n.push(Notice::info("one"));
        n.push(Notice::info("two"));
        assert_eq!(n.current().unwrap().text, "two", "a newer info replaces an info");
        assert!(n.tick(4.0).is_empty());
        assert_eq!(n.tick(1.5).len(), 1, "gone after 5 seconds");
        assert!(n.current().is_none());

        n.push(Notice::error("bad"));
        n.push(Notice::error("worse"));
        n.tick(60.0);
        assert_eq!(n.current().unwrap().text, "bad", "errors do not expire");
        n.dismiss();
        assert_eq!(n.current().unwrap().text, "worse", "and wait their turn");
    }

    #[test]
    fn a_notice_is_contained_until_it_goes() {
        let mut n: Notices = Notices::default();
        let u = n.push(Notice::with_undo("Removed A."));
        assert!(n.contains(u));
        let e = n.push(Notice::error("bad"));
        assert!(n.contains(u) && n.contains(e), "the error waits behind the Undo");
        n.retire(u);
        let u = n.push(Notice::with_undo("Removed B."));
        assert_eq!(n.current().unwrap().text, "Removed B.", "in front of the error");
        assert!(n.contains(u) && n.contains(e), "the error waits again");
        n.tick(8.5);
        assert!(!n.contains(u), "expired");
        assert!(n.contains(e));
    }

    #[test]
    fn a_retired_undo_counts_as_expired() {
        let mut n: Notices = Notices::default();
        let u = n.push(Notice::with_undo("Removed A."));
        n.retire(u);
        let gone = n.tick(0.0);
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].action, Some(NoticeAction::Undo));
        assert!(n.current().is_none());
    }

    #[test]
    fn an_undo_is_never_pushed_aside() {
        let mut n: Notices = Notices::default();
        let u = n.push(Notice::with_undo("Removed A."));
        n.push(Notice::info("Saving B to your shelf."));
        n.push(Notice::error("bad"));
        assert!(n.tick(1.0).is_empty());
        assert_eq!(n.current().unwrap().text, "Removed A.", "still showing");
        assert!(n.contains(u));
        assert_eq!(n.take_action(), Some((NoticeAction::Undo, None)), "and still undoes");
        assert_eq!(n.current().unwrap().text, "Saving B to your shelf.", "the rest show in turn");
        n.tick(5.5);
        assert_eq!(n.current().unwrap().text, "bad");

        // an Undo pushed while an error shows goes in front of it, and
        // leaves by its own expiry
        let u = n.push(Notice::with_undo("Removed C."));
        assert_eq!(n.current().unwrap().text, "Removed C.");
        n.push(Notice::error("worse"));
        assert_eq!(n.current().unwrap().text, "Removed C.");
        let gone = n.tick(8.5);
        assert_eq!(gone.len(), 1, "it went by its own expiry");
        assert!(!n.contains(u));
        assert_eq!(n.current().unwrap().text, "bad", "then the error it went in front of");
        n.dismiss();
        assert_eq!(n.current().unwrap().text, "worse");
    }

    #[test]
    fn reading_the_player_or_the_clipboard_is_not_a_missing_file() {
        assert_eq!(plain_error("reading X11 selection: no owner", None).text,
                   "Couldn't read the clipboard. Copy the text again and retry.");
        assert_eq!(plain_error("reading mpv reply: broken pipe", None).text,
                   "The player had a problem. Try pressing play again.");
        assert_eq!(plain_error("reading /tmp/gone.txt: No such file", None).text, "Something went wrong.");
        assert_eq!(plain_error("kokoro synth failed: oom", None).action, Some(NoticeAction::TryAgain));
    }

    #[test]
    fn names_cannot_pick_the_row_and_reading_needs_a_subject() {
        let e = plain_error_at("reading /x/fetching-notes.txt: No such file", Some("fetching-notes.txt"),
                               Some("/x/fetching-notes.txt"));
        assert_eq!(e.text, "Couldn't open fetching-notes.txt. Check the name, or use Open a file.");
        assert_eq!(e.detail.as_deref(), Some("reading /x/fetching-notes.txt: No such file"));
        let e = plain_error("reading /x/fetching-notes.txt: No such file", Some("fetching-notes.txt"));
        assert_eq!(e.action, Some(NoticeAction::OpenFile));
        // a short name takes nothing out of the words around it
        assert_eq!(plain_error("reading /x/a: No such file", Some("a")).text,
                   "Couldn't open a. Check the name, or use Open a file.");
        let gone = "That item isn't available any more.";
        assert_eq!(plain_error("reading /home/u/.local/share/ear/sessions/s1/manifest.json", None).text, gone);
    }

    #[test]
    fn rows_for_missing_items_and_installs() {
        let gone = "That item isn't available any more.";
        for raw in ["nothing to resume", "no resume point for that session", "session is not active",
                    "no render marker for 'a-b'", "parsing manifest: eof"] {
            let e = plain_error(raw, None);
            assert_eq!(e.text, gone, "{raw}");
            assert_eq!(e.action, None, "{raw}");
        }
        let p = plain_error("piper not found, install: pipx install piper-tts", None);
        assert_eq!(p.text, "The quick voice isn't installed.");
        assert_eq!(p.action, None);
        let f = plain_error("ffmpeg concat failed: exit 1", None);
        assert_eq!(f.text, "Couldn't save that to the shelf. Try again.");
        assert_eq!(f.action, Some(NoticeAction::TryAgain));
    }

    #[test]
    fn each_try_again_runs_its_own_job() {
        let mut n: Notices<u32> = Notices::default();
        let again = |t: &str| Notice { action: Some(NoticeAction::TryAgain), ..Notice::error(t) };
        n.push_with(again("A failed."), 1);
        n.push_with(again("B failed."), 2);
        assert_eq!(n.take_action(), Some((NoticeAction::TryAgain, Some(1))));
        assert_eq!(n.current().unwrap().text, "B failed.");
        assert_eq!(n.take_action(), Some((NoticeAction::TryAgain, Some(2))));
        assert!(n.current().is_none());

        // dismissing drops a notice's job with it
        n.push_with(again("A failed."), 1);
        n.push_with(again("B failed."), 2);
        n.dismiss();
        assert_eq!(n.take_action(), Some((NoticeAction::TryAgain, Some(2))));
    }

    #[test]
    fn a_working_notice_stays_until_retired() {
        let mut n: Notices = Notices::default();
        let w = n.push(Notice::working("Fetching the page\u{2026}"));
        assert!(n.tick(60.0).is_empty(), "work under way does not fade");
        assert_eq!(n.current().unwrap().text, "Fetching the page\u{2026}");
        n.retire(w);
        assert!(n.current().is_none());
        n.retire(w);
        assert!(n.current().is_none(), "retiring twice is harmless");

        // retiring one notice leaves the others alone
        let w = n.push(Notice::working("Opening a.pdf\u{2026}"));
        let e = n.push(Notice::error("bad"));
        n.retire(w);
        assert_eq!(n.current().unwrap().text, "bad");
        n.retire(e);
        assert!(n.current().is_none());
    }

    #[test]
    fn a_retired_notice_waiting_in_line_never_shows() {
        let mut n: Notices = Notices::default();
        n.push(Notice::error("first"));
        let again = Notice { action: Some(NoticeAction::TryAgain), ..Notice::working("Opening a.pdf\u{2026}") };
        let w = n.push(again);
        n.push(Notice::error("second"));
        n.retire(w);
        n.dismiss();
        assert_eq!(n.current().unwrap().text, "second", "the retired one left the queue");
    }

    #[test]
    fn a_duplicate_push_names_the_notice_already_there() {
        let mut n: Notices = Notices::default();
        let a = n.push(Notice::working("Fetching the page\u{2026}"));
        let b = n.push(Notice::working("Fetching the page\u{2026}"));
        assert_eq!(a, b);
    }

    #[test]
    fn duplicates_do_not_stack() {
        let mut n: Notices = Notices::default();
        n.push(Notice::error("bad"));
        n.push(Notice::error("bad"));
        n.push(Notice::error("worse"));
        n.push(Notice::error("worse"));
        n.dismiss();
        assert_eq!(n.current().unwrap().text, "worse");
        n.dismiss();
        assert!(n.current().is_none(), "one of each");

        n.push(Notice::info("hi"));
        n.tick(3.0);
        n.push(Notice::info("hi"));
        assert_eq!(n.tick(2.5).len(), 1, "the same info did not start over");
    }

    #[test]
    fn plain_info_behind_an_error_is_dropped_but_undo_comes_first() {
        let mut n: Notices = Notices::default();
        n.push(Notice::error("bad"));
        n.push(Notice::info("stale"));
        n.push(Notice::with_undo("Removed A."));
        // The Undo is never hidden behind an error: it shows at once, and
        // the error waits at the head of the queue.
        assert_eq!(n.current().unwrap().text, "Removed A.");
        n.tick(8.0);
        assert_eq!(n.current().unwrap().text, "bad");
        n.dismiss();
        assert!(n.current().is_none());
    }

    #[test]
    fn an_error_waiting_behind_an_undo_stays_waiting_ahead_of_older_ones() {
        let mut n: Notices = Notices::default();
        n.push(Notice::error("first"));
        n.push(Notice::error("second"));
        n.push(Notice::with_undo("Removed A."));
        assert_eq!(n.current().unwrap().text, "Removed A.");
        n.tick(8.0);
        assert_eq!(n.current().unwrap().text, "first");
        n.dismiss();
        assert_eq!(n.current().unwrap().text, "second");
    }

    #[test]
    fn a_notice_never_grows_wider_than_a_narrow_window() {
        // An error with "Download voices" at 360 points: the action goes
        // below the words, and the words wrap within the window.
        let line_fixed = 2.0 * PAD_X + ICON + GAP + GAP + ROW;
        let fit = fit_notice(360.0, line_fixed, Some(140.0));
        assert!(fit.stacked);
        assert!(fit.fixed + fit.wrap <= 360.0 - 32.0, "{fit:?}");
        assert!(2.0 * PAD_X + 140.0 <= fit.max_w);
        // A wide window keeps it on one line, as before.
        let wide = fit_notice(1100.0, line_fixed, Some(140.0));
        assert!(!wide.stacked);
        assert!(wide.fixed + wide.wrap <= MAX_W);
        // No action: nothing to move.
        assert!(!fit_notice(360.0, line_fixed, None).stacked);
    }

    #[test]
    fn notice_words_are_readable_on_the_notice() {
        use crate::theme::{contrast, Look};
        for look in [Look::Night, Look::Paper] {
            let t = Tokens::of(look);
            for (c, what) in [(t.text, "text"), (t.danger, "error"), (t.accent, "action"), (t.text2, "close")] {
                assert!(contrast(c, t.raised) >= 4.5, "{look:?} {what} on raised");
            }
            assert!(contrast(t.accent, t.panel) >= 4.5, "{look:?} hovered action");
            // The outline parts the notice from the page behind it.
            assert!(contrast(t.edge, t.page) >= 3.0, "{look:?} notice edge");
        }
    }
}
