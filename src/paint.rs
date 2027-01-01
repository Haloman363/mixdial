//! Draws the dial and the popup. Every shape is a distance function, which gives smooth edges at any scale.
use std::f32::consts::TAU;

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};

const WHITE: u32 = 0xf2f3fa;

/// An RGBA picture with premultiplied alpha. Coordinates are in logical pixels.
#[derive(Clone)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    scale: f32,
}

/// What the dial and the popup show: game first, then chat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mix {
    pub values: [u32; 2],
    pub muted: [bool; 2],
    pub colors: [u32; 2],
}

impl Mix {
    pub fn label(&self) -> String {
        let [game, chat] = self.values;
        match game.cmp(&chat) {
            std::cmp::Ordering::Equal => "Balanced".into(),
            std::cmp::Ordering::Greater => format!("Game +{}", game - chat),
            std::cmp::Ordering::Less => format!("Chat +{}", chat - game),
        }
    }

    fn alpha(&self, side: usize) -> f32 {
        if self.muted[side] { 0.25 } else { 1.0 }
    }
}

fn capsule(x: f32, y: f32, a: (f32, f32), b: (f32, f32), r: f32) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = ((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy).max(1e-6);
    let t = t.clamp(0.0, 1.0);
    let (x, y) = (x - a.0 - t * dx, y - a.1 - t * dy);
    (x * x + y * y).sqrt() - r
}

impl Canvas {
    pub fn new(width: f32, height: f32, scale: f32) -> Self {
        let (width, height) = ((width * scale).round() as u32, (height * scale).round() as u32);
        Canvas { width, height, pixels: vec![0; (width * height * 4) as usize], scale }
    }

    fn blend(&mut self, x: u32, y: u32, color: u32, alpha: f32) {
        let at = ((y * self.width + x) * 4) as usize;
        let [_, r, g, b] = color.to_be_bytes();
        for (old, new) in self.pixels[at..at + 4].iter_mut().zip([r, g, b, 255]) {
            *old = (new as f32 * alpha + *old as f32 * (1.0 - alpha) + 0.5) as u8;
        }
    }

    /// Fill where `distance` is negative. Only looks inside the box left, top, right, bottom.
    fn fill(&mut self, area: [f32; 4], color: u32, alpha: f32, distance: impl Fn(f32, f32) -> f32) {
        let s = self.scale;
        let [left, top] = [area[0], area[1]].map(|v| (v * s - 1.0).max(0.0) as u32);
        let right = ((area[2] * s + 1.0).ceil() as u32).min(self.width);
        let bottom = ((area[3] * s + 1.0).ceil() as u32).min(self.height);
        for y in top..bottom {
            for x in left..right {
                let cover = 0.5 - distance((x as f32 + 0.5) / s, (y as f32 + 0.5) / s) * s;
                if cover > 0.0 {
                    self.blend(x, y, color, cover.min(1.0) * alpha);
                }
            }
        }
    }

    fn line(&mut self, a: (f32, f32), b: (f32, f32), width: f32, color: u32, alpha: f32) {
        let r = width / 2.0;
        let area = [a.0.min(b.0) - r, a.1.min(b.1) - r, a.0.max(b.0) + r, a.1.max(b.1) + r];
        self.fill(area, color, alpha, |x, y| capsule(x, y, a, b, r));
    }

    /// An arc with round ends from `start`, clockwise for a positive `sweep`. In degrees, 0 is to the right.
    #[allow(clippy::too_many_arguments)]
    fn arc(&mut self, center: (f32, f32), r: f32, start: f32, sweep: f32, width: f32, color: u32, alpha: f32) {
        let middle = (start + sweep / 2.0).to_radians();
        let half = sweep.abs().to_radians() / 2.0;
        let end = (r * half.cos(), r * half.sin());
        let (sin, cos) = middle.sin_cos();
        let (end_cos, end_sin) = (half.cos(), half.sin());
        let reach = r + width / 2.0;
        let area = [center.0 - reach, center.1 - reach, center.0 + reach, center.1 + reach];
        self.fill(area, color, alpha, |x, y| {
            let (x, y) = (x - center.0, y - center.1);
            // turn the arc's middle to the right; both halves are then the same
            let (x, y) = (x * cos + y * sin, (y * cos - x * sin).abs());
            let (dx, dy) = (x - end.0, y - end.1);
            // on the arc's side of the line to its end? Holds for sweeps up to 180 degrees
            let beside = y * end_cos <= x * end_sin;
            let to_line = if beside { ((x * x + y * y).sqrt() - r).abs() } else { (dx * dx + dy * dy).sqrt() };
            to_line - width / 2.0
        });
    }

    /// The dial from the logo.
    pub fn dial(&mut self, center: (f32, f32), r: f32, width: f32, mix: &Mix) {
        // game fills the left half upward, chat mirrors it on the right
        for (side, start, sweep) in [(0, 100.0, 160.0), (1, 80.0, -160.0)] {
            self.arc(center, r, start, sweep, width, WHITE, 0.10);
            if mix.values[side] > 0 {
                let sweep = sweep * mix.values[side].min(100) as f32 / 100.0;
                self.arc(center, r, start, sweep, width, mix.colors[side], mix.alpha(side));
            }
        }
        // the knob; its pointer leans toward the louder side
        let knob = r * 0.49;
        self.line(center, center, knob * 2.0, 0xf4f5fb, 1.0);
        let lean = (mix.values[1] as f32 - mix.values[0] as f32) * 1.35;
        let angle = (lean / 360.0 - 0.25) * TAU;
        let tip = (center.0 + knob * 0.79 * angle.cos(), center.1 + knob * 0.79 * angle.sin());
        self.line(center, tip, knob * 0.32, 0x171a27, 1.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, font: &FontRef, x: f32, y: f32, text: &str, size: f32, color: u32, right: bool) {
        let size = size * self.scale;
        let font = font.as_scaled(PxScale::from(size * font.height_unscaled() / font.units_per_em().unwrap_or(1000.0)));
        let mut pen = x * self.scale;
        if right {
            pen -= text.chars().map(|c| font.h_advance(font.glyph_id(c))).sum::<f32>();
        }
        let mut last = None;
        for c in text.chars() {
            let id = font.glyph_id(c);
            pen += last.map_or(0.0, |last| font.kern(last, id));
            last = Some(id);
            let glyph = id.with_scale_and_position(font.scale(), ab_glyph::point(pen, y * self.scale));
            pen += font.h_advance(id);
            let Some(outline) = font.outline_glyph(glyph) else { continue };
            let at = outline.px_bounds().min;
            outline.draw(|dx, dy, cover| {
                let (x, y) = (at.x as i32 + dx as i32, at.y as i32 + dy as i32);
                if (0..self.width as i32).contains(&x) && (0..self.height as i32).contains(&y) {
                    self.blend(x as u32, y as u32, color, cover.min(1.0));
                }
            });
        }
    }
}

pub const POPUP_SIZE: (f32, f32) = (380.0, 124.0);

/// The popup's empty card, to draw on a copy of it.
pub fn card(scale: f32) -> Canvas {
    let (w, h) = POPUP_SIZE;
    let mut canvas = Canvas::new(w, h, scale);
    let card = |inset: f32| {
        move |x: f32, y: f32| {
            let r = 26.0 - inset;
            let (dx, dy) = ((x - w / 2.0).abs() - w / 2.0 + inset + r, (y - h / 2.0).abs() - h / 2.0 + inset + r);
            dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r
        }
    };
    canvas.fill([0.0, 0.0, w, h], 0x252838, 1.0, card(0.0));
    let inside = card(1.5);
    for (i, pixel) in canvas.pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % canvas.width, i as u32 / canvas.width);
        let cover = 0.5 - inside((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale) * scale;
        for (old, new) in pixel.iter_mut().zip([0x13, 0x15, 0x20, 0xf5]) {
            *old = (*old as f32 + (new as f32 - *old as f32) * cover.clamp(0.0, 1.0)) as u8; // #141621 at 96%
        }
    }
    canvas
}

/// The dial, the balance and both levels on a dark card.
pub fn popup(card: &Canvas, mix: &Mix) -> Canvas {
    let (w, h) = POPUP_SIZE;
    let mut canvas = card.clone();
    canvas.dial((64.0, h / 2.0), 38.0, 8.0, mix);

    let font = FontRef::try_from_slice(include_bytes!("../data/popup-font.ttf")).expect("the built-in font is valid");
    let (left, right) = (126.0, w - 24.0);
    canvas.text(&font, left, 42.0, &mix.label(), 23.0, WHITE, false);
    for (side, y) in [(0, 68.0), (1, 94.0)] {
        let (value, color) = (mix.values[side], mix.colors[side]);
        canvas.text(&font, left, y + 5.0, crate::settings::LABELS[side], 13.0, color, false);
        let level = if mix.muted[side] { "muted".into() } else { format!("{value}%") };
        canvas.text(&font, right, y + 5.0, &level, 13.0, color, true);
        let (start, end) = (left + 50.0, right - 56.0);
        canvas.line((start, y), (end, y), 6.0, WHITE, 0.10);
        if value > 0 {
            let end = start + (end - start) * value.min(100) as f32 / 100.0;
            canvas.line((start, y), (end, y), 6.0, color, mix.alpha(side));
        }
    }
    canvas
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIX: Mix = Mix { values: [100, 40], muted: [false; 2], colors: [0x8c6bff, 0x2ee6a6] };

    #[test]
    fn labels() {
        assert_eq!(MIX.label(), "Game +60");
        assert_eq!(Mix { values: [40, 100], ..MIX }.label(), "Chat +60");
        assert_eq!(Mix { values: [7, 7], ..MIX }.label(), "Balanced");
    }

    #[test]
    fn popup_shows_every_state() {
        let states = [MIX, Mix { values: [0, 100], ..MIX }, Mix { muted: [true, false], ..MIX }];
        let frames = states.map(|mix| popup(&card(1.5), &mix).pixels);
        assert!(frames[0] != frames[1] && frames[0] != frames[2]);
        assert_eq!(frames[0][..4], [0; 4]); // round corners
        // premultiplied: no color is brighter than its alpha
        assert!(frames.iter().all(|f| f.as_chunks::<4>().0.iter().all(|p| p[0].max(p[1]).max(p[2]) <= p[3])));
    }

    #[test]
    fn font_has_every_letter() {
        let font = FontRef::try_from_slice(include_bytes!("../data/popup-font.ttf")).unwrap();
        for c in "Balanced Game Chat muted +%0123456789".chars() {
            assert_ne!(font.glyph_id(c).0, 0, "{c}");
        }
    }
}
