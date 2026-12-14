//! Pure rules for the reader following the voice: when follow is suspended,
//! when it resumes, where the current paragraph is held, when a move snaps,
//! and which paragraphs need laying out. No egui types, so it is testable.
//!
//! All positions are in the scroll area's content coordinates.

use std::ops::Range;

/// Whether the view follows the current paragraph.
#[derive(Default)]
pub struct Follow {
    /// The person scrolled the reader themselves; the view stays put.
    pub suspended: bool,
}

/// Which way the way-back pill points: toward the current paragraph.
#[derive(PartialEq, Debug, Clone, Copy)]
pub enum PillDir {
    Up,
    Down,
}

impl Follow {
    /// Wheel, scrollbar or paging over the reader.
    pub fn user_scrolled(&mut self) {
        self.suspended = true;
    }

    /// The pill, Escape or a click on a paragraph.
    pub fn back(&mut self) {
        self.suspended = false;
    }

    /// Called once a frame with the current paragraph's top and bottom (if
    /// any) and the visible top and bottom. Resumes follow when the current
    /// paragraph is back in view; otherwise says where the pill should point.
    pub fn tick(&mut self, cur: Option<(f32, f32)>, view: (f32, f32)) -> Option<PillDir> {
        if !self.suspended {
            return None;
        }
        let (top, bottom) = cur?;
        if bottom > view.0 && top < view.1 {
            self.suspended = false;
            None
        } else if bottom <= view.0 {
            Some(PillDir::Up)
        } else {
            Some(PillDir::Down)
        }
    }
}

/// Scroll offset that holds a paragraph's top 30 percent down the view.
pub fn anchor_offset(para_top: f32, view_h: f32) -> f32 {
    (para_top - 0.30 * view_h).max(0.0)
}

/// A move farther than one and a half screens, or one that comes hard on the
/// heels of the last, jumps instead of travelling.
pub fn should_snap(distance: f32, view_h: f32, ms_since_last_move: u64) -> bool {
    distance.abs() > 1.5 * view_h || ms_since_last_move < 300
}

/// The smallest run of paragraphs covering `scroll_top - overscan` to
/// `scroll_top + view_h + overscan`. `tops` ascend; `total_h` is the bottom
/// of the last paragraph. Never empty unless `tops` is.
pub fn visible_range(
    tops: &[f32],
    total_h: f32,
    scroll_top: f32,
    view_h: f32,
    overscan: f32,
) -> Range<usize> {
    if tops.is_empty() {
        return 0..0;
    }
    let from = (scroll_top - overscan).min(total_h);
    let to = scroll_top + view_h + overscan;
    let first = tops.partition_point(|&t| t <= from).saturating_sub(1);
    let end = tops.partition_point(|&t| t < to).clamp(first + 1, tops.len());
    first..end
}

/// Where a scroll offset falls: the paragraph whose slot holds it and how
/// far into that slot, as a fraction. `tops` and `slot_h` describe the slots
/// (top and height of each, ascending). Offsets before the first slot give
/// `(0, 0.0)`; offsets past the last give the last at `1.0`.
pub fn place_before(tops: &[f32], slot_h: &[f32], offset: f32) -> (usize, f32) {
    if tops.is_empty() {
        return (0, 0.0);
    }
    let p = tops.partition_point(|&t| t <= offset).saturating_sub(1);
    let h = slot_h[p];
    let frac = if h > 0.0 { (offset - tops[p]) / h } else { 0.0 };
    (p, frac.clamp(0.0, 1.0))
}

/// The offset for a place from [`place_before`], against slots that may have
/// different heights now.
pub fn place_after(tops: &[f32], slot_h: &[f32], p: usize, frac: f32) -> f32 {
    match (tops.get(p), slot_h.get(p)) {
        (Some(top), Some(h)) => top + frac * h,
        _ => tops.last().zip(slot_h.last()).map_or(0.0, |(t, h)| t + h),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pill_appears_only_when_suspended_and_out_of_view() {
        let mut f = Follow::default();
        assert_eq!(f.tick(Some((2000.0, 2100.0)), (0.0, 600.0)), None, "following: no pill");
        f.user_scrolled();
        assert_eq!(f.tick(Some((2000.0, 2100.0)), (0.0, 600.0)), Some(PillDir::Down));
        assert_eq!(f.tick(Some((100.0, 200.0)), (900.0, 1500.0)), Some(PillDir::Up));
        assert!(f.suspended);
        // scrolled back so it overlaps the view by a sliver: follow resumes
        assert_eq!(f.tick(Some((590.0, 700.0)), (0.0, 600.0)), None);
        assert!(!f.suspended);
    }

    #[test]
    fn back_resumes_and_no_document_means_no_pill() {
        let mut f = Follow::default();
        f.user_scrolled();
        assert_eq!(f.tick(None, (0.0, 600.0)), None);
        assert!(f.suspended);
        f.back();
        assert!(!f.suspended);
    }

    #[test]
    fn anchor_sits_thirty_percent_down_and_never_negative() {
        assert_eq!(anchor_offset(1000.0, 600.0), 820.0);
        assert_eq!(anchor_offset(50.0, 600.0), 0.0);
    }

    #[test]
    fn far_jumps_and_rapid_repeats_snap() {
        assert!(!should_snap(400.0, 600.0, 5000));
        assert!(should_snap(1000.0, 600.0, 5000));
        assert!(should_snap(-1000.0, 600.0, 5000));
        assert!(should_snap(100.0, 600.0, 120));
    }

    #[test]
    fn visible_range_covers_the_view_plus_overscan() {
        let tops: Vec<f32> = (0..1000).map(|i| i as f32 * 100.0).collect(); // 1000 paragraphs, 100 tall
        assert_eq!(visible_range(&tops, 100_000.0, 0.0, 600.0, 0.0), 0..6);
        assert_eq!(visible_range(&tops, 100_000.0, 250.0, 600.0, 0.0), 2..9);
        assert_eq!(visible_range(&tops, 100_000.0, 250.0, 600.0, 200.0), 0..11);
        assert_eq!(visible_range(&tops, 100_000.0, 99_900.0, 600.0, 0.0), 999..1000);
        assert_eq!(visible_range(&tops, 100_000.0, 500_000.0, 600.0, 0.0), 999..1000, "scrolled past the end");
        assert_eq!(visible_range(&[], 0.0, 0.0, 600.0, 0.0), 0..0);
    }

    fn slots(heights: &[f32]) -> Vec<f32> {
        let mut y = 0.0;
        heights
            .iter()
            .map(|h| {
                let top = y;
                y += h;
                top
            })
            .collect()
    }

    #[test]
    fn a_place_survives_a_change_of_every_height() {
        let old_h: Vec<f32> = (0..500).map(|i| 60.0 + (i % 7) as f32 * 31.0).collect();
        let new_h: Vec<f32> = (0..500).map(|i| 200.0 + (i % 5) as f32 * 47.0).collect();
        let (old_t, new_t) = (slots(&old_h), slots(&new_h));
        let old_end = old_t[499] + old_h[499];

        // a quarter of the way into paragraph 300
        let off = old_t[300] + 0.25 * old_h[300];
        let (p, frac) = place_before(&old_t, &old_h, off);
        assert_eq!(p, 300);
        assert!((frac - 0.25).abs() < 1e-3);
        let back = place_after(&new_t, &new_h, p, frac);
        assert!((back - (new_t[300] + 0.25 * new_h[300])).abs() < 0.5);
        assert_eq!(place_before(&new_t, &new_h, back).0, 300);

        // the first paragraph, at its very top and before it
        assert_eq!(place_before(&old_t, &old_h, 0.0), (0, 0.0));
        assert_eq!(place_before(&old_t, &old_h, -40.0), (0, 0.0));
        assert_eq!(place_after(&new_t, &new_h, 0, 0.0), 0.0);

        // the last paragraph, half way in
        let (p, frac) = place_before(&old_t, &old_h, old_t[499] + 0.5 * old_h[499]);
        assert_eq!(p, 499);
        let back = place_after(&new_t, &new_h, p, frac);
        assert!((back - (new_t[499] + 0.5 * new_h[499])).abs() < 0.5);

        // past the end: the bottom of the last paragraph, in either table
        assert_eq!(place_before(&old_t, &old_h, old_end + 5000.0), (499, 1.0));
        assert_eq!(place_after(&new_t, &new_h, 499, 1.0), new_t[499] + new_h[499]);

        // a paragraph the new table no longer has, and an empty document
        assert_eq!(place_after(&new_t[..10], &new_h[..10], 300, 0.5), new_t[9] + new_h[9]);
        assert_eq!(place_before(&[], &[], 100.0), (0, 0.0));
        assert_eq!(place_after(&[], &[], 0, 0.5), 0.0);
    }
}
