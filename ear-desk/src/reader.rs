//! The reader: the document in a capped, centred column. The paragraph being
//! spoken is a lit block, the others are quieter, the view follows the voice,
//! and a click on a paragraph jumps there.
//!
//! Only the paragraphs near the view are laid out. The rest stand in with a
//! cached height (measured once seen, estimated from their length before), so
//! a book-length document scrolls as smoothly as a short one.

use crate::data::ReaderDoc;
use crate::follow::{self, Follow, PillDir};
use crate::icons;
use crate::poll::{Phase, World};
use crate::prefs::Prefs;
use crate::theme::{Tokens, BOLD, LINE_HEIGHT};
use ear::session::ParaKind;
use eframe::egui::{
    self, emath, text::LayoutJob, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Galley,
    Id, Pos2, Rect, Sense, TextFormat, Vec2,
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

pub enum ReaderEvent {
    Seek(usize),
}

/// Heights and galleys for one document at one column width and text size.
struct Layout {
    doc: String,
    col_w: f32,
    pt: f32,
    ppp: f32,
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

    /// Top and bottom of paragraph `i`'s block in content coordinates.
    fn block(&self, doc: &ReaderDoc, i: usize) -> (f32, f32) {
        let top = TOP_PAD + self.tops[i] + space_above(doc, i);
        (top, TOP_PAD + self.tops[i] + self.slot_h[i] - GAP)
    }

    fn content_h(&self, view_h: f32) -> f32 {
        TOP_PAD + self.total + BOTTOM_PAD * view_h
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
}

pub fn show(
    ui: &mut egui::Ui,
    st: &mut ReaderState,
    world: &World,
    t: &Tokens,
    prefs: &Prefs,
) -> Option<ReaderEvent> {
    let Some(doc) = world.doc.as_deref() else {
        // Not drawn this frame, so the probe below misses frames: start afresh.
        if let Some(lay) = st.layout.as_mut() {
            lay.galleys.clear();
        }
        st.probe = None;
        ui.centered_and_justified(|ui| {
            ui.label(
                egui::RichText::new("Nothing playing. Paste text below, or pick from the library.")
                    .color(t.text2),
            );
        });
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
    let cur = world.current.filter(|&c| c < n);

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
            .map(|old| follow::place_before(&old.tops, &old.slot_h, prev_off - TOP_PAD));
        let fresh = Layout::new(doc, col_w, pt, ppp);
        if let Some((p, frac)) = place {
            prev_off = TOP_PAD + follow::place_after(&fresh.tops, &fresh.slot_h, p, frac);
            restored = true;
        } else if doc_changed && cur.is_none() {
            // Nothing to follow yet: a new document starts at its top, not at
            // the old one's offset.
            prev_off = 0.0;
            restored = true;
        }
        st.layout = Some(fresh);
        st.glide = None;
        if doc_changed {
            st.follow.back();
            st.last_current = cur;
        }
        jump = true;
    }
    let lay = st.layout.as_mut().expect("layout was just made");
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

    // The person scrolling the reader suspends follow. Only input over the
    // reader counts.
    let over = ui.rect_contains_pointer(reader);
    let keys_free = !ctx.egui_wants_keyboard_input();
    let (wheel, page) = ui.input(|i| {
        let wheel = i.events.iter().any(|e| {
            matches!(e, egui::Event::MouseWheel { delta, modifiers, .. }
                if *delta != Vec2::ZERO && !modifiers.command)
        }) || i.smooth_scroll_delta.y != 0.0;
        let page = if i.key_pressed(egui::Key::PageUp) {
            Some(-0.9 * view_h)
        } else if i.key_pressed(egui::Key::PageDown) {
            Some(0.9 * view_h)
        } else if i.key_pressed(egui::Key::Home) {
            Some(f32::NEG_INFINITY)
        } else if i.key_pressed(egui::Key::End) {
            Some(f32::INFINITY)
        } else {
            None
        };
        (wheel, page)
    });
    let page = page.filter(|_| over && keys_free);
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
            follow::visible_range(&lay.tops, lay.total, off - TOP_PAD, view_h, view_h * 0.5);
        let first_seen = lay
            .tops
            .partition_point(|&y| TOP_PAD + y <= off)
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
    let want_bright = st.follow.suspended || (!playing && waited >= BRIGHTEN_AFTER_PAUSE);
    let bright = ctx.animate_bool_with_time(ids.with("bright"), want_bright, prefs.motion.dur(0.2));
    let body = t.dim.lerp_to_gamma(t.text2, bright);
    let heading = t.text2.lerp_to_gamma(t.text, bright);

    // Keep galleys only for what is near the view.
    let near = follow::visible_range(&lay.tops, lay.total, off - TOP_PAD, view_h, view_h);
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
    let out = area.show_viewport(ui, |ui, viewport| {
        ui.set_min_height(lay.content_h(view_h));
        let origin = ui.max_rect().min;
        let col_left = (origin.x + ((reader.width() - col_w) / 2.0).max(GUTTER)).round();
        let range =
            follow::visible_range(&lay.tops, lay.total, viewport.min.y - TOP_PAD, view_h, 0.0);
        // A kinetic fling can land beyond what was measured above.
        lay.measure(&ctx, doc, range.clone(), 0);
        for i in range {
            let (top, bottom) = lay.block(doc, i);
            let rect = Rect::from_min_max(
                Pos2::new(col_left, origin.y + top),
                Pos2::new(col_left + col_w, origin.y + bottom),
            );
            let resp = ui.interact(rect, ids.with(("para", i)), Sense::CLICK);
            let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
            if resp.clicked() {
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
            let quiet = match kind(doc, i) {
                ParaKind::Body if resp.hovered() => t.text2,
                ParaKind::Body => body,
                ParaKind::Heading if resp.hovered() => t.text,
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
            let world = World {
                snap: crate::data::Snapshot::player_down(Default::default()),
                lib: Default::default(),
                doc: Some(Arc::clone(d)),
                current: cur,
                phase,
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
                        show(ui, st, &world, &tokens, &prefs);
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
    fn missing_kinds_read_as_body() {
        let mut d = doc(vec![ParaKind::Heading]);
        d.texts = vec!["a".to_string(), "b".to_string()].into();
        d.chars = vec![1, 1];
        assert_eq!(kind(&d, 1), ParaKind::Body);
        assert_eq!(space_above(&d, 1), 0.0);
        assert!(estimate(&d, 0, 660.0, 20.0) > estimate(&d, 1, 660.0, 20.0));
    }
}
