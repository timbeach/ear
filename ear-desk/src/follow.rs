//! Pure rules for the reader following the voice: when follow is suspended,
//! when it resumes, where the current paragraph is held, when a move snaps,
//! and which paragraphs need laying out. No egui types, so it is testable.
//!
//! All positions are in the scroll area's content coordinates.

use std::ops::Range;

/// Whether the view follows the current paragraph.
#[cfg_attr(not(test), expect(dead_code, reason = "the reader view uses it in the next commit"))]
#[derive(Default)]
pub struct Follow {
    /// The person scrolled the reader themselves; the view stays put.
    pub suspended: bool,
}

/// Which way the way-back pill points: toward the current paragraph.
#[cfg_attr(not(test), expect(dead_code, reason = "the reader view uses it in the next commit"))]
#[derive(PartialEq, Debug, Clone, Copy)]
pub enum PillDir {
    Up,
    Down,
}

#[cfg_attr(not(test), expect(dead_code, reason = "the reader view uses it in the next commit"))]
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
#[cfg_attr(not(test), expect(dead_code, reason = "the reader view uses it in the next commit"))]
pub fn anchor_offset(para_top: f32, view_h: f32) -> f32 {
    (para_top - 0.30 * view_h).max(0.0)
}

/// A move farther than one and a half screens, or one that comes hard on the
/// heels of the last, jumps instead of travelling.
#[cfg_attr(not(test), expect(dead_code, reason = "the reader view uses it in the next commit"))]
pub fn should_snap(distance: f32, view_h: f32, ms_since_last_move: u64) -> bool {
    distance.abs() > 1.5 * view_h || ms_since_last_move < 300
}

/// The smallest run of paragraphs covering `scroll_top - overscan` to
/// `scroll_top + view_h + overscan`. `tops` ascend; `total_h` is the bottom
/// of the last paragraph. Never empty unless `tops` is.
#[cfg_attr(not(test), expect(dead_code, reason = "the reader view uses it in the next commit"))]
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
}
