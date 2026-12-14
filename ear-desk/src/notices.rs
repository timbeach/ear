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
    #[cfg_attr(not(test), expect(dead_code, reason = "used once removing an item can be undone"))]
    pub fn with_undo(text: impl Into<String>) -> Notice {
        Notice { action: Some(NoticeAction::Undo), secs: Some(8.0), ..Notice::info(text) }
    }

    /// An error, showing until closed.
    pub fn error(text: impl Into<String>) -> Notice {
        Notice { tone: Tone::Error, text: text.into(), detail: None, action: None, secs: None }
    }
}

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
    let low = raw.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| low.contains(n));
    let copy = |cmd: &str| Some(NoticeAction::CopyCommand(cmd.to_string()));
    // "reading " names a file the engine could not read, except where it
    // names the player, the voice helper, the clipboard or standard input.
    let file_read = has(&["reading "])
        && !has(&["reading mpv", "reading kokoro", "reading x11", "reading stdin"]);
    let (text, action) = if has(&["no tts engine", "kokoro venv"]) {
        ("ear needs its voices first.".to_string(), Some(NoticeAction::DownloadVoices))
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
    } else if file_read {
        let text = match subject {
            Some(s) => format!("Couldn't open {s}. Check the name, or use Open a file."),
            None => "Couldn't find that file.".into(),
        };
        (text, Some(NoticeAction::OpenFile))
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

/// The notices waiting to be seen, one shown at a time.
#[derive(Default)]
pub struct Notices {
    /// The notice showing and how long it has shown, in seconds.
    shown: Option<(Notice, f32)>,
    queue: VecDeque<Notice>,
    /// Undo notices that went before their time; the next tick reports them.
    gone: Vec<Notice>,
    /// The notice last drawn, kept while it fades out.
    drawn: Option<Notice>,
}

impl Notices {
    pub fn push(&mut self, n: Notice) {
        match &self.shown {
            None => self.shown = Some((n, 0.0)),
            Some((cur, _)) if cur.tone == Tone::Error => self.queue.push_back(n),
            Some(_) => {
                if let Some((old, _)) = self.shown.replace((n, 0.0)) {
                    self.went_early(old);
                }
            }
        }
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "the window reads the notice through show"))]
    pub fn current(&self) -> Option<&Notice> {
        self.shown.as_ref().map(|(n, _)| n)
    }

    /// Closes the notice showing and shows the next one.
    pub fn dismiss(&mut self) {
        if let Some((old, _)) = self.shown.take() {
            self.went_early(old);
        }
        self.next();
    }

    /// Ages the notice showing by `dt` seconds. Returns the notices that
    /// expired on this tick, including Undo notices replaced since the last.
    pub fn tick(&mut self, dt: f32) -> Vec<Notice> {
        let mut out = std::mem::take(&mut self.gone);
        let due = match &mut self.shown {
            Some((n, age)) => match n.secs {
                Some(secs) => {
                    *age += dt;
                    *age >= secs
                }
                None => false,
            },
            None => false,
        };
        if due {
            out.extend(self.shown.take().map(|(n, _)| n));
            self.next();
        }
        out
    }

    fn next(&mut self) {
        self.shown = self.queue.pop_front().map(|n| (n, 0.0));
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
        if let Some((n, age)) = &self.shown {
            if self.drawn.as_ref() != Some(n) {
                self.drawn = Some(n.clone());
            }
            // An idle desk draws no frames: wake it once when the notice is
            // due to go, and once when its fade has ended.
            if let Some(secs) = n.secs {
                let left = (secs - age).max(0.0) + 0.02;
                ctx.request_repaint_after(Duration::from_secs_f32(left));
                ctx.request_repaint_after(Duration::from_secs_f32(left + fade_out));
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
                // The action replaces closing: an Undo pressed is not an expiry.
                self.shown = None;
                self.next();
                notice.action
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
    let action_part = action_w.map_or(0.0, |w| GAP + w);
    let close_part = if error { GAP + ROW } else { 0.0 };
    let fixed = 2.0 * PAD_X + icon_part + action_part + close_part;
    let max_w = (anchor.width() - 32.0).clamp(240.0, MAX_W);
    let wrap = (max_w - fixed).max(120.0);
    let galley: Arc<Galley> =
        ctx.fonts_mut(|f| f.layout(n.text.clone(), font.clone(), text_color, wrap));
    let size = Vec2::new(
        (fixed + galley.size().x).ceil(),
        (galley.size().y.max(ROW) + 2.0 * PAD_Y).ceil(),
    );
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

            let cy = rect.center().y;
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
                let r = Rect::from_min_size(Pos2::new(x, cy - ROW / 2.0), Vec2::new(w, ROW));
                let label = n.action.as_ref().map_or("", action_label);
                if text_button(ui, r, id.with("action"), g, label, live, t) {
                    click = Some(Click::Action);
                }
                x = r.right() + GAP;
            }
            if error {
                let r = Rect::from_min_size(Pos2::new(x, cy - ROW / 2.0), Vec2::splat(ROW));
                if close_button(ui, r, id.with("close"), live, t) {
                    click = Some(Click::Close);
                }
            }
            click
        })
        .inner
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
        assert_eq!(plain_error("mpv error: property unavailable", None).text,
                   "The player had a problem. Try pressing play again.");
        let u = plain_error("the moon fell over", None);
        assert_eq!(u.text, "Something went wrong.");
        assert_eq!(u.detail.as_deref(), Some("the moon fell over"));
    }

    #[test]
    fn info_fades_error_stays_and_queues() {
        let mut n = Notices::default();
        n.push(Notice::info("one"));
        n.push(Notice::info("two"));
        assert_eq!(n.current().unwrap().text, "two", "a newer info replaces an info");
        assert!(n.tick(4.0).is_empty());
        assert_eq!(n.tick(1.5).len(), 1, "gone after 5 seconds");
        assert!(n.current().is_none());

        n.push(Notice::error("bad"));
        n.push(Notice::info("later"));
        n.tick(60.0);
        assert_eq!(n.current().unwrap().text, "bad", "errors do not expire");
        n.dismiss();
        assert_eq!(n.current().unwrap().text, "later");
    }

    #[test]
    fn a_replaced_undo_counts_as_expired() {
        let mut n = Notices::default();
        n.push(Notice::with_undo("Removed A."));
        n.push(Notice::error("bad"));
        let gone = n.tick(0.0);
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].action, Some(NoticeAction::Undo));
        assert_eq!(n.current().unwrap().text, "bad");
    }

    #[test]
    fn reading_the_player_or_the_clipboard_is_not_a_missing_file() {
        assert_eq!(plain_error("reading X11 selection: no owner", None).text,
                   "Couldn't read the clipboard. Copy the text again and retry.");
        assert_eq!(plain_error("reading mpv reply: broken pipe", None).text,
                   "The player had a problem. Try pressing play again.");
        assert_eq!(plain_error("reading /tmp/gone.txt: No such file", None).text, "Couldn't find that file.");
        assert_eq!(plain_error("kokoro synth failed: oom", None).action, Some(NoticeAction::TryAgain));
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
