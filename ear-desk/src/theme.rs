//! Looks (Night and Paper), colour tokens, embedded fonts and the base style.
//!
//! Every colour the desk draws comes from [`Tokens`]; views never use literals.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke,
    TextStyle, Vec2,
};
use crate::prefs::Motion;
use serde::{Deserialize, Serialize};

/// The reader's text size, in points, until the person changes it.
pub const READER_PT: f32 = 20.0;
pub const LINE_HEIGHT: f32 = 1.55;
pub const PLAY_SIZE: f32 = 46.0;
pub const CTL_SIZE: f32 = 40.0;
pub const ROW_MIN: f32 = 48.0;
pub const RADIUS: f32 = 8.0;

/// Font family name of Atkinson Hyperlegible Bold.
pub const BOLD: &str = "bold";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Look {
    #[default]
    Night,
    Paper,
}

#[derive(Clone, Copy, Debug)]
pub struct Tokens {
    pub page: Color32,
    pub panel: Color32,
    pub raised: Color32,
    pub line: Color32,
    pub edge: Color32,
    pub text: Color32,
    pub text2: Color32,
    pub dim: Color32,
    pub accent: Color32,
    /// The accent, softened: the loaded row's fill, and the hover fill of
    /// controls outlined in the accent.
    pub accent_soft: Color32,
    pub on_accent: Color32,
    pub lit_fill: Color32,
    pub lit_text: Color32,
    pub danger: Color32,
    pub scrim: Color32,
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

fn scrim(rgb: u32, percent: u32) -> Color32 {
    let a = (percent * 255 + 50) / 100;
    Color32::from_rgba_unmultiplied((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, a as u8)
}

impl Tokens {
    pub fn of(look: Look) -> Tokens {
        match look {
            Look::Night => Tokens {
                page: hex(0x1b1a18),
                panel: hex(0x211f1d),
                raised: hex(0x2b2926),
                line: hex(0x403c37),
                edge: hex(0x6f6a62),
                text: hex(0xe8e4dc),
                text2: hex(0xbdb8af),
                dim: hex(0x8f8a82),
                accent: hex(0x5cc1d6),
                accent_soft: hex(0x1d3a43),
                on_accent: hex(0x0b2a31),
                lit_fill: hex(0x16303a),
                lit_text: hex(0xf4f1ea),
                danger: hex(0xff9d8a),
                scrim: scrim(0x0c0b0a, 72),
            },
            Look::Paper => Tokens {
                page: hex(0xf5f0e4),
                panel: hex(0xece6d8),
                raised: hex(0xfffaf0),
                line: hex(0xd6cdbb),
                edge: hex(0x877f6e),
                text: hex(0x2a2621),
                text2: hex(0x4d463c),
                dim: hex(0x6a6256),
                accent: hex(0x0d6b7d),
                accent_soft: hex(0xcfe5e9),
                on_accent: hex(0xffffff),
                lit_fill: hex(0xd3e8ec),
                lit_text: hex(0x0d2227),
                danger: hex(0xa8321c),
                scrim: scrim(0xf0eadc, 78),
            },
        }
    }
}

fn channel(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(c: Color32) -> f32 {
    0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
}

/// WCAG contrast ratio of two colours (alpha ignored), always at least 1.0.
#[cfg(test)]
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Atkinson Hyperlegible first, then the symbols subset, then egui's defaults.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let faces: [(&str, &'static [u8]); 3] = [
        (
            "atkinson",
            include_bytes!("../assets/AtkinsonHyperlegible-Regular.ttf"),
        ),
        (
            "atkinson-bold",
            include_bytes!("../assets/AtkinsonHyperlegible-Bold.ttf"),
        ),
        ("symbols", include_bytes!("../assets/symbols-subset.ttf")),
    ];
    for (name, bytes) in faces {
        fonts
            .font_data
            .insert(name.into(), FontData::from_static(bytes).into());
    }
    let defaults = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut regular = vec!["atkinson".to_string(), "symbols".to_string()];
    regular.extend(defaults);
    fonts.families.insert(FontFamily::Proportional, regular);
    fonts.families.insert(
        FontFamily::Name(BOLD.into()),
        vec![
            "atkinson-bold".to_string(),
            "symbols".to_string(),
            "atkinson".to_string(),
        ],
    );
    ctx.set_fonts(fonts);
}

/// How long egui's own fades last under a Motion setting: none when Off, at
/// most 0.15 s when Reduced, egui's default when Full.
pub fn animation_time(motion: Motion) -> f32 {
    motion.dur(egui::Style::default().animation_time)
}

/// Ties egui's own fades to the Motion setting. Call whenever it changes.
pub fn apply_motion(ctx: &egui::Context, motion: Motion) {
    let secs = animation_time(motion);
    ctx.all_styles_mut(move |s| s.animation_time = secs);
}

/// Sets text styles, spacing, every visuals colour from the tokens, and the
/// length of egui's own fades from the Motion setting.
pub fn apply(ctx: &egui::Context, t: &Tokens, motion: Motion) {
    let focus = Stroke::new(2.0, t.accent);
    let radius = CornerRadius::same(RADIUS as u8);
    let mut v = if luminance(t.page) < 0.5 {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    let set = |w: &mut egui::style::WidgetVisuals, fill: Color32, edge: Stroke, fg: Color32| {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = edge;
        w.fg_stroke = Stroke::new(1.0, fg);
        w.corner_radius = radius;
        w.expansion = 0.0;
    };
    set(&mut v.widgets.noninteractive, t.panel, Stroke::new(1.0, t.line), t.text);
    set(&mut v.widgets.inactive, t.raised, Stroke::new(1.0, t.edge), t.text);
    set(&mut v.widgets.hovered, t.lit_fill, Stroke::new(1.5, t.accent), t.lit_text);
    set(&mut v.widgets.active, t.lit_fill, focus, t.lit_text);
    set(&mut v.widgets.open, t.raised, Stroke::new(1.0, t.edge), t.text);

    v.selection.bg_fill = t.lit_fill;
    v.selection.stroke = focus;
    v.override_text_color = None;
    v.weak_text_color = Some(t.dim);
    v.hyperlink_color = t.accent;
    v.faint_bg_color = t.panel;
    v.extreme_bg_color = t.raised;
    v.text_edit_bg_color = Some(t.raised);
    v.warn_fg_color = t.danger;
    v.error_fg_color = t.danger;
    v.window_corner_radius = radius;
    v.menu_corner_radius = radius;
    v.window_fill = t.panel;
    v.window_stroke = Stroke::new(1.0, t.edge);
    v.window_shadow = egui::Shadow::NONE;
    v.popup_shadow = egui::Shadow::NONE;
    v.panel_fill = t.page;
    v.text_cursor.stroke = Stroke::new(2.0, t.text);
    // A steady caret: a blinking one would wake an idle desk twice a second
    // while the front door's box holds the focus.
    v.text_cursor.blink = false;

    ctx.all_styles_mut(move |s| {
        s.visuals = v.clone();
        s.text_styles = [
            (TextStyle::Small, FontId::new(13.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(15.0, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(15.0, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(17.0, FontFamily::Name(BOLD.into()))),
            (TextStyle::Monospace, FontId::new(14.0, FontFamily::Monospace)),
        ]
        .into();
        s.spacing.item_spacing = Vec2::new(8.0, 8.0);
        s.spacing.button_padding = Vec2::new(14.0, 9.0);
        s.spacing.interact_size.y = 36.0;
        s.spacing.window_margin = Margin::same(12);
    });
    apply_motion(ctx, motion);
}

/// Lays out `text` with every ASCII digit in a cell as wide as `0`, so
/// changing numbers do not shift their neighbours: each character with its
/// left offset, and the whole size. It lays out each character on its own,
/// so it is meant for short number strings, not prose.
fn tabular_layout(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
) -> (Vec<(f32, std::sync::Arc<egui::Galley>)>, Vec2) {
    let cell = painter.fonts_mut(|f| f.glyph_width(&font, '0'));
    let mut x = 0.0;
    let mut height: f32 = 0.0;
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let g = painter.layout_no_wrap(ch.to_string(), font.clone(), color);
        let digit = ch.is_ascii_digit();
        let w = if digit { cell } else { g.size().x };
        let offset = if digit { (cell - g.size().x) / 2.0 } else { 0.0 };
        height = height.max(g.size().y);
        out.push((x + offset, g));
        x += w;
    }
    (out, Vec2::new(x, height))
}

/// Draws `text` with tabular digits (see [`tabular_layout`]) as a widget.
pub fn tabular(ui: &mut egui::Ui, text: &str, font: FontId, color: Color32) -> egui::Response {
    let (glyphs, size) = tabular_layout(ui.painter(), text, font, color);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        for (x, g) in glyphs {
            ui.painter().galley(egui::pos2(rect.min.x + x, rect.min.y), g, color);
        }
    }
    response
}

/// Paints `text` with tabular digits, its top left at `pos`. Returns its size.
pub fn paint_tabular(painter: &egui::Painter, pos: egui::Pos2, text: &str, font: FontId, color: Color32) -> Vec2 {
    let (glyphs, size) = tabular_layout(painter, text, font, color);
    for (x, g) in glyphs {
        painter.galley(egui::pos2(pos.x + x, pos.y), g, color);
    }
    size
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_glyph(ctx: &egui::Context, ch: char) -> bool {
        // fonts are created from the definitions on the first pass
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        ctx.fonts_mut(|f| f.has_glyph(&FontId::new(20.0, FontFamily::Proportional), ch))
    }

    #[test]
    fn contrast_matches_known_pairs() {
        let (b, w) = (Color32::BLACK, Color32::WHITE);
        assert!((contrast(b, w) - 21.0).abs() < 0.01);
        assert!((contrast(w, b) - 21.0).abs() < 0.01);
        assert!((contrast(w, w) - 1.0).abs() < 0.01);
    }

    #[test]
    fn both_looks_hit_the_contrast_targets() {
        for look in [Look::Night, Look::Paper] {
            let t = Tokens::of(look);
            let at_least = |a, b, min: f32, what: &str| {
                let c = contrast(a, b);
                assert!(c >= min, "{look:?} {what}: {c:.2} < {min}");
            };
            at_least(t.text, t.page, 12.0, "text on page");
            at_least(t.text, t.panel, 11.0, "text on panel");
            at_least(t.text2, t.page, 7.0, "text2 on page");
            at_least(t.text2, t.raised, 4.5, "text2 on raised");
            at_least(t.dim, t.page, 4.5, "dim on page");
            at_least(t.dim, t.panel, 4.5, "dim on panel");
            at_least(t.accent, t.page, 4.5, "accent on page");
            at_least(t.accent, t.panel, 4.5, "accent on panel");
            at_least(t.on_accent, t.accent, 4.5, "on_accent on accent");
            at_least(t.text, t.accent_soft, 7.0, "text on accent_soft");
            at_least(t.text2, t.accent_soft, 4.5, "text2 on accent_soft");
            at_least(t.accent, t.accent_soft, 3.0, "accent marks on accent_soft");
            at_least(t.lit_text, t.lit_fill, 12.0, "lit text on lit fill");
            at_least(t.accent, t.lit_fill, 3.0, "accent bar on lit fill");
            at_least(t.danger, t.page, 4.5, "danger on page");
            at_least(t.edge, t.page, 3.0, "edge on page");
            at_least(t.edge, t.panel, 3.0, "edge on panel");
            // The strip's Shelf button: a raised fill on the page, which
            // hardly shows, so its `edge` border is what marks it.
            at_least(t.edge, t.page, 3.0, "strip Shelf border on page");
            // Dim words take the next token up on a hovered (raised)
            // surface: the Continue card's second line, key caps.
            at_least(t.text2, t.raised, 4.5, "hovered dim words on raised");
        }
    }

    #[test]
    fn egui_fades_follow_the_motion_setting() {
        let default = egui::Style::default().animation_time;
        assert_eq!(animation_time(Motion::Off), 0.0);
        assert_eq!(animation_time(Motion::Reduced), default.min(0.15));
        assert_eq!(animation_time(Motion::Full), default);

        let ctx = egui::Context::default();
        apply(&ctx, &Tokens::of(Look::Night), Motion::Off);
        assert_eq!(ctx.global_style().animation_time, 0.0);
        apply_motion(&ctx, Motion::Full);
        assert_eq!(ctx.global_style().animation_time, default);
    }

    #[test]
    fn embedded_fonts_cover_the_characters_that_were_tofu() {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        // superscript minus, superscript one, right arrow, square root, almost equal
        for ch in ['\u{207B}', '\u{00B9}', '\u{2192}', '\u{221A}', '\u{2248}'] {
            assert!(has_glyph(&ctx, ch), "missing glyph U+{:04X}", ch as u32);
        }
    }
}
