//! The reader: the document in a capped, centred column. The paragraph being
//! spoken is a lit block, the others are quieter, the view follows the voice,
//! and a click on a paragraph jumps there.
//!
//! Only the paragraphs near the view are laid out. The rest stand in with a
//! cached height (measured once seen, estimated from their length before), so
//! a book-length document scrolls as smoothly as a short one.

use crate::composer::{btn_width, button, Btn, Kind};
use crate::data::{notice_title, ReaderDoc};
use crate::follow::{self, Follow, PillDir};
use crate::icons;
use crate::player::transport_live;
use crate::poll::{Phase, World};
use crate::prefs::{Motion, Prefs};
use crate::shelf_panel::{fmt_dur, Row};
use crate::theme::{Tokens, BOLD, LINE_HEIGHT};
use ear::session::ParaKind;
use eframe::egui::{
    self, emath, text::LayoutJob, Align, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame,
    Galley, Id, Layout as UiLayout, Margin, Painter, Pos2, Rect, RichText, Sense, Shape, Stroke,
    TextFormat, UiBuilder, Vec2,
};
use std::collections::HashMap;
use std::sync::Arc;

/// Space above and below the text inside every paragraph block.
const PAD_Y: f32 = 9.0;
/// Space right of the text inside every paragraph block.
const PAD_RIGHT: f32 = 16.0;
/// Width of the accent bar slot at the left of every block.
const BAR_W: f32 = 3.0;
/// Space between the bar slot and the text.
const BAR_GAP: f32 = 12.0;
/// Gap between one block and the next.
const GAP: f32 = 6.0;
const HEADING_SCALE: f32 = 1.18;
const HEADING_LINE_HEIGHT: f32 = 1.3;
const HEADING_ABOVE: f32 = 22.0;
const CODE_PT: f32 = 13.0;
const CODE_TEXT: &str = "code block, skipped";
/// Least space between the column and the reader's sides.
const GUTTER: f32 = 16.0;
/// Space above the first paragraph.
const TOP_PAD: f32 = 26.0;
/// Space below the last paragraph, as a share of the view, so that it too
/// can be held at the follow anchor.
const BOTTOM_PAD: f32 = 0.7;
const LIT_RADIUS: u8 = 8;
/// Pill geometry, from the mockup.
const PILL_H: f32 = 40.0;
const PILL_PAD_X: f32 = 18.0;
const PILL_GAP: f32 = 8.0;
const PILL_ARROW: f32 = 12.0;
/// The arrow icon's box: its arrow is two thirds of it, so `PILL_ARROW` tall.
const PILL_ICON: f32 = 18.0;
const PILL_BOTTOM: f32 = 18.0;
const PILL_RISE: f32 = 16.0;
const PILL_PT: f32 = 15.0;
/// Pause this long before the neighbours brighten, so a brief pause does not flash.
const BRIGHTEN_AFTER_PAUSE: f64 = 0.6;
/// The "Getting your audio ready" line above the first paragraph: its
/// height, with the space around it, and its spinner.
const PREP_H: f32 = 48.0;
const PREP_PT: f32 = 16.0;
const SPIN: f32 = 18.0;
const SPIN_W: f32 = 2.5;
const SPIN_GAP: f32 = 12.0;
const SPIN_TURN_SECS: f64 = 0.9;
const PREPARING: &str = "Getting your audio ready\u{2026}";
/// The end card: space above it, below it, and inside it.
const END_TOP: f32 = 30.0;
const END_BOTTOM: f32 = 40.0;
const END_RADIUS: u8 = 14;
const END_PAD_X: i8 = 24;
const END_PAD_Y: i8 = 26;
const END_BIG_PT: f32 = 26.0;
const END_LINE_PT: f32 = 16.0;
const END_NEXT_PT: f32 = 15.0;
const END_BTN_H: f32 = 44.0;
const END_GHOST_H: f32 = 36.0;
const END_BTN_GAP: f32 = 10.0;
/// Before the card has been drawn once, its height is taken to be this.
const END_GUESS_H: f32 = 260.0;
/// Where the card's top is held when it scrolls into view, as a share of the view.
const END_ANCHOR: f32 = 0.3;
/// The view of an item with no paragraph text.
const NO_TEXT_W: f32 = 560.0;
const NO_TEXT_TITLE_PT: f32 = 19.0;
const NO_TEXT_BAR_H: f32 = 8.0;

pub enum ReaderEvent {
    Seek(usize),
    End(EndEvent),
}

/// What the end card asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum EndEvent {
    /// Listen again, from the top.
    Again,
    SaveToShelf,
    /// Play the row with this key, as a click on it would.
    ContinueNext(String),
}

/// What the end card offers besides Listen again.
pub struct EndOffer<'a> {
    /// The item is a session, which can be saved to the shelf.
    pub can_save: bool,
    /// The first Continue row that is not the item that just ended.
    pub next: Option<&'a Row>,
}

/// Heights and galleys for one document at one column width and text size.
struct Layout {
    doc: String,
    col_w: f32,
    pt: f32,
    ppp: f32,
    /// Space above the first paragraph beyond the usual (the preparing line).
    head: f32,
    /// Room the end card needs below the last paragraph; 0 when there is none.
    tail: f32,
    /// Per paragraph: space above, block and gap below.
    slot_h: Vec<f32>,
    measured: Vec<bool>,
    /// Top of each slot, from the column's top.
    tops: Vec<f32>,
    total: f32,
    tops_dirty: bool,
    /// Galleys of the paragraphs near the view. Laid out with a placeholder
    /// colour so a colour change never lays them out again.
    galleys: HashMap<usize, Arc<Galley>>,
}

impl Layout {
    fn new(doc: &ReaderDoc, col_w: f32, pt: f32, ppp: f32) -> Layout {
        let n = doc.texts.len();
        let mut l = Layout {
            doc: doc.key.clone(),
            col_w,
            pt,
            ppp,
            head: 0.0,
            tail: 0.0,
            slot_h: (0..n).map(|i| estimate(doc, i, col_w, pt)).collect(),
            measured: vec![false; n],
            tops: Vec::new(),
            total: 0.0,
            tops_dirty: true,
            galleys: HashMap::new(),
        };
        l.refresh_tops();
        l
    }

    fn fits(&self, doc: &ReaderDoc, col_w: f32, pt: f32, ppp: f32) -> bool {
        self.doc == doc.key
            && self.col_w == col_w
            && self.pt == pt
            && self.ppp == ppp
            && self.slot_h.len() == doc.texts.len()
    }

    fn refresh_tops(&mut self) {
        if !self.tops_dirty {
            return;
        }
        self.tops.clear();
        let mut y = 0.0;
        for h in &self.slot_h {
            self.tops.push(y);
            y += h;
        }
        self.total = y;
        self.tops_dirty = false;
    }

    /// Where the first paragraph's slot starts, in content coordinates.
    fn top(&self) -> f32 {
        TOP_PAD + self.head
    }

    /// Top and bottom of paragraph `i`'s block in content coordinates.
    fn block(&self, doc: &ReaderDoc, i: usize) -> (f32, f32) {
        let top = self.top() + self.tops[i] + space_above(doc, i);
        (top, self.top() + self.tops[i] + self.slot_h[i] - GAP)
    }

    /// Where the end card's top goes.
    fn card_top(&self) -> f32 {
        self.top() + self.total + END_TOP
    }

    fn content_h(&self, view_h: f32) -> f32 {
        self.top() + self.total + (BOTTOM_PAD * view_h).max(self.tail)
    }

    fn galley(&mut self, ctx: &egui::Context, doc: &ReaderDoc, i: usize) -> Arc<Galley> {
        if let Some(g) = self.galleys.get(&i) {
            return Arc::clone(g);
        }
        let g = lay_out(
            ctx,
            doc,
            i,
            self.col_w - BAR_W - BAR_GAP - PAD_RIGHT,
            self.pt,
        );
        self.galleys.insert(i, Arc::clone(&g));
        g
    }

    /// Lays out the unmeasured paragraphs in `range` and records their real
    /// heights. Returns how much the slots above `anchor` grew, or `None`
    /// when nothing new was measured.
    fn measure(
        &mut self,
        ctx: &egui::Context,
        doc: &ReaderDoc,
        range: std::ops::Range<usize>,
        anchor: usize,
    ) -> Option<f32> {
        let mut grew_above = 0.0;
        let mut any = false;
        for i in range {
            if self.measured[i] {
                continue;
            }
            let g = self.galley(ctx, doc, i);
            let h = space_above(doc, i) + PAD_Y + g.size().y + PAD_Y + GAP;
            grew_above += self.record(i, h, anchor);
            any = true;
        }
        self.refresh_tops();
        any.then_some(grew_above)
    }

    /// Records paragraph `i`'s measured slot height. Returns how much that
    /// moved everything below it, if `i` is above `anchor`; zero otherwise.
    fn record(&mut self, i: usize, slot_h: f32, anchor: usize) -> f32 {
        let grew = if i < anchor {
            slot_h - self.slot_h[i]
        } else {
            0.0
        };
        self.slot_h[i] = slot_h;
        self.measured[i] = true;
        self.tops_dirty = true;
        grew
    }
}

fn kind(doc: &ReaderDoc, i: usize) -> ParaKind {
    // Items made before kinds were recorded have none: body text.
    doc.kinds.get(i).copied().unwrap_or_default()
}

fn space_above(doc: &ReaderDoc, i: usize) -> f32 {
    if kind(doc, i) == ParaKind::Heading {
        HEADING_ABOVE
    } else {
        0.0
    }
}

fn format(doc: &ReaderDoc, i: usize, pt: f32) -> TextFormat {
    let (font_id, line_height) = match kind(doc, i) {
        ParaKind::Body => (
            FontId::new(pt, FontFamily::Proportional),
            Some(pt * LINE_HEIGHT),
        ),
        ParaKind::Heading => {
            let size = pt * HEADING_SCALE;
            (
                FontId::new(size, FontFamily::Name(BOLD.into())),
                Some(size * HEADING_LINE_HEIGHT),
            )
        }
        ParaKind::Code => (FontId::new(CODE_PT, FontFamily::Proportional), None),
    };
    TextFormat {
        font_id,
        line_height,
        color: Color32::PLACEHOLDER,
        ..Default::default()
    }
}

/// A guess at a slot's height from its character count, until it is measured.
fn estimate(doc: &ReaderDoc, i: usize, col_w: f32, pt: f32) -> f32 {
    let wrap_w = (col_w - BAR_W - BAR_GAP - PAD_RIGHT).max(1.0);
    let text_h = match kind(doc, i) {
        ParaKind::Code => CODE_PT * 1.3,
        k => {
            let size = if k == ParaKind::Heading {
                pt * HEADING_SCALE
            } else {
                pt
            };
            let line = if k == ParaKind::Heading {
                size * HEADING_LINE_HEIGHT
            } else {
                size * LINE_HEIGHT
            };
            let chars = doc.chars.get(i).copied().unwrap_or(0) as f32;
            // Atkinson Hyperlegible averages a little under half an em per character.
            let lines = (chars * size * 0.48 / wrap_w).ceil().max(1.0);
            lines * line
        }
    };
    space_above(doc, i) + PAD_Y + text_h + PAD_Y + GAP
}

/// Lays out paragraph `i`. The only place a paragraph's text is copied:
/// once, when it first comes near the view.
fn lay_out(ctx: &egui::Context, doc: &ReaderDoc, i: usize, wrap_w: f32, pt: f32) -> Arc<Galley> {
    let text = match kind(doc, i) {
        ParaKind::Code => CODE_TEXT.to_string(),
        _ => doc.texts[i].clone(),
    };
    let mut job = LayoutJob::single_section(text, format(doc, i, pt));
    job.wrap.max_width = wrap_w.max(1.0);
    ctx.fonts_mut(|f| f.layout_job(job))
}

/// An eased scroll toward the follow anchor of paragraph `para`.
struct Glide {
    from: f32,
    start: f64,
    secs: f32,
    para: usize,
}

/// What decides the scroll offset this frame.
enum Drive {
    /// Leave it where the scroll area has it, keeping the first visible
    /// paragraph still while heights above it are measured.
    Free,
    /// Hold paragraph `0` at the follow anchor, at once.
    Jump(usize),
    /// Part way along the glide.
    Gliding(f32),
}

/// What the reader remembers between frames.
#[derive(Default)]
pub struct ReaderState {
    follow: Follow,
    layout: Option<Layout>,
    /// The current paragraph last frame, and when it last changed.
    last_current: Option<usize>,
    changed_at: f64,
    glide: Option<Glide>,
    /// Back to the current paragraph was asked for (pill or Escape).
    want_back: bool,
    /// ...and it should jump there rather than glide (asked for by a key).
    back_jumps: bool,
    scroll_id: Option<Id>,
    was_playing: bool,
    left_playing_at: Option<f64>,
    pill_dir: Option<PillDir>,
    /// A tiny galley laid out through egui's cache every frame. egui empties
    /// that cache whenever its glyph atlas is reset, fonts or text options
    /// change; a different galley back means ours point into an old atlas.
    probe: Option<Arc<Galley>>,
    /// The item whose end card shows, and when it began to show.
    ended: Option<(String, f64)>,
    /// The item and paragraph last current, kept while the player holds none.
    place: Option<(String, usize)>,
    /// The end card's height when last drawn.
    card_h: Option<f32>,
    /// Scrolling the end card into view: from where, and since when.
    end_scroll: Option<(f32, f64)>,
    /// A page key pressed, for the next frame the reader draws.
    paged: Option<Page>,
}

/// A page key, as the reader takes it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Page {
    Up,
    Down,
    Top,
    Bottom,
}

impl ReaderState {
    /// Scroll to the current paragraph and resume following.
    pub fn back_to_current(&mut self) {
        self.follow.back();
        self.want_back = true;
    }

    /// The same, but jump there at once: changes made from the keyboard do
    /// not animate.
    pub fn jump_to_current(&mut self) {
        self.back_to_current();
        self.back_jumps = true;
    }

    /// The person has scrolled away from the current paragraph.
    pub fn follow_suspended(&self) -> bool {
        self.follow.suspended
    }

    /// Forgets the paragraph held as the place: the item starts again from
    /// its top.
    pub fn forget_place(&mut self) {
        self.place = None;
    }

    /// Scrolls by a page, or to the top or the end, and stops following.
    pub fn page(&mut self, p: Page) {
        self.paged = Some(p);
    }
}

/// The reader. `end` is what the end card offers, once the item has been
/// heard to its end.
pub fn show(
    ui: &mut egui::Ui,
    st: &mut ReaderState,
    world: &World,
    end: Option<EndOffer>,
    t: &Tokens,
    prefs: &Prefs,
) -> Option<ReaderEvent> {
    let Some(doc) = world.doc.as_deref() else {
        // Not drawn this frame, so the probe below misses frames: start afresh.
        if let Some(lay) = st.layout.as_mut() {
            lay.galleys.clear();
        }
        st.probe = None;
        st.paged = None;
        let rect = ui.available_rect_before_wrap();
        if world.phase == Phase::Preparing {
            let g = ui.painter().layout_no_wrap(PREPARING.into(), FontId::proportional(PREP_PT), t.text2);
            let w = SPIN + SPIN_GAP + g.size().x;
            let left = (rect.center().x - w / 2.0).round();
            let spin = Rect::from_center_size(Pos2::new(left + SPIN / 2.0, rect.center().y), Vec2::splat(SPIN));
            spinner(ui, spin, t, prefs.motion);
            let pos = Pos2::new(left + SPIN + SPIN_GAP, (rect.center().y - g.size().y / 2.0).round());
            ui.painter().galley(pos, g, t.text2);
        } else {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("Nothing to show yet.").color(t.text2));
            });
        }
        return None;
    };
    let ctx = ui.ctx().clone();
    let ids = ui.make_persistent_id("reader");
    let now = ui.input(|i| i.time);
    let reader = ui.available_rect_before_wrap();
    let view_h = reader.height();
    let col_w = prefs
        .column_width()
        .min(reader.width() - 2.0 * GUTTER)
        .max(120.0)
        .round();
    let pt = prefs.reader_pt;
    let ppp = ctx.pixels_per_point();
    let n = doc.texts.len();
    let preparing = world.phase == Phase::Preparing;
    // The last paragraph that was current in this item. When playback
    // catches up with synthesis mid-document it stays lit as the place,
    // and nothing in the layout moves.
    if let Some(c) = world.current.filter(|&c| c < n) {
        st.place = Some((doc.key.clone(), c));
    }
    // Heard to the end: whatever plays next (Listen again, the row clicked
    // again) starts from the top, so the last paragraph is no place to hold.
    if world.phase == Phase::Ended {
        st.place = None;
    }
    let place = st.place.as_ref().filter(|(k, _)| *k == doc.key).map(|p| p.1);
    let cur = world.current.filter(|&c| c < n).or(place.filter(|_| preparing));
    // The getting-ready line goes above the first paragraph only before any
    // paragraph of the item has been current, so it moves nothing being read.
    let prep_line = preparing && place.is_none();

    let mut prev_off = st
        .scroll_id
        .and_then(|id| egui::scroll_area::State::load(&ctx, id))
        .map_or(0.0, |s| s.clamped_offset().y);

    // A new document, column width or text size: start the layout afresh and
    // put the current paragraph back at the anchor. When follow is suspended
    // the anchor does not apply, so keep the person's place: the same
    // paragraph at the same depth into it.
    let doc_changed = st.layout.as_ref().is_none_or(|l| l.doc != doc.key);
    let mut jump = false;
    let mut restored = false;
    if !st
        .layout
        .as_ref()
        .is_some_and(|l| l.fits(doc, col_w, pt, ppp))
    {
        let place = st
            .layout
            .as_ref()
            .filter(|_| !doc_changed)
            .map(|old| follow::place_before(&old.tops, &old.slot_h, prev_off - old.top()));
        let fresh = Layout::new(doc, col_w, pt, ppp);
        if let Some((p, frac)) = place {
            prev_off = fresh.top() + follow::place_after(&fresh.tops, &fresh.slot_h, p, frac);
            restored = true;
        } else if doc_changed && cur.is_none() {
            // Nothing to follow yet: a new document starts at its top, not at
            // the old one's offset.
            prev_off = 0.0;
            restored = true;
        }
        st.layout = Some(fresh);
        st.glide = None;
        st.card_h = None;
        if doc_changed {
            st.follow.back();
            st.last_current = cur;
        }
        jump = true;
    }
    let lay = st.layout.as_mut().expect("layout was just made");

    // The end of the item: a card after the last paragraph. It comes once
    // per ending, and scrolls into view.
    let now_ended = world.phase == Phase::Ended && end.is_some();
    match (&st.ended, now_ended) {
        (Some((key, _)), true) if *key == doc.key => {}
        (_, true) => {
            st.ended = Some((doc.key.clone(), now));
            st.end_scroll = Some((prev_off, now));
            // The card comes into view even if the person had scrolled
            // away; scrolling again stops it.
            st.follow.back();
        }
        (_, false) => {
            st.ended = None;
            st.end_scroll = None;
        }
    }
    lay.head = if prep_line { PREP_H } else { 0.0 };
    lay.tail = if now_ended {
        END_TOP + st.card_h.unwrap_or(END_GUESS_H) + END_BOTTOM
    } else {
        0.0
    };
    let probe = ctx.fonts_mut(|f| {
        f.layout_no_wrap(
            "ear".into(),
            FontId::new(pt, FontFamily::Proportional),
            Color32::PLACEHOLDER,
        )
    });
    if !st
        .probe
        .as_ref()
        .is_some_and(|old| Arc::ptr_eq(old, &probe))
    {
        lay.galleys.clear();
    }
    st.probe = Some(probe);
    let max_off = |lay: &Layout| (lay.content_h(view_h) - view_h).max(0.0);
    let anchor_of = |lay: &Layout, p: usize| {
        follow::anchor_offset(lay.block(doc, p).0, view_h).min(max_off(lay))
    };

    // Resume follow if the current paragraph is back in view; otherwise the
    // pill says which way it is.
    let pill = st.follow.tick(
        cur.map(|c| lay.block(doc, c)),
        (prev_off, prev_off + view_h),
    );
    let was_suspended = st.follow.suspended;

    // The person scrolling the reader suspends follow: the wheel over the
    // reader, or a page key (the desk passes those on while nothing else
    // has the keyboard, wherever the pointer is).
    let over = ui.rect_contains_pointer(reader);
    let wheel = ui.input(|i| {
        i.events.iter().any(|e| {
            matches!(e, egui::Event::MouseWheel { delta, modifiers, .. }
                if *delta != Vec2::ZERO && !modifiers.command)
        }) || i.smooth_scroll_delta.y != 0.0
    });
    let page = st.paged.take().map(|p| match p {
        Page::Up => -0.9 * view_h,
        Page::Down => 0.9 * view_h,
        Page::Top => f32::NEG_INFINITY,
        Page::Bottom => f32::INFINITY,
    });
    let mut paged_to = None;
    if over && wheel {
        st.follow.user_scrolled();
    }
    if let Some(d) = page {
        st.follow.user_scrolled();
        paged_to = Some((prev_off + d).clamp(0.0, max_off(lay)));
    }

    // A paragraph change, a fresh layout or the way back moves the view,
    // unless the person has scrolled away.
    let moved = cur != st.last_current;
    let since_last_move_ms = ((now - st.changed_at) * 1000.0).max(0.0) as u64;
    if moved {
        st.last_current = cur;
        st.changed_at = now;
    }
    let back = std::mem::take(&mut st.want_back);
    let back_jumps = std::mem::take(&mut st.back_jumps) && back;
    if st.follow.suspended {
        st.glide = None;
    } else if let Some(c) = cur {
        if jump {
            st.glide = None;
        } else if moved || back {
            let to = anchor_of(lay, c);
            let ms = if back { u64::MAX } else { since_last_move_ms };
            if prefs.motion.scrolls()
                && !back_jumps
                && !follow::should_snap(to - prev_off, view_h, ms)
            {
                st.glide = Some(Glide {
                    from: prev_off,
                    start: now,
                    secs: prefs.motion.dur(0.32),
                    para: c,
                });
            } else {
                st.glide = None;
                jump = true;
            }
        }
    }
    let drive = match (&st.glide, cur) {
        (Some(g), _) => {
            let p = ((now - g.start) as f32 / g.secs.max(f32::EPSILON)).clamp(0.0, 1.0);
            Drive::Gliding(emath::ease_in_ease_out(p))
        }
        (None, Some(c)) if jump && !st.follow.suspended => Drive::Jump(c),
        _ => Drive::Free,
    };

    // Measure what will be seen before placing it, so nothing jumps.
    let mut off = paged_to.unwrap_or(prev_off);
    let mut set_off = paged_to.is_some() || restored;
    for _ in 0..4 {
        match &drive {
            Drive::Jump(p) => off = anchor_of(lay, *p),
            Drive::Gliding(e) => {
                let g = st.glide.as_ref().expect("gliding has a glide");
                off = emath::lerp(g.from..=anchor_of(lay, g.para), *e);
            }
            Drive::Free => {}
        }
        let range =
            follow::visible_range(&lay.tops, lay.total, off - lay.top(), view_h, view_h * 0.5);
        let first_seen = lay
            .tops
            .partition_point(|&y| lay.top() + y <= off)
            .saturating_sub(1);
        // The current paragraph too, wherever it is: the anchor and the pill need its place.
        let cur_grew = cur.and_then(|c| lay.measure(&ctx, doc, c..c + 1, first_seen));
        let seen_grew = lay.measure(&ctx, doc, range, first_seen);
        match cur_grew.into_iter().chain(seen_grew).reduce(|a, b| a + b) {
            Some(grew) if grew != 0.0 => match &drive {
                Drive::Free => {
                    off += grew;
                    set_off = true;
                }
                // Keep the glide's start in step with the content under it.
                Drive::Gliding(_) => {
                    if let Some(g) = st.glide.as_mut() {
                        g.from += grew;
                    }
                }
                Drive::Jump(_) => {}
            },
            Some(_) => {}
            None => break,
        }
    }
    if !matches!(drive, Drive::Free) {
        set_off = true;
    }
    if let Drive::Gliding(e) = drive {
        if e >= 1.0 {
            st.glide = None;
        } else {
            ctx.request_repaint();
        }
    }

    // Bring the end card into view, once the paragraphs near it are measured.
    // The person scrolling stops it.
    if st.follow.suspended {
        st.end_scroll = None;
    }
    if let Some((from, start)) = st.end_scroll {
        let card_h = st.card_h.unwrap_or(END_GUESS_H);
        let mut to = off;
        for _ in 0..4 {
            let card_top = lay.card_top();
            to = (card_top - END_ANCHOR * view_h)
                .max(card_top + card_h + 16.0 - view_h)
                .min(card_top - 8.0)
                .clamp(0.0, max_off(lay));
            let range = follow::visible_range(&lay.tops, lay.total, to - lay.top(), view_h, view_h * 0.5);
            if lay.measure(&ctx, doc, range, 0).is_none() {
                break;
            }
        }
        let secs = prefs.motion.dur(0.32);
        let p = if prefs.motion.scrolls() && secs > 0.0 {
            ((now - start) as f32 / secs).clamp(0.0, 1.0)
        } else {
            1.0
        };
        off = emath::lerp(from..=to, emath::ease_in_ease_out(p));
        set_off = true;
        // Keep going until the card has been measured and reached.
        if p >= 1.0 && st.card_h.is_some() {
            st.end_scroll = None;
        } else {
            ctx.request_repaint();
        }
    }

    // Neighbours: dim while playing and following; brighter while paused
    // (after a short wait), scrolled away, or finished.
    let playing = world.phase == Phase::Playing;
    if playing {
        st.left_playing_at = None;
    } else if st.was_playing {
        st.left_playing_at = Some(now);
    }
    st.was_playing = playing;
    let waited = st.left_playing_at.map_or(f64::INFINITY, |at| now - at);
    if !playing && waited < BRIGHTEN_AFTER_PAUSE {
        ctx.request_repaint_after_secs((BRIGHTEN_AFTER_PAUSE - waited) as f32);
    }
    let want_bright = st.follow.suspended
        || world.phase == Phase::Ended
        || (!playing && waited >= BRIGHTEN_AFTER_PAUSE);
    let bright = ctx.animate_bool_with_time(ids.with("bright"), want_bright, prefs.motion.dur(0.2));
    let body = t.dim.lerp_to_gamma(t.text2, bright);
    let heading = t.text2.lerp_to_gamma(t.text, bright);

    // Keep galleys only for what is near the view.
    let near = follow::visible_range(&lay.tops, lay.total, off - lay.top(), view_h, view_h);
    lay.galleys
        .retain(|i, _| near.contains(i) || Some(*i) == cur);

    let mut area = egui::ScrollArea::vertical()
        .id_salt("reader")
        .auto_shrink([false, false]);
    if set_off {
        area = area.vertical_scroll_offset(off);
    }
    // No rubber band past the ends (spec: no bounce). It also matters for
    // following: egui judges overscroll against last frame's content height,
    // so a jump deep into a longer document would read as overscroll and
    // spring the view back toward the old end.
    ui.spacing_mut().scroll.kinetic.rubber_band = false;
    let mut event = None;
    let mut clicked_para = false;
    let lit_secs = prefs.motion.dur(0.32);
    // A paragraph takes a click only while the player holds the item.
    let clickable = transport_live(world.phase);
    let mut card_h = None;
    let out = area.show_viewport(ui, |ui, viewport| {
        ui.set_min_height(lay.content_h(view_h));
        let origin = ui.max_rect().min;
        let col_left = (origin.x + ((reader.width() - col_w) / 2.0).max(GUTTER)).round();
        if prep_line {
            let spin = Rect::from_center_size(
                Pos2::new(col_left + BAR_W + BAR_GAP + SPIN / 2.0, origin.y + TOP_PAD + PREP_H / 2.0 - 4.0),
                Vec2::splat(SPIN),
            );
            spinner(ui, spin, t, prefs.motion);
            let g = ui.painter().layout_no_wrap(PREPARING.into(), FontId::proportional(PREP_PT), t.text2);
            let pos = Pos2::new(spin.right() + SPIN_GAP, (spin.center().y - g.size().y / 2.0).round());
            ui.painter().galley(pos, g, t.text2);
        }
        if let (true, Some(offer)) = (now_ended, &end) {
            let top = origin.y + lay.card_top();
            let card = Rect::from_min_size(Pos2::new(col_left, top), Vec2::new(col_w, f32::INFINITY));
            let since = st.ended.as_ref().map_or(now, |e| e.1);
            let shown = card_fade(now - since, prefs.motion);
            if shown < 1.0 {
                ctx.request_repaint();
            }
            let out = ui.scope_builder(UiBuilder::new().max_rect(card).layout(UiLayout::top_down(Align::Min)), |ui| {
                ui.multiply_opacity(shown);
                Frame::new()
                    .fill(t.panel)
                    .stroke(Stroke::new(1.0, t.line))
                    .corner_radius(CornerRadius::same(END_RADIUS))
                    .inner_margin(Margin::symmetric(END_PAD_X, END_PAD_Y))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        end_card(ui, &doc.title, doc.texts.len(), total_secs(doc), offer.can_save, offer.next, t)
                    })
            });
            card_h = Some(out.inner.response.rect.height());
            if let Some(ev) = out.inner.inner {
                event = Some(ReaderEvent::End(ev));
            }
        }
        let range =
            follow::visible_range(&lay.tops, lay.total, viewport.min.y - lay.top(), view_h, 0.0);
        // A kinetic fling can land beyond what was measured above.
        lay.measure(&ctx, doc, range.clone(), 0);
        for i in range {
            let (top, bottom) = lay.block(doc, i);
            let rect = Rect::from_min_max(
                Pos2::new(col_left, origin.y + top),
                Pos2::new(col_left + col_w, origin.y + bottom),
            );
            let sense = if clickable { Sense::CLICK } else { Sense::hover() };
            let resp = ui.interact(rect, ids.with(("para", i)), sense);
            let resp = if clickable { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
            if clickable && resp.clicked() {
                event = Some(ReaderEvent::Seek(i));
                clicked_para = true;
            }
            let is_cur = Some(i) == cur;
            let lit = ctx.animate_bool_with_time(
                ids.with(("lit", doc.key.as_str(), i)),
                is_cur,
                lit_secs,
            );
            let painter = ui.painter();
            if lit > 0.0 {
                let r = CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: LIT_RADIUS,
                    se: LIT_RADIUS,
                };
                painter.rect_filled(rect, r, t.page.lerp_to_gamma(t.lit_fill, lit));
                let bar = Rect::from_min_size(rect.min, Vec2::new(BAR_W, rect.height()));
                painter.rect_filled(bar, CornerRadius::ZERO, t.page.lerp_to_gamma(t.accent, lit));
            }
            let hot = clickable && resp.hovered();
            let quiet = match kind(doc, i) {
                ParaKind::Body if hot => t.text2,
                ParaKind::Body => body,
                ParaKind::Heading if hot => t.text,
                ParaKind::Heading => heading,
                ParaKind::Code => t.dim,
            };
            let color = quiet.lerp_to_gamma(t.lit_text, lit);
            let g = lay.galley(&ctx, doc, i);
            let pos = Pos2::new(rect.min.x + BAR_W + BAR_GAP, rect.min.y + PAD_Y);
            painter.galley(pos, g, color);
        }
    });
    st.scroll_id = Some(out.id);
    if let Some(h) = card_h {
        if st.card_h.is_none_or(|old| (old - h).abs() > 0.5) {
            st.card_h = Some(h);
            ctx.request_repaint();
        }
    }
    if clicked_para {
        st.follow.back();
    }

    // Dragging or clicking the scrollbar also counts as scrolling the reader.
    let bar_held = ctx
        .read_response(out.id.with(1usize))
        .is_some_and(|r| r.is_pointer_button_down_on() || r.dragged());
    if bar_held {
        st.follow.user_scrolled();
        st.glide = None;
    }
    if st.follow.suspended != was_suspended {
        ctx.request_repaint();
    }

    // The way back: a pill at the bottom centre while the current paragraph
    // is out of view.
    if pill.is_some() {
        st.pill_dir = pill;
    }
    let shown = ctx.animate_bool_with_time(
        ids.with("pill"),
        pill.is_some(),
        prefs.motion.dur(if pill.is_some() { 0.18 } else { 0.12 }),
    );
    if let (Some(dir), Some(c)) = (st.pill_dir, cur) {
        if shown > 0.0 && pill_ui(ui, t, reader, dir, c, shown, pill.is_some()) {
            st.back_to_current();
            ctx.request_repaint();
        }
    }
    event
}

/// How far the end card has faded in, `since` seconds after the end: it
/// waits a moment, then fades in. At once with Motion Off.
fn card_fade(since: f64, motion: Motion) -> f32 {
    let (wait, fade) = (motion.dur(0.15), motion.dur(0.25));
    if fade <= 0.0 {
        return 1.0;
    }
    ((since as f32 - wait) / fade).clamp(0.0, 1.0)
}

/// The item's whole length, when known: a shelf item's, or the sum of a
/// session's paragraphs once every one is known.
fn total_secs(doc: &ReaderDoc) -> Option<f64> {
    doc.total_secs.or_else(|| doc.durations.iter().copied().sum::<Option<f64>>())
}

/// "Title. 198 paragraphs, about 47 min." The length only when known; an
/// item with no paragraph text gives only its length.
fn end_line(title: &str, paragraphs: usize, total_secs: Option<f64>) -> String {
    let length = match total_secs {
        Some(s) if s >= 60.0 => format!("about {}", fmt_dur(s)),
        Some(_) => "under a minute".to_string(),
        None => String::new(),
    };
    let title = notice_title(title);
    match (paragraphs, length.is_empty()) {
        (0, true) => format!("{title}."),
        (0, false) => format!("{title}, {length}."),
        (1, true) => format!("{title}. 1 paragraph."),
        (1, false) => format!("{title}. 1 paragraph, {length}."),
        (n, true) => format!("{title}. {n} paragraphs."),
        (n, false) => format!("{title}. {n} paragraphs, {length}."),
    }
}

/// What is up next, as its title and what follows it: ", 6 h 20 min left". A
/// title that ends in a comma or the like loses it, so there is only one.
fn next_parts(title: &str, meta: &str) -> (String, String) {
    if meta.is_empty() {
        (title.to_string(), String::new())
    } else {
        (notice_title(title), format!(", {meta}"))
    }
}

/// The end card's contents: "The end.", what was heard, Listen again, Save
/// to shelf for a session, and what is up next. Returns what was pressed.
#[allow(clippy::too_many_arguments)]
pub fn end_card(
    ui: &mut egui::Ui,
    title: &str,
    paragraphs: usize,
    total_secs: Option<f64>,
    can_save: bool,
    next: Option<&Row>,
    t: &Tokens,
) -> Option<EndEvent> {
    let mut event = None;
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    let w = ui.available_width();
    ui.add(egui::Label::new(RichText::new("The end.").font(FontId::new(END_BIG_PT, FontFamily::Name(BOLD.into()))).color(t.text)).wrap());
    ui.add_space(4.0);
    let line = end_line(title, paragraphs, total_secs);
    ui.add(egui::Label::new(RichText::new(line).font(FontId::proportional(END_LINE_PT)).color(t.text2)).wrap());
    ui.add_space(18.0);

    let again = Btn {
        kind: Kind::Primary,
        label: "Listen again",
        icon: Some(icons::play),
        key: None,
        hover: "Listen again from the start (Space)",
        enabled: true,
    };
    let save = Btn {
        kind: Kind::Outline,
        label: "Save to shelf",
        icon: None,
        key: None,
        hover: "Keep it on your shelf",
        enabled: true,
    };
    let aw = btn_width(ui, &again);
    let sw = btn_width(ui, &save);
    let side_by_side = !can_save || aw + END_BTN_GAP + sw <= w;
    let rows = if side_by_side || !can_save { 1.0 } else { 2.0 };
    let (area, _) = ui.allocate_exact_size(
        Vec2::new(w, END_BTN_H * rows + END_BTN_GAP * (rows - 1.0)),
        Sense::hover(),
    );
    let id = ui.make_persistent_id("end-card");
    if button(ui, Rect::from_min_size(area.min, Vec2::new(aw, END_BTN_H)), id.with("again"), &again, t) {
        event = Some(EndEvent::Again);
    }
    if can_save {
        let at = if side_by_side {
            Pos2::new(area.left() + aw + END_BTN_GAP, area.top())
        } else {
            Pos2::new(area.left(), area.top() + END_BTN_H + END_BTN_GAP)
        };
        if button(ui, Rect::from_min_size(at, Vec2::new(sw, END_BTN_H)), id.with("save"), &save, t) {
            event = Some(EndEvent::SaveToShelf);
        }
    }

    if let Some(row) = next {
        ui.add_space(20.0);
        let (line, _) = ui.allocate_exact_size(Vec2::new(w, 1.0), Sense::hover());
        ui.painter().rect_filled(line, 0.0, t.line);
        ui.add_space(16.0);
        let go = Btn {
            kind: Kind::Ghost,
            label: "Continue it",
            icon: None,
            key: None,
            hover: "Play it now",
            enabled: true,
        };
        let gw = btn_width(ui, &go);
        let font = FontId::proportional(END_NEXT_PT);
        let mut job = LayoutJob::default();
        job.append("Up next: ", 0.0, TextFormat::simple(font.clone(), t.text2));
        let (title, meta) = next_parts(&row.title, &row.meta);
        job.append(&title, 0.0, TextFormat::simple(font.clone(), t.text));
        job.append(&meta, 0.0, TextFormat::simple(font, t.text2));
        job.wrap.max_width = (w - gw - 14.0).max(80.0);
        let g = ui.painter().layout_job(job);
        let h = g.size().y.max(END_GHOST_H);
        let (row_rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
        ui.painter().galley(Pos2::new(row_rect.left(), (row_rect.center().y - g.size().y / 2.0).round()), g, t.text2);
        let b = Rect::from_min_size(
            Pos2::new(row_rect.right() - gw, (row_rect.center().y - END_GHOST_H / 2.0).round()),
            Vec2::new(gw, END_GHOST_H),
        );
        if button(ui, b, id.with("next"), &go, t) {
            event = Some(EndEvent::ContinueNext(row.key.clone()));
        }
    }
    event
}

/// The main area for a shelf item that has sound but no paragraph text: its
/// title, how far along it is, and why there is nothing to read.
pub fn show_no_text(ui: &mut egui::Ui, title: &str, frac: f32, t: &Tokens, prefs: &Prefs) {
    let area = ui.available_rect_before_wrap();
    let w = NO_TEXT_W.min(prefs.column_width()).min(area.width() - 2.0 * GUTTER).max(120.0);
    let painter = ui.painter();
    let wrap = |text: &str, font: FontId, color: Color32| {
        let mut job = LayoutJob::single_section(text.to_string(), TextFormat::simple(font, color));
        job.wrap.max_width = w;
        painter.layout_job(job)
    };
    let title_g = wrap(&crate::data::display_title(title), FontId::new(NO_TEXT_TITLE_PT, FontFamily::Name(BOLD.into())), t.text);
    let say = wrap("This one has sound but no text to show.", FontId::proportional(16.0), t.text2);
    let why = wrap("It was saved by an older version of ear.", FontId::proportional(15.0), t.dim);
    let (gap, small) = (18.0, 4.0);
    let h = title_g.size().y + gap + NO_TEXT_BAR_H + gap + say.size().y + small + why.size().y;
    let left = (area.center().x - w / 2.0).round();
    let mut y = (area.center().y - h / 2.0).round();
    painter.galley(Pos2::new(left, y), title_g.clone(), t.text);
    y += title_g.size().y + gap;
    let rail = Rect::from_min_size(Pos2::new(left, y), Vec2::new(w, NO_TEXT_BAR_H));
    let radius = CornerRadius::same((NO_TEXT_BAR_H / 2.0) as u8);
    painter.rect_filled(rail, radius, t.line);
    let fill = Rect::from_min_size(rail.min, Vec2::new(w * frac.clamp(0.0, 1.0), NO_TEXT_BAR_H));
    painter.rect_filled(fill, radius, t.accent);
    y += NO_TEXT_BAR_H + gap;
    painter.galley(Pos2::new(left, y), say.clone(), t.text2);
    y += say.size().y + small;
    painter.galley(Pos2::new(left, y), why, t.dim);
}

/// A ring with a turning accent arc, the size of `rect`. Still with Motion Off.
pub(crate) fn spinner(ui: &egui::Ui, rect: Rect, t: &Tokens, motion: Motion) {
    let painter: &Painter = ui.painter();
    let c = rect.center();
    let r = rect.width() / 2.0 - SPIN_W / 2.0;
    painter.circle_stroke(c, r, Stroke::new(SPIN_W, t.line));
    let turn = if motion == Motion::Off { 0.0 } else { spin_turn(ui, SPIN_TURN_SECS) };
    let start = turn * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
    let points = (0..=12)
        .map(|i| {
            let a = start + std::f32::consts::FRAC_PI_2 * i as f32 / 12.0;
            Pos2::new(c.x + r * a.cos(), c.y + r * a.sin())
        })
        .collect();
    painter.add(Shape::line(points, Stroke::new(SPIN_W, t.accent)));
}

/// How often a spinner moves: often enough to read as turning, seldom
/// enough that a spinner does not redraw the window at the display rate.
const SPIN_STEPS_PER_SEC: f64 = 20.0;

/// How far round, from 0 to 1, a spinner turning once in `turn_secs` is at
/// time `now`, moving in steps; and the seconds until its next step.
fn spin_step(now: f64, turn_secs: f64) -> (f32, f64) {
    let step = (now * SPIN_STEPS_PER_SEC).floor();
    let wait = (step + 1.0) / SPIN_STEPS_PER_SEC - now;
    (((step / SPIN_STEPS_PER_SEC) / turn_secs).fract() as f32, wait)
}

/// How far round a spinner is now, asking for the frame of its next step.
pub(crate) fn spin_turn(ui: &egui::Ui, turn_secs: f64) -> f32 {
    let (turn, wait) = spin_step(ui.input(|i| i.time), turn_secs);
    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(wait.max(0.001)));
    turn
}

/// Draws the pill; true when it was clicked.
fn pill_ui(
    ui: &mut egui::Ui,
    t: &Tokens,
    reader: Rect,
    dir: PillDir,
    cur: usize,
    shown: f32,
    live: bool,
) -> bool {
    let font = FontId::new(PILL_PT, FontFamily::Name(BOLD.into()));
    let text = ui
        .painter()
        .layout_no_wrap(format!("Back to ¶ {}", cur + 1), font, t.on_accent);
    let w = PILL_PAD_X + PILL_ARROW + PILL_GAP + text.size().x + PILL_PAD_X;
    let bottom = reader.bottom() - PILL_BOTTOM + (1.0 - shown) * PILL_RISE;
    let rect = Rect::from_min_max(
        Pos2::new(
            (reader.center().x - w / 2.0).round(),
            (bottom - PILL_H).round(),
        ),
        Pos2::new((reader.center().x + w / 2.0).round(), bottom.round()),
    );
    let mut painter = ui.painter_at(reader);
    painter.multiply_opacity(shown);
    painter.rect_filled(rect, CornerRadius::same((PILL_H / 2.0) as u8), t.accent);

    // An arrow toward the current paragraph.
    let arrow = Rect::from_center_size(
        Pos2::new(rect.min.x + PILL_PAD_X + PILL_ARROW / 2.0, rect.center().y),
        Vec2::splat(PILL_ICON),
    );
    match dir {
        PillDir::Up => icons::arrow_up(&painter, arrow, t.on_accent),
        PillDir::Down => icons::arrow_down(&painter, arrow, t.on_accent),
    }
    let cy = rect.center().y;

    let text_pos = Pos2::new(
        rect.min.x + PILL_PAD_X + PILL_ARROW + PILL_GAP,
        cy - text.size().y / 2.0,
    );
    painter.galley(text_pos, text, t.on_accent);

    if !live {
        return false;
    }
    ui.interact(rect, ui.make_persistent_id("reader-pill"), Sense::CLICK)
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text("Back to the current paragraph (Esc)")
        .clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(kinds: Vec<ParaKind>) -> ReaderDoc {
        let n = kinds.len();
        ReaderDoc {
            key: "k".into(),
            title: "t".into(),
            session: true,
            texts: vec!["x".repeat(100); n].into(),
            times: Vec::new(),
            kinds,
            chars: vec![100; n],
            durations: vec![None; n],
            total_secs: None,
            source: String::new(),
        }
    }

    #[test]
    fn measuring_above_the_view_reports_the_growth_and_moves_what_follows() {
        use ParaKind::{Body, Heading};
        let d = doc(vec![Heading, Body, Body, Body, Body]);
        let mut lay = Layout::new(&d, 660.0, 20.0, 1.0);
        let old_tops = lay.tops.clone();

        // view starts at paragraph 3: changes to 0 and 1 count, 3 and 4 do not
        let grew = lay.record(0, lay.slot_h[0] + 10.0, 3)
            + lay.record(1, lay.slot_h[1] - 4.0, 3)
            + lay.record(3, lay.slot_h[3] + 50.0, 3)
            + lay.record(4, lay.slot_h[4] + 7.0, 3);
        assert_eq!(grew, 6.0);
        lay.refresh_tops();
        assert_eq!(lay.tops[3], old_tops[3] + 6.0);
        assert_eq!(lay.total, lay.slot_h.iter().sum::<f32>());

        // the heading's block starts below its extra space; blocks end above the gap
        let (top, bottom) = lay.block(&d, 0);
        assert_eq!(top, TOP_PAD + HEADING_ABOVE);
        assert_eq!(bottom, TOP_PAD + lay.slot_h[0] - GAP);
        assert_eq!(lay.block(&d, 1).0, TOP_PAD + lay.tops[1]);
    }

    /// Runs reader frames on a headless context, 1/60 s apart.
    struct Harness {
        ctx: egui::Context,
        st: ReaderState,
        time: f64,
    }

    impl Harness {
        fn new() -> Self {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            Harness {
                ctx,
                st: ReaderState::default(),
                time: 0.0,
            }
        }

        fn frames(&mut self, n: usize, d: &Arc<ReaderDoc>, cur: usize) {
            self.frames_at(n, d, Some(cur), Phase::Playing);
        }

        fn frames_at(&mut self, n: usize, d: &Arc<ReaderDoc>, cur: Option<usize>, phase: Phase) {
            self.frames_with(n, d, cur, phase, false);
        }

        fn frames_with(&mut self, n: usize, d: &Arc<ReaderDoc>, cur: Option<usize>, phase: Phase, ended: bool) {
            let world = World {
                snap: crate::data::Snapshot::player_down(Default::default()),
                lib: Default::default(),
                doc: Some(Arc::clone(d)),
                current: cur,
                phase,
                voices_ok: true,
            };
            let tokens = Tokens::of(crate::theme::Look::Night);
            let prefs = Prefs::default();
            for _ in 0..n {
                self.time += 1.0 / 60.0;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
                    time: Some(self.time),
                    ..Default::default()
                };
                let st = &mut self.st;
                self.ctx
                    .run_ui(input, |ui| {
                        let end = ended.then_some(EndOffer { can_save: true, next: None });
                        show(ui, st, &world, end, &tokens, &prefs);
                    })
                    .textures_delta
                    .clear();
            }
        }

        fn offset(&self) -> f32 {
            let id = self.st.scroll_id.expect("the reader was shown");
            egui::scroll_area::State::load(&self.ctx, id)
                .expect("the scroll area keeps state")
                .clamped_offset()
                .y
        }
    }

    #[test]
    fn a_long_document_after_a_short_one_holds_the_current_paragraph() {
        let mut short = doc(vec![ParaKind::Body; 3]);
        short.key = "short".into();
        let mut long = doc(vec![ParaKind::Body; 2000]);
        long.key = "long".into();
        let (short, long) = (Arc::new(short), Arc::new(long));

        let mut h = Harness::new();
        h.frames(5, &short, 1);
        h.frames(2, &long, 1500);
        let held = h.offset();
        assert!(
            held > 10_000.0,
            "jumped deep into the long document: {held}"
        );
        // Nothing may pull the view away afterwards (egui once sprang it back
        // toward the short document's end, which it took for overscroll).
        h.frames(30, &long, 1500);
        assert_eq!(h.offset(), held);
        assert!(!h.st.follow.suspended);
    }

    #[test]
    fn a_new_document_with_no_current_paragraph_starts_at_the_top() {
        let mut long = doc(vec![ParaKind::Body; 2000]);
        long.key = "long".into();
        let mut short = doc(vec![ParaKind::Body; 12]);
        short.key = "short".into();
        let (long, short) = (Arc::new(long), Arc::new(short));

        let mut h = Harness::new();
        h.frames(5, &long, 1500);
        assert!(h.offset() > 10_000.0, "deep in the long document first");
        h.frames_at(5, &short, None, Phase::Preparing);
        assert_eq!(h.offset(), 0.0);
    }

    #[test]
    fn the_end_card_says_what_was_heard() {
        assert_eq!(end_line("trng-consciousness-deep-research", 198, Some(47.0 * 60.0)),
            "trng consciousness deep research. 198 paragraphs, about 47 min.");
        assert_eq!(end_line("Notes.", 1, None), "Notes. 1 paragraph.");
        assert_eq!(end_line("Short", 2, Some(12.0)), "Short. 2 paragraphs, under a minute.");
        assert_eq!(end_line("Old talk", 0, Some(180.0)), "Old talk, about 3 min.", "no paragraph text");
        let mut d = doc(vec![ParaKind::Body; 2]);
        assert_eq!(total_secs(&d), None, "not every length known yet");
        d.durations = vec![Some(30.0), Some(40.0)];
        assert_eq!(total_secs(&d), Some(70.0));
    }

    #[test]
    fn what_is_up_next_joins_title_and_place_with_one_comma() {
        assert_eq!(next_parts("Agents’ behavior,", "¶ 9 of 711"), ("Agents’ behavior".to_string(), ", ¶ 9 of 711".to_string()));
        assert_eq!(next_parts("What now?", "24 min"), ("What now?".to_string(), ", 24 min".to_string()));
        assert_eq!(next_parts("Notes", ""), ("Notes".to_string(), String::new()));
    }

    #[test]
    fn the_end_card_waits_then_fades_in_and_not_at_all_with_motion_off() {
        assert_eq!(card_fade(0.0, Motion::Full), 0.0);
        assert_eq!(card_fade(0.15, Motion::Full), 0.0);
        assert!((card_fade(0.275, Motion::Full) - 0.5).abs() < 1e-4);
        assert_eq!(card_fade(0.4, Motion::Full), 1.0);
        assert_eq!(card_fade(0.0, Motion::Off), 1.0);
    }

    #[test]
    fn the_end_card_scrolls_into_view_even_after_scrolling_away() {
        let mut d = doc(vec![ParaKind::Body; 60]);
        d.key = "book".into();
        let d = Arc::new(d);
        let mut h = Harness::new();
        h.frames(10, &d, 59);
        h.st.follow.user_scrolled();
        h.frames_with(60, &d, None, Phase::Ended, true);
        let lay = h.st.layout.as_ref().unwrap();
        let card_h = h.st.card_h.expect("the card was drawn and measured");
        let top = lay.card_top() - h.offset();
        assert!(top >= 0.0 && top + card_h <= 600.0, "the whole card is in view: top {top}, height {card_h}");
        assert!(h.st.end_scroll.is_none(), "and the scroll is over");
    }

    #[test]
    fn catching_up_with_synthesis_moves_nothing_and_keeps_the_place_lit() {
        let mut d = doc(vec![ParaKind::Body; 60]);
        d.key = "talk".into();
        let d = Arc::new(d);
        let mut h = Harness::new();
        // at the start of the item the getting-ready line takes its place
        h.frames_at(3, &d, None, Phase::Preparing);
        assert_eq!(h.st.layout.as_ref().unwrap().head, PREP_H);
        h.frames(30, &d, 20);
        let held = h.offset();
        h.frames_at(30, &d, None, Phase::Preparing);
        assert_eq!(h.st.layout.as_ref().unwrap().head, 0.0, "no line above the text mid-document");
        assert_eq!(h.offset(), held, "the view stays where it was");
        assert_eq!(h.st.last_current, Some(20), "paragraph 20 stays the place");
    }

    #[test]
    fn listening_again_does_not_light_the_old_place() {
        let mut d = doc(vec![ParaKind::Body; 10]);
        d.key = "talk".into();
        let d = Arc::new(d);
        let mut h = Harness::new();
        h.frames(10, &d, 9);
        h.frames_with(10, &d, None, Phase::Ended, true);
        // Listen again: getting ready from the top, with nothing lit.
        h.frames_at(3, &d, None, Phase::Preparing);
        assert_eq!(h.st.layout.as_ref().unwrap().head, PREP_H, "the getting-ready line shows, as at a start");
        assert_eq!(h.st.place, None, "the last paragraph is not lit");
    }

    #[test]
    fn a_spinner_steps_about_twenty_times_a_second() {
        // Within one step it does not move, and the next frame is asked for
        // when the step is due, not at the display rate.
        let (a, wait) = spin_step(10.001, 0.9);
        let (b, _) = spin_step(10.049, 0.9);
        assert_eq!(a, b);
        assert!(wait > 0.04 && wait <= 0.05, "{wait}");
        let (c, _) = spin_step(10.051, 0.9);
        assert_ne!(a, c);
        assert!((0.0..1.0).contains(&c));
    }

    #[test]
    fn missing_kinds_read_as_body() {
        let mut d = doc(vec![ParaKind::Heading]);
        d.texts = vec!["a".to_string(), "b".to_string()].into();
        d.chars = vec![1, 1];
        assert_eq!(kind(&d, 1), ParaKind::Body);
        assert_eq!(space_above(&d, 1), 0.0);
        assert!(estimate(&d, 0, 660.0, 20.0) > estimate(&d, 1, 660.0, 20.0));
    }
}
