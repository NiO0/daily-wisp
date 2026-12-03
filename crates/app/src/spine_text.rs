//! Diary spine titles drawn here, already turned a quarter, as images the spines show pixel for pixel.
//!
//! Slint's GPU renderer draws turned text by resampling its upright glyphs, which smeared every title
//! into bold blobs (checked 19 Nov 2026, also with the spines on whole pixels). These are rasterized
//! with the system's Segoe UI (Georgia for books) at the window's scale, so they stay sharp. Without
//! the font files the spines fall back to Slint's turned text.

use std::collections::HashMap;
use std::sync::OnceLock;

use ab_glyph::{point, Font, FontVec, GlyphId, ScaleFont};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// Which typeface a spine uses.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Face {
    Sans,
    Serif,
}

fn font(face: Face) -> Option<&'static FontVec> {
    static SANS: OnceLock<Option<FontVec>> = OnceLock::new();
    static SERIF: OnceLock<Option<FontVec>> = OnceLock::new();
    let (cell, file) = match face {
        Face::Sans => (&SANS, "segoeui.ttf"),
        Face::Serif => (&SERIF, "georgia.ttf"),
    };
    cell.get_or_init(|| {
        let dir = std::env::var_os("WINDIR").map_or_else(|| "C:\\Windows".into(), std::path::PathBuf::from);
        FontVec::try_from_vec(std::fs::read(dir.join("Fonts").join(file)).ok()?).ok()
    })
    .as_ref()
}

/// What one spine title looks like; the cache key.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Spec {
    pub text: String,
    pub face: Face,
    /// Font size in logical pixels, times 100.
    pub size: u32,
    /// The longest the title may run, in logical pixels; longer ones end in "…".
    pub run: u32,
    pub ink: [u8; 3],
    /// The window's scale factor, times 100.
    pub scale: u32,
}

/// The horizontal glyph run for `text`, its width in pixels.
fn layout(font: &ab_glyph::PxScaleFont<&FontVec>, text: &str) -> (Vec<(GlyphId, f32)>, f32) {
    let mut x = 0.0;
    let mut prev: Option<GlyphId> = None;
    let mut out = Vec::new();
    for c in text.chars() {
        let id = font.glyph_id(c);
        if let Some(p) = prev {
            x += font.kern(p, id);
        }
        out.push((id, x));
        x += font.h_advance(id);
        prev = Some(id);
    }
    (out, x)
}

/// Coverage (0..1) of the title laid out upright: (width, height, rows top to bottom).
fn rasterize(spec: &Spec) -> Option<(usize, usize, Vec<f32>)> {
    let font = font(spec.face)?;
    let scale = spec.scale as f32 / 100.0;
    // Slint's font-size is the em size in logical pixels, like CSS; ab_glyph counts points at 96 dpi.
    let px = font.pt_to_px_scale(spec.size as f32 / 100.0 * scale * 72.0 / 96.0)?;
    let scaled = font.as_scaled(px);
    let max = spec.run as f32 * scale;
    let (mut glyphs, mut width) = layout(&scaled, &spec.text);
    if width > max {
        // Drop characters until the rest plus "…" fits.
        let mut chars: Vec<char> = spec.text.trim_end().chars().collect();
        loop {
            chars.pop();
            let candidate: String = chars.iter().collect::<String>().trim_end().to_string() + "…";
            (glyphs, width) = layout(&scaled, &candidate);
            if width <= max || chars.is_empty() {
                break;
            }
        }
    }
    let ascent = scaled.ascent().ceil();
    let (w, h) = (width.ceil() as usize + 1, (ascent - scaled.descent().floor()) as usize + 1);
    let mut cov = vec![0f32; w * h];
    for (id, x) in glyphs {
        let Some(outline) = font.outline_glyph(id.with_scale_and_position(px, point(x, ascent))) else { continue };
        let b = outline.px_bounds();
        outline.draw(|gx, gy, c| {
            let (x, y) = (gx as i32 + b.min.x as i32, gy as i32 + b.min.y as i32);
            if (0..w as i32).contains(&x) && (0..h as i32).contains(&y) {
                let cell = &mut cov[y as usize * w + x as usize];
                *cell = (*cell + c).min(1.0);
            }
        });
    }
    Some((w, h, cov))
}

/// The title turned a quarter clockwise (read top to bottom, like a book spine), in `ink` on clear.
pub fn render(spec: &Spec) -> Option<Image> {
    let (w, h, cov) = rasterize(spec)?;
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(h as u32, w as u32);
    let [r, g, b] = spec.ink;
    let out = buf.make_mut_slice();
    for y in 0..h {
        for x in 0..w {
            // Upright (x, y) goes to (h - 1 - y, x): the tops of the letters face right.
            let a = (cov[y * w + x] * 255.0).round() as u8;
            out[x * h + (h - 1 - y)] = Rgba8Pixel { r, g, b, a };
        }
    }
    Some(Image::from_rgba8(buf))
}

/// Rendered titles, kept while the diary lives (a few KB each).
#[derive(Default)]
pub struct Cache {
    images: HashMap<Spec, Image>,
}

impl Cache {
    /// The image for `spec`, or an empty one when the font is missing (the spine then draws its own text).
    pub fn get(&mut self, spec: Spec) -> Image {
        if let Some(img) = self.images.get(&spec) {
            return img.clone();
        }
        let img = render(&spec).unwrap_or_default();
        self.images.insert(spec, img.clone());
        img
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(text: &str, run: u32) -> Spec {
        Spec { text: text.into(), face: Face::Sans, size: 1200, run, ink: [255, 255, 255], scale: 100 }
    }

    #[test]
    fn titles_are_turned_and_cut_to_fit() {
        let Some((w, h, cov)) = rasterize(&spec("Hollow Knight", 400)) else { return }; // no system font
        assert!(w > 60 && w < 100, "width {w}");
        assert!((14..=20).contains(&h), "height {h}");
        assert!(cov.iter().any(|c| *c > 0.9));
        // Turned: the image is as tall as the run is long.
        let img = render(&spec("Hollow Knight", 400)).unwrap();
        assert_eq!((img.size().width as usize, img.size().height as usize), (h, w));
        // Too long for the spine: cut, and no longer than the run.
        let (cut, ..) = rasterize(&spec("Frieren: Beyond Journey's End", 80)).unwrap();
        assert!(cut <= 81, "cut width {cut}");
    }
}
