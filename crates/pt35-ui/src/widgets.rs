//! The pieces every screen is made of, in the Gh0st OS style: flat colour,
//! depth from a darker foot, round corners. Each is a handful of solid fills,
//! so none costs more than the text next to it.

use crate::canvas::Canvas;
use crate::font::Font;
use pt35_common::theme::{Colors, Rgb};

/// How far a raised thing stands off the page.
pub const LIFT: i32 = 2;

/// A box in canvas pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn centre(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }

    /// Smaller by `by` on every side.
    pub const fn inset(&self, by: i32) -> Self {
        Self::new(self.x + by, self.y + by, self.w - 2 * by, self.h - 2 * by)
    }
}

/// The baseline that centres capitals and digits on `centre`.
pub fn baseline(centre: i32, size: f32) -> i32 {
    centre + (size * 0.364).round() as i32
}

pub fn fill(canvas: &mut Canvas, r: Rect, radius: u32, color: Rgb) {
    if r.w > 0 && r.h > 0 {
        canvas.rounded_rect(r.x, r.y, r.w as u32, r.h as u32, radius, color);
    }
}

/// Flat colour standing on a darker foot. The foot is inside the box.
pub fn raised(canvas: &mut Canvas, r: Rect, radius: u32, color: Rgb) {
    fill(
        canvas,
        Rect::new(r.x, r.y + LIFT, r.w, r.h - LIFT),
        radius,
        color.foot(),
    );
    fill(canvas, Rect::new(r.x, r.y, r.w, r.h - LIFT), radius, color);
}

/// A raised card with an outline: a selected tile, a dialog, a popup.
pub fn card(canvas: &mut Canvas, r: Rect, radius: u32, color: Rgb, edge: Rgb) {
    raised(canvas, r, radius, edge);
    fill(
        canvas,
        Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - LIFT - 2),
        radius.saturating_sub(1),
        color,
    );
}

/// The selected row: a lit card, and the accent down its left edge.
pub fn cursor(canvas: &mut Canvas, r: Rect, radius: u32, colors: &Colors) {
    raised(canvas, r, radius, colors.lit());
    let bar = Rect::new(r.x, r.y + r.h / 4, 3, r.h / 2 - LIFT / 2);
    fill(canvas, bar, 1, colors.accent);
}

/// `>` as a shape, `size` tall, centred on `cx`, `cy`.
pub fn chevron(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Rgb) {
    let (cx, cy, half) = (cx as f32, cy as f32, size as f32 / 2.0);
    let tip = (cx + half / 2.0, cy);
    canvas.line((cx - half / 2.0, cy - half), tip, 2.0, color);
    canvas.line(tip, (cx - half / 2.0, cy + half), 2.0, color);
}

pub fn check(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Rgb) {
    let (cx, cy, half) = (cx as f32, cy as f32, size as f32 / 2.0);
    let foot = (cx - half * 0.3, cy + half * 0.7);
    canvas.line((cx - half, cy), foot, 2.5, color);
    canvas.line(foot, (cx + half, cy - half * 0.7), 2.5, color);
}

pub fn cross(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Rgb) {
    let (cx, cy, half) = (cx as f32, cy as f32, size as f32 / 2.0);
    canvas.line((cx - half, cy - half), (cx + half, cy + half), 2.0, color);
    canvas.line((cx - half, cy + half), (cx + half, cy - half), 2.0, color);
}

pub const TOGGLE_W: i32 = 46;

/// An on/off switch with its right edge at `right`.
pub fn toggle(canvas: &mut Canvas, right: i32, centre: i32, on: bool, colors: &Colors) {
    let r = Rect::new(right - TOGGLE_W, centre - 13, TOGGLE_W, 26);
    let (track, knob, x) = if on {
        (colors.accent, colors.accent_fg, r.x + r.w - 13)
    } else {
        (colors.border, colors.muted, r.x + 13)
    };
    fill(canvas, r, 13, track);
    canvas.circle(x, centre, 8, knob);
}

/// A level: a rounded track, the part in use lit. `knob` for one you can move.
pub fn level(canvas: &mut Canvas, r: Rect, percent: i32, knob: bool, lit: Rgb, track: Rgb) {
    let radius = (r.h / 2) as u32;
    fill(canvas, r, radius, track);
    let used = r.w * percent.clamp(0, 100) / 100;
    if used > 0 {
        fill(canvas, Rect::new(r.x, r.y, used.max(r.h), r.h), radius, lit);
    }
    if knob {
        let x = (r.x + used).clamp(r.x + 8, r.x + r.w - 8);
        canvas.circle(x, r.y + r.h / 2, 9, lit);
    }
}

pub const KEYCAP_H: i32 = 26;

pub fn keycap_width(font: &mut Font, text: &str, size: f32) -> i32 {
    (font.measure(text, size) as i32 + 14).max(KEYCAP_H)
}

/// A key as the keyboard has it. Returns its width.
#[allow(clippy::too_many_arguments)]
pub fn keycap(
    canvas: &mut Canvas,
    font: &mut Font,
    text: &str,
    x: i32,
    centre: i32,
    size: f32,
    radius: u32,
    (color, ink): (Rgb, Rgb),
) -> i32 {
    let w = keycap_width(font, text, size);
    let top = centre - KEYCAP_H / 2;
    raised(canvas, Rect::new(x, top, w, KEYCAP_H), radius, color);
    let text_w = font.measure(text, size) as i32;
    let y = baseline(centre - LIFT / 2, size);
    font.draw(canvas, text, x + (w - text_w) / 2, y, size, ink);
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas() -> Canvas {
        let mut canvas = Canvas::new(100, 60);
        canvas.fill(Rgb(0, 0, 0));
        canvas
    }

    #[test]
    fn a_raised_box_stays_inside_its_rect_and_shows_its_foot() {
        let mut canvas = canvas();
        let color = Rgb(200, 100, 50);
        raised(&mut canvas, Rect::new(10, 10, 40, 30), 6, color);
        assert_eq!(canvas.pixel(30, 12), color.to_argb8888());
        assert_eq!(canvas.pixel(30, 39), color.foot().to_argb8888());
        assert_eq!(canvas.pixel(30, 40), 0xff00_0000);
        assert_eq!(canvas.pixel(30, 9), 0xff00_0000);
    }

    #[test]
    fn a_toggle_reads_on_and_off() {
        let colors = Colors::default();
        let (mut on, mut off) = (canvas(), canvas());
        toggle(&mut on, 90, 30, true, &colors);
        toggle(&mut off, 90, 30, false, &colors);
        assert_eq!(on.pixel(56, 30), colors.accent.to_argb8888());
        assert_eq!(off.pixel(80, 30), colors.border.to_argb8888());
    }

    #[test]
    fn a_level_fills_to_its_percent_and_a_full_one_keeps_its_knob_inside() {
        let (lit, track) = (Rgb(255, 0, 0), Rgb(0, 0, 255));
        let mut canvas = canvas();
        let r = Rect::new(10, 27, 80, 6);
        level(&mut canvas, r, 50, false, lit, track);
        assert_eq!(canvas.pixel(40, 30), lit.to_argb8888());
        assert_eq!(canvas.pixel(60, 30), track.to_argb8888());
        level(&mut canvas, r, 100, true, lit, track);
        assert_eq!(canvas.pixel(92, 30), 0xff00_0000);
    }
}
