//! Icons drawn with the painter, so they stay crisp at every zoom and never
//! fall back to an emoji font. Each one is designed on an 18 unit square (the
//! mockup's SVG grid) and scaled to fit the middle of `rect`.

use eframe::egui::{
    emath::GuiRounding, pos2, Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2,
};

/// Grid units on a side.
const UNITS: f32 = 18.0;
/// Width of a drawn line, in grid units.
const LINE: f32 = 1.8;

/// Maps grid units into a square in the middle of a rect, on whole pixels.
struct Grid {
    origin: Pos2,
    unit: f32,
    ppp: f32,
}

impl Grid {
    fn new(painter: &Painter, rect: Rect) -> Grid {
        let ppp = painter.pixels_per_point();
        let side = rect.width().min(rect.height());
        let origin = (rect.center() - Vec2::splat(side / 2.0)).round_to_pixels(ppp);
        Grid { origin, unit: side / UNITS, ppp }
    }

    /// A grid point, snapped to the nearest pixel corner.
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.free(x, y).round_to_pixels(self.ppp)
    }

    /// A grid point as is, for lines whose ends need not sit on pixels.
    fn free(&self, x: f32, y: f32) -> Pos2 {
        pos2(self.origin.x + x * self.unit, self.origin.y + y * self.unit)
    }

    fn bar(&self, painter: &Painter, (x0, y0): (f32, f32), (x1, y1): (f32, f32), color: Color32) {
        painter.rect_filled(Rect::from_min_max(self.at(x0, y0), self.at(x1, y1)), 0.0, color);
    }

    fn triangle(&self, painter: &Painter, points: [(f32, f32); 3], color: Color32) {
        let points = points.iter().map(|&(x, y)| self.at(x, y)).collect();
        painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
    }

    fn stroke(&self, color: Color32) -> Stroke {
        Stroke::new(LINE * self.unit, color)
    }

    fn line(&self, painter: &Painter, points: &[(f32, f32)], color: Color32) {
        let points = points.iter().map(|&(x, y)| self.free(x, y)).collect();
        painter.add(Shape::line(points, self.stroke(color)));
    }
}

/// A right-pointing triangle. Its box is centred, then moved right by about
/// 6 percent: a triangle's weight sits left of its box, so this looks centred.
pub fn play(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    let shift = 0.06 * UNITS;
    g.triangle(
        painter,
        [(4.5 + shift, 3.5), (4.5 + shift, 14.5), (13.5 + shift, 9.0)],
        color,
    );
}

/// Two upright bars.
pub fn pause(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    g.bar(painter, (5.0, 3.5), (8.0, 14.5), color);
    g.bar(painter, (10.0, 3.5), (13.0, 14.5), color);
}

/// A bar and a left-pointing triangle: back one paragraph.
pub fn prev_para(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    g.bar(painter, (3.0, 3.5), (5.0, 14.5), color);
    g.triangle(painter, [(15.0, 3.5), (15.0, 14.5), (6.5, 9.0)], color);
}

/// A right-pointing triangle and a bar: the next paragraph.
pub fn next_para(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    g.bar(painter, (13.0, 3.5), (15.0, 14.5), color);
    g.triangle(painter, [(3.0, 3.5), (3.0, 14.5), (11.5, 9.0)], color);
}

/// A loudspeaker with one sound wave, in outline.
pub fn speaker(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    let body = [(3.0, 7.0), (3.0, 11.0), (6.0, 11.0), (10.0, 14.0), (10.0, 4.0), (6.0, 7.0)];
    let body = body.iter().map(|&(x, y)| g.free(x, y)).collect();
    painter.add(Shape::closed_line(body, g.stroke(color)));
    // The wave: an arc of radius 4 through (13, 6.5) and (13, 11.5).
    let (cx, cy, r) = (13.0 - (16.0f32 - 6.25).sqrt(), 9.0, 4.0);
    let reach = (2.5f32 / r).asin();
    let wave: Vec<(f32, f32)> = (0..=8)
        .map(|i| {
            let a = -reach + 2.0 * reach * i as f32 / 8.0;
            (cx + r * a.cos(), cy + r * a.sin())
        })
        .collect();
    g.line(painter, &wave, color);
}

/// An arrow pointing up.
pub fn arrow_up(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    g.line(painter, &[(9.0, 15.0), (9.0, 3.0)], color);
    g.line(painter, &[(4.0, 8.0), (9.0, 3.0), (14.0, 8.0)], color);
}

/// A warning: a triangle in outline with an exclamation mark inside.
pub fn warning(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    let edge = [(9.0, 2.0), (16.6, 15.6), (1.4, 15.6)];
    let edge = edge.iter().map(|&(x, y)| g.free(x, y)).collect();
    painter.add(Shape::closed_line(edge, g.stroke(color)));
    g.line(painter, &[(9.0, 6.8), (9.0, 10.6)], color);
    g.bar(painter, (8.1, 12.2), (9.9, 14.0), color);
}

/// A cross: close.
pub fn close(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    g.line(painter, &[(4.0, 4.0), (14.0, 14.0)], color);
    g.line(painter, &[(14.0, 4.0), (4.0, 14.0)], color);
}

/// An arrow pointing down.
pub fn arrow_down(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    g.line(painter, &[(9.0, 3.0), (9.0, 15.0)], color);
    g.line(painter, &[(4.0, 10.0), (9.0, 15.0), (14.0, 10.0)], color);
}

/// A plus: new.
pub fn plus(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    g.line(painter, &[(9.0, 3.0), (9.0, 15.0)], color);
    g.line(painter, &[(3.0, 9.0), (15.0, 9.0)], color);
}

/// A clipboard in outline: paste.
pub fn clipboard(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    let board = Rect::from_min_max(g.free(4.0, 3.5), g.free(14.0, 15.5));
    let round = CornerRadius::same((1.5 * g.unit).round() as u8);
    painter.rect_stroke(board, round, g.stroke(color), StrokeKind::Middle);
    g.line(painter, &[(7.0, 3.5), (7.0, 2.0), (11.0, 2.0), (11.0, 3.5)], color);
}

/// A folder in outline, its tab on the left: open a file.
pub fn folder(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    let edge = [
        (3.5, 4.5), (7.5, 4.5), (9.0, 6.5), (14.5, 6.5), (15.5, 7.5),
        (15.5, 13.5), (14.5, 14.5), (3.5, 14.5), (2.5, 13.5), (2.5, 5.5),
    ];
    let edge = edge.iter().map(|&(x, y)| g.free(x, y)).collect();
    painter.add(Shape::closed_line(edge, g.stroke(color)));
}

/// Three lines, one above another: the shelf.
pub fn list(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    for y in [5.0, 9.0, 13.0] {
        g.line(painter, &[(3.0, y), (15.0, y)], color);
    }
}

/// Three dots in a row: more.
pub fn more(painter: &Painter, rect: Rect, color: Color32) {
    let g = Grid::new(painter, rect);
    for x in [3.5, 9.0, 14.5] {
        painter.circle_filled(g.free(x, 9.0), 1.6 * g.unit, color);
    }
}

/// Three upright bars standing on one line: sound is playing. `heights`
/// are each bar's share of the full height, 0 to 1, left to right.
pub fn level(painter: &Painter, rect: Rect, color: Color32, heights: [f32; 3]) {
    let g = Grid::new(painter, rect);
    let (bottom, top) = (15.0, 3.0);
    for (i, h) in heights.iter().enumerate() {
        let x = 3.5 + 4.5 * i as f32;
        let y = bottom - (bottom - top) * h.clamp(0.1, 1.0);
        g.bar(painter, (x, y), (x + 3.0, bottom), color);
    }
}
