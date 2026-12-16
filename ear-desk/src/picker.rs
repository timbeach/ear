//! Choosing and dropping files: where the picker opens, how it is set up
//! and placed, and where a dropped file goes.

use crate::prefs::Prefs;
use crate::theme::{Tokens, BOLD};
use eframe::egui::{self, Align2, CornerRadius, FontFamily, FontId, Id, LayerId, Order, Stroke, TextStyle, Vec2};
use egui_file_dialog::{DialogState, FileDialog, FileDialogConfig, FileDialogLabels, Filter, OpeningMode};
use std::path::{Path, PathBuf};

/// The filter shown first: the kinds of file ear reads.
const READABLE: &str = "Things ear can read";
const READABLE_EXTENSIONS: [&str; 4] = ["pdf", "md", "markdown", "txt"];

/// Share of the window the picker takes in each direction, and its limits.
const SHARE: f32 = 0.8;
const MAX: Vec2 = Vec2::new(900.0, 640.0);
const MIN: Vec2 = Vec2::new(420.0, 360.0);
/// The window shows at least this much around the picker, in all.
const MARGIN: f32 = 32.0;
/// The picker's corners, as round as the composer sheet's.
const RADIUS: u8 = 14;
/// The height of the picker's buttons. Choose, the primary action, needs
/// 44, and the release sizes Choose, Cancel, the rows, Up and the path
/// segments from the same two style values, so all of them get it.
const CONTROL_H: f32 = 44.0;
/// The title bar's close button is this wide and tall, so it is easy to hit.
const CLOSE_SIZE: f32 = 24.0;
/// Narrower than this, the picker leaves out Recent and Places: beside them
/// its bottom row (Chosen, the filter, Cancel and Choose) would be cut off.
const PLACES_MIN_W: f32 = 400.0;

const DROP_PT: f32 = 27.0;

/// The folder the picker opens in: the one used last time if it is still
/// there, else Documents in the home folder, else the home folder, else `/`.
/// Never the folder the desk was started from.
pub fn initial_dir(prefs: &Prefs, home: Option<&Path>, exists: &dyn Fn(&Path) -> bool) -> PathBuf {
    if let Some(last) = prefs.last_dir.as_deref().filter(|d| exists(d)) {
        return last.to_path_buf();
    }
    match home {
        Some(home) if exists(&home.join("Documents")) => home.join("Documents"),
        Some(home) => home.to_path_buf(),
        None => PathBuf::from("/"),
    }
}

/// The picker's size in a window of `window` points: most of the window,
/// within its limits, and never closer than `MARGIN` to the window's edges.
pub fn sheet_size(window: Vec2) -> Vec2 {
    let fit = |w: f32, lo: f32, hi: f32| (w * SHARE).clamp(lo, hi).min(w - MARGIN).max(0.0).floor();
    Vec2::new(fit(window.x, MIN.x, MAX.x), fit(window.y, MIN.y, MAX.y))
}

/// Whether a picker of `size` has room for Recent and Places beside its list.
pub fn shows_places(size: Vec2) -> bool {
    size.x >= PLACES_MIN_W
}

/// Whether files dropped on the window go in the composer's box. While the
/// picker is open it takes them itself: it opens the dropped file's folder
/// with the file selected.
pub fn drop_stages(picker_open: bool) -> bool {
    !picker_open
}

/// The folder to remember after a pick: the first chosen file's.
pub fn chosen_dir(paths: &[PathBuf]) -> Option<&Path> {
    paths.first().and_then(|p| p.parent()).filter(|d| !d.as_os_str().is_empty())
}

fn window_id() -> Id {
    Id::unique("ear_file_picker")
}

fn is_readable(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| READABLE_EXTENSIONS.iter().any(|r| e.eq_ignore_ascii_case(r)))
}

/// The picker's words, plain and without emoji.
fn labels() -> FileDialogLabels {
    FileDialogLabels {
        title_select_file: "Choose something to listen to".into(),
        heading_places: "Places".into(),
        home_dir: "Home".into(),
        desktop_dir: "Desktop".into(),
        documents_dir: "Documents".into(),
        downloads_dir: "Downloads".into(),
        audio_dir: "Music".into(),
        pictures_dir: "Pictures".into(),
        videos_dir: "Videos".into(),
        selected_file: "Chosen:".into(),
        file_filter_all_files: "All files".into(),
        open_button: "Choose".into(),
        cancel_button: "Cancel".into(),
        ..FileDialogLabels::default()
    }
}

/// The picker, set up once. Where it opens and its Recent folders are set
/// each time it opens; its size and backdrop colour every frame.
pub fn new_dialog() -> FileDialog {
    let config = FileDialogConfig {
        labels: labels(),
        opening_mode: OpeningMode::AlwaysInitialDir,
        as_modal: true,
        title: Some("Choose something to listen to".into()),
        id: Some(window_id()),
        resizable: false,
        movable: false,
        // Words or plain marks only: the dialog's default icons are emoji.
        default_file_icon: "\u{00b7}".into(),
        default_folder_icon: "\u{25b8}".into(),
        parent_directory_icon: "Up".into(),
        show_back_button: false,
        show_forward_button: false,
        show_new_folder_button: false,
        show_path_edit_button: false,
        // Its search field is drawn on a fixed black ground that no look can
        // change; in Paper the typed words would not show at all.
        show_search: false,
        // Its menu holds Reload (F5 still works), hidden files and system
        // files; the button for it would not fit beside the folder path.
        show_menu_button: false,
        // The bar keeps room for Reload when this is on, even with no menu.
        show_reload_button: false,
        show_working_directory_button: false,
        show_pinned_folders: false,
        show_devices: false,
        show_removable_devices: false,
        default_file_filter: Some(READABLE.into()),
        // Hiding its button does not take away its key (Ctrl N), which
        // would start a folder that Enter then makes on disk.
        keybindings: egui_file_dialog::FileDialogKeyBindings {
            new_folder: Vec::new(),
            ..Default::default()
        },
        ..FileDialogConfig::default()
    }
    .add_file_filter(READABLE, Filter::new(is_readable));
    FileDialog::with_config(config)
}

/// Opens the picker in `initial_dir`, with the folders used lately under
/// Recent, to choose one file. Choosing several is left off: in that mode
/// this release ignores a double click on a file, and a double click must
/// choose.
pub fn open(d: &mut FileDialog, prefs: &Prefs, home: Option<&Path>) {
    let cfg = d.config_mut();
    cfg.initial_directory = initial_dir(prefs, home, &|p| p.is_dir());
    cfg.quick_accesses.clear();
    let recent: Vec<&PathBuf> = prefs.recent_dirs.iter().filter(|p| p.is_dir()).collect();
    if !recent.is_empty() {
        let taken = std::mem::take(cfg);
        *cfg = taken.add_quick_access("Recent", |q| {
            for dir in recent {
                let name = dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned());
                q.add_path(&name, dir.clone());
            }
        });
    }
    d.pick_file();
}

pub fn is_open(d: &FileDialog) -> bool {
    matches!(d.state(), DialogState::Open)
}

/// The file chosen, once: the picker is closed after.
pub fn take_chosen(d: &mut FileDialog) -> Option<Vec<PathBuf>> {
    d.take_picked().map(|p| vec![p])
}

/// Draws the open picker centred in the window over a `scrim` backdrop.
/// Clicking the backdrop cancels it, as Escape does.
pub fn show(d: &mut FileDialog, ctx: &egui::Context, t: &Tokens) {
    if !is_open(d) {
        return;
    }
    let size = sheet_size(ctx.content_rect().size());
    let cfg = d.config_mut();
    cfg.default_size = size;
    cfg.min_size = size;
    cfg.max_size = Some(size);
    cfg.show_left_panel = shows_places(size);
    cfg.anchor = Some((Align2::CENTER_CENTER, Vec2::ZERO));
    cfg.modal_overlay_color = t.scrim;

    // A press on the backdrop, read before the picker takes this frame's
    // input. The layer under the pointer is last frame's, so a click that
    // closes one of the picker's own menus is not taken for one.
    let backdrop = LayerId::new(Order::Middle, d.get_window_id().with("modal_overlay"));
    let backdrop_clicked = ctx.input(|i| i.pointer.primary_clicked().then(|| i.pointer.interact_pos()).flatten())
        .is_some_and(|pos| ctx.layer_id_at(pos) == Some(backdrop));

    // The picker draws with the desk's style, changed for this pass only:
    // rounder corners, a larger close button and taller buttons. Buttons
    // are at least `interact_size.y` tall; Up and the path segments are
    // sized from a line of body text and `button_padding.y` above and below
    // it, so the padding is raised to match and they line up.
    let saved = ctx.global_style();
    let body = ctx.fonts_mut(|f| f.row_height(&TextStyle::Body.resolve(&saved)));
    let pad_y = ((CONTROL_H - body) / 2.0).ceil().max(saved.spacing.button_padding.y);
    ctx.global_style_mut(|s| {
        // The release draws the chosen file's name in the selection fill
        // colour on the panel, which the desk keeps faint. Here the chosen
        // row is filled with the accent instead, its words in `on_accent`,
        // and so the name below reads in the accent on the panel.
        s.visuals.selection.bg_fill = t.accent;
        s.visuals.selection.stroke = Stroke::new(s.visuals.selection.stroke.width, t.on_accent);
        s.visuals.window_corner_radius = CornerRadius::same(RADIUS);
        s.spacing.icon_width = CLOSE_SIZE;
        s.spacing.interact_size.y = CONTROL_H;
        s.spacing.button_padding.y = pad_y;
    });
    d.update(ctx);
    ctx.set_global_style(saved);

    if backdrop_clicked && is_open(d) {
        // The release has no way to cancel from outside: start afresh,
        // keeping what it remembers between openings.
        let storage = d.storage_mut().clone();
        *d = new_dialog().storage(storage);
    }
}

/// While files are dragged over the window, covers it with the backdrop and
/// says what dropping does. Draws nothing, and costs nothing, otherwise.
pub fn drop_overlay(ctx: &egui::Context, t: &Tokens) {
    if ctx.input(|i| i.raw.hovered_files.is_empty()) {
        return;
    }
    let rect = ctx.content_rect();
    let painter = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::unique("ear_drop_overlay")));
    painter.rect_filled(rect, 0.0, t.scrim);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        "Drop to listen",
        FontId::new(DROP_PT, FontFamily::Name(BOLD.into())),
        t.text,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::Prefs;
    use std::path::Path;

    #[test]
    fn picker_opens_somewhere_sensible() {
        let home = Path::new("/home/u");
        let mut p = Prefs::default();
        let has = |set: &'static [&'static str]| move |q: &Path| set.contains(&q.to_str().unwrap());
        assert_eq!(initial_dir(&p, Some(home), &has(&["/home/u", "/home/u/Documents"])), Path::new("/home/u/Documents"));
        assert_eq!(initial_dir(&p, Some(home), &has(&["/home/u"])), Path::new("/home/u"));
        p.last_dir = Some("/data/books".into());
        assert_eq!(initial_dir(&p, Some(home), &has(&["/data/books", "/home/u/Documents"])), Path::new("/data/books"));
        assert_eq!(initial_dir(&p, Some(home), &has(&["/home/u/Documents"])), Path::new("/home/u/Documents"),
                   "a remembered folder that has gone away is skipped");
        assert_eq!(initial_dir(&Prefs::default(), None, &has(&[])), Path::new("/"));
    }

    #[test]
    fn the_picker_takes_most_of_the_window_within_limits() {
        let at = |w: f32, h: f32| sheet_size(Vec2::new(w, h));
        assert_eq!(at(1100.0, 750.0), Vec2::new(880.0, 600.0), "80 percent each way");
        assert_eq!(at(1920.0, 1080.0), Vec2::new(900.0, 640.0), "capped");
        assert_eq!(at(520.0, 750.0), Vec2::new(420.0, 600.0), "never narrower than 420");
        assert_eq!(at(600.0, 400.0), Vec2::new(480.0, 360.0), "never shorter than 360");
        assert_eq!(at(400.0, 380.0), Vec2::new(368.0, 348.0), "the window's edges win over the minimum");
    }

    #[test]
    fn a_narrow_picker_leaves_out_places() {
        assert!(shows_places(sheet_size(Vec2::new(520.0, 750.0))), "a 520 point window has room");
        assert!(!shows_places(sheet_size(Vec2::new(360.0, 700.0))), "a 360 point window does not");
    }

    #[test]
    fn drops_go_in_the_box_unless_the_picker_is_open() {
        assert!(drop_stages(false), "with the picker closed, a drop goes in the box");
        assert!(!drop_stages(true), "the open picker takes a drop itself");
    }

    #[test]
    fn the_folder_remembered_is_the_first_chosen_files() {
        let paths = vec![PathBuf::from("/data/books/a.pdf"), PathBuf::from("/other/b.md")];
        assert_eq!(chosen_dir(&paths), Some(Path::new("/data/books")));
        assert_eq!(chosen_dir(&[]), None);
        assert_eq!(chosen_dir(&[PathBuf::from("a.pdf")]), None, "no folder to remember");
    }

    #[test]
    fn the_readable_filter_ignores_case() {
        for ok in ["/x/a.pdf", "/x/B.PDF", "/x/notes.md", "/x/n.Markdown", "/x/t.txt"] {
            assert!(is_readable(Path::new(ok)), "{ok}");
        }
        for no in ["/x/photo.png", "/x/noext", "/x/a.pdf.zip"] {
            assert!(!is_readable(Path::new(no)), "{no}");
        }
    }
}
