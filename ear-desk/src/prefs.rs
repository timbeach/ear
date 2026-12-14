//! What the desk remembers between launches: look, reading size, motion and
//! the folders last used. Stored by eframe in `<config dir>/ear/desk.ron`,
//! next to egui's own memory (zoom, panel widths).

use crate::theme::Look;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum LineWidth {
    Narrow,
    #[default]
    Medium,
    Wide,
}

impl LineWidth {
    /// Column width in ems of the reader text.
    pub fn em(self) -> f32 {
        match self {
            LineWidth::Narrow => 27.0,
            LineWidth::Medium => 33.0,
            LineWidth::Wide => 40.0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum Motion {
    #[default]
    Full,
    Reduced,
    Off,
}

impl Motion {
    /// Duration to use for an animation that nominally takes `secs`.
    pub fn dur(self, secs: f32) -> f32 {
        match self {
            Motion::Full => secs,
            Motion::Reduced => secs.min(0.15),
            Motion::Off => 0.0,
        }
    }

    /// Whether the reader may scroll smoothly.
    pub fn scrolls(self) -> bool {
        self == Motion::Full
    }
}

#[cfg_attr(not(test), expect(dead_code, reason = "used by remember_dir, which a later task calls"))]
const RECENT_DIRS: usize = 5;

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub look: Look,
    pub reader_pt: f32,
    pub line_width: LineWidth,
    pub motion: Motion,
    pub shelf_open: bool,
    pub last_dir: Option<PathBuf>,
    pub recent_dirs: Vec<PathBuf>,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            look: Look::default(),
            reader_pt: 20.0,
            line_width: LineWidth::default(),
            motion: Motion::default(),
            shelf_open: true,
            last_dir: None,
            recent_dirs: Vec::new(),
        }
    }
}

#[cfg_attr(not(test), expect(dead_code, reason = "views call these in later tasks"))]
impl Prefs {
    pub fn column_width(&self) -> f32 {
        self.reader_pt * self.line_width.em()
    }

    pub fn bump_reader(&mut self, steps: i32) {
        self.reader_pt = (self.reader_pt + 2.0 * steps as f32).clamp(READER_PT_MIN, READER_PT_MAX);
    }

    pub fn remember_dir(&mut self, dir: &Path) {
        self.last_dir = Some(dir.to_path_buf());
        self.recent_dirs.retain(|d| d != dir);
        self.recent_dirs.insert(0, dir.to_path_buf());
        self.recent_dirs.truncate(RECENT_DIRS);
    }
}

/// Reader text sizes the menu offers, in points.
pub const READER_PT_MIN: f32 = 16.0;
pub const READER_PT_MAX: f32 = 32.0;

impl Prefs {
    /// Brings values from a hand-edited file back into range.
    pub fn sanitized(mut self) -> Prefs {
        self.reader_pt = if self.reader_pt.is_finite() {
            self.reader_pt.clamp(READER_PT_MIN, READER_PT_MAX)
        } else {
            Prefs::default().reader_pt
        };
        self
    }
}

/// The zoom range the desk supports; egui's own keys go further.
pub const ZOOM_MIN: f32 = 0.5;
pub const ZOOM_MAX: f32 = 3.0;

/// `zoom` brought into the supported range.
pub fn clamp_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() { zoom.clamp(ZOOM_MIN, ZOOM_MAX) } else { 1.0 }
}

/// The zoom to start with on the very first launch, or `None` to leave it at 1.0.
///
/// `native_ppp` is what the toolkit detected; anything other than 1.0 is a real
/// answer and wins. Otherwise ask the environment, then guess from the monitor.
pub fn first_run_zoom(
    native_ppp: f32,
    env: impl Fn(&str) -> Option<String>,
    monitor_px_width: Option<f32>,
) -> Option<f32> {
    if (native_ppp - 1.0).abs() > 0.01 {
        return None;
    }
    let num = |name: &str| env(name).and_then(|v| v.trim().parse::<f32>().ok());
    if let Some(s) = num("EAR_SCALE").filter(|s| (0.5..=4.0).contains(s)) {
        return Some(s);
    }
    let hinted = [num("GDK_SCALE"), num("QT_SCALE_FACTOR")]
        .into_iter()
        .flatten()
        .fold(f32::MIN, f32::max);
    if hinted > 1.0 {
        return Some(hinted.min(3.0));
    }
    if monitor_px_width.is_some_and(|w| w >= 3200.0) {
        return Some(1.5);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn first_run_zoom_order() {
        assert_eq!(first_run_zoom(2.0, env(&[("GDK_SCALE", "2")]), Some(3840.0)), None);
        assert_eq!(first_run_zoom(1.0, env(&[("EAR_SCALE", "1.75"), ("GDK_SCALE", "2")]), None), Some(1.75));
        assert_eq!(first_run_zoom(1.0, env(&[("EAR_SCALE", "nonsense"), ("GDK_SCALE", "2")]), None), Some(2.0));
        assert_eq!(first_run_zoom(1.0, env(&[("QT_SCALE_FACTOR", "1.5")]), None), Some(1.5));
        assert_eq!(first_run_zoom(1.0, env(&[("GDK_SCALE", "9")]), None), Some(3.0));
        assert_eq!(first_run_zoom(1.0, env(&[("GDK_SCALE", "1")]), Some(3840.0)), Some(1.5));
        assert_eq!(first_run_zoom(1.0, env(&[]), Some(1920.0)), None);
        assert_eq!(first_run_zoom(1.0, env(&[]), None), None);
    }

    #[test]
    fn reader_size_clamps_and_column_follows() {
        let mut p = Prefs::default();
        assert_eq!(p.column_width(), 660.0);
        p.bump_reader(100);
        assert_eq!(p.reader_pt, 32.0);
        p.bump_reader(-100);
        assert_eq!(p.reader_pt, 16.0);
        p.line_width = LineWidth::Wide;
        assert_eq!(p.column_width(), 640.0);
    }

    #[test]
    fn recent_dirs_are_distinct_newest_first_and_capped() {
        let mut p = Prefs::default();
        for d in ["/a", "/b", "/c", "/d", "/e", "/f", "/b"] {
            p.remember_dir(Path::new(d));
        }
        let got: Vec<_> = p.recent_dirs.iter().map(|d| d.to_str().unwrap()).collect();
        assert_eq!(got, ["/b", "/f", "/e", "/d", "/c"]);
        assert_eq!(p.last_dir.as_deref(), Some(Path::new("/b")));
    }

    #[test]
    fn motion_durations() {
        assert_eq!(Motion::Full.dur(0.32), 0.32);
        assert_eq!(Motion::Reduced.dur(0.32), 0.15);
        assert_eq!(Motion::Off.dur(0.32), 0.0);
        assert!(Motion::Full.scrolls() && !Motion::Reduced.scrolls() && !Motion::Off.scrolls());
    }

    #[test]
    fn a_hand_edited_reader_size_comes_back_into_range() {
        let load = |text: &str| ron::from_str::<Prefs>(text).unwrap().sanitized().reader_pt;
        assert_eq!(load("(reader_pt: 400.0)"), 32.0);
        assert_eq!(load("(reader_pt: 2.0)"), 16.0);
        assert_eq!(load("(reader_pt: 22.0)"), 22.0);
    }

    #[test]
    fn zoom_stays_in_the_supported_range() {
        assert_eq!(clamp_zoom(0.2), 0.5);
        assert_eq!(clamp_zoom(5.0), 3.0);
        assert_eq!(clamp_zoom(1.5), 1.5);
        assert_eq!(clamp_zoom(f32::NAN), 1.0);
    }

    #[test]
    fn prefs_from_an_older_file_fill_in_defaults() {
        let p: Prefs = ron::from_str("(look: Paper)").unwrap();
        assert_eq!(p.look, Look::Paper);
        assert_eq!(p.reader_pt, 20.0);
    }
}
