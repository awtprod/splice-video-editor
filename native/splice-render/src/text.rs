//! A tiny bitmap-text rasteriser for the stats overlay (8×8 public-domain glyphs from the
//! `font8x8` crate), so the proof of concept needs no UI toolkit.

use font8x8::UnicodeFonts;

/// One byte of coverage per pixel.
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Renders lines of text, 8×8 pixels per character with one pixel of spacing between lines.
pub fn render(lines: &[String]) -> Bitmap {
    let cols = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as u32;
    // Rows padded to 4 bytes so the upload needs no repacking on any backend.
    let width = (cols * 8 + 8).div_ceil(4) * 4;
    let height = lines.len() as u32 * 10 + 4;
    let mut pixels = vec![0u8; (width * height) as usize];
    for (row, line) in lines.iter().enumerate() {
        for (col, ch) in line.chars().enumerate() {
            let Some(glyph) = font8x8::BASIC_FONTS.get(ch) else { continue };
            for (gy, bits) in glyph.iter().enumerate() {
                for gx in 0..8 {
                    if bits & (1 << gx) != 0 {
                        let x = 4 + col as u32 * 8 + gx;
                        let y = 2 + row as u32 * 10 + gy as u32;
                        pixels[(y * width + x) as usize] = 255;
                    }
                }
            }
        }
    }
    Bitmap { width, height, pixels }
}

#[cfg(test)]
mod tests {
    #[test]
    fn renders_glyph_pixels() {
        let b = super::render(&["A1".to_string(), "decode 3.2 ms".to_string()]);
        assert_eq!(b.height, 24);
        assert!(b.pixels.iter().filter(|p| **p > 0).count() > 40);
    }
}
