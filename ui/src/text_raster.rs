use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use std::fs;
use std::process::Command;

/// Fixed desktop/IDE baseline CSS size (never scaled as a legibility crutch).
pub const BASE_CSS_PX: f32 = 16.0;

pub const SAMPLE_TEXT: &str = "\
Adaptive optics relieve uncorrected ghosting without zooming text. Compare thin stems \
in pairs like rn vs m, Il1 vs 0O, and c vs e across each line.\n\n\
fn clamp_detail(d: f32, limit: f32) -> f32 {\n    d.clamp(-limit, limit)\n}\n\n\
Notice whether vertical or horizontal letter strokes show faint offset shadows when you \
relax focus at your normal reading distance. Use Space anytime to toggle raw vs filtered.";

pub const BLIND_SAMPLES: &[&str] = &[
    "Modern documentation mixes dense prose with identifiers like min_pct, max_pct, and \
    letter_spacing_em. Look closely at Il1, 0O, rn, and m for doubling or halo bleed.",
    "Reading black strokes on bright white paper creates veiling glare inside the eye. \
    Soft dark slate (#16181D) with off-white ink (#D6DAE2) suppresses stray light scatter.",
    "Directional edge emphasis targets the single axis of your refractive smear while \
    clamping bright overshoot so letters stay sharp without neon halos.",
];

#[derive(Debug, Clone, PartialEq)]
pub struct RasterConfig {
    pub width: u32,
    pub height: u32,
    pub css_px: f32,
    pub scale_factor: f32,
    pub letter_spacing_em: f32,
    pub bg_rgb: [u8; 3],
    pub fg_rgb: [u8; 3],
}

pub fn load_system_font() -> Option<FontVec> {
    let candidates = [
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = fs::read(path) {
            if let Ok(font) = FontVec::try_from_vec(bytes) {
                return Some(font);
            }
        }
    }
    if let Ok(out) = Command::new("fc-match")
        .args(["sans", "-f", "%{file}"])
        .output()
    {
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !p.is_empty() {
            if let Ok(bytes) = fs::read(p) {
                if let Ok(font) = FontVec::try_from_vec(bytes) {
                    return Some(font);
                }
            }
        }
    }
    None
}

pub fn parse_hex_rgb(hex: &str) -> [u8; 3] {
    let t = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if t.len() == 6 && t.is_ascii() {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&t[0..2], 16),
            u8::from_str_radix(&t[2..4], 16),
            u8::from_str_radix(&t[4..6], 16),
        ) {
            return [r, g, b];
        }
    }
    [22, 24, 29]
}

pub fn rasterize_paragraph(font: &FontVec, text: &str, cfg: &RasterConfig) -> Vec<u8> {
    let w = cfg.width.max(1) as usize;
    let h = cfg.height.max(1) as usize;
    let mut buf = vec![0u8; w * h * 4];
    for px in buf.chunks_exact_mut(4) {
        px[0] = cfg.bg_rgb[0];
        px[1] = cfg.bg_rgb[1];
        px[2] = cfg.bg_rgb[2];
        px[3] = 255;
    }

    let scale_factor = cfg.scale_factor.max(1.0);
    // ab_glyph PxScale sets (ascent - descent), NOT em size. Convert CSS em px using font metrics
    // so NotoSans (height/UPM = 1.362) renders at true desktop/IDE physical size instead of 36% smaller.
    let em_px = cfg.css_px.max(10.0) * scale_factor;
    let upm = font.units_per_em().unwrap_or(1000.0);
    let scale = PxScale::from(em_px * (font.height_unscaled() / upm));
    let scaled = font.as_scaled(scale);
    let tracking_px = cfg.letter_spacing_em.max(0.0) * em_px;
    let pad_x = 18.0_f32 * scale_factor;
    let pad_y = 18.0_f32 * scale_factor;
    let max_x = (w as f32) - pad_x;
    let line_height = (scaled.ascent() - scaled.descent() + scaled.line_gap()).max(em_px * 1.25) * 1.15;

    let mut cursor_y = pad_y + scaled.ascent();

    for paragraph in text.split('\n') {
        if paragraph.is_empty() {
            cursor_y += line_height * 0.7;
            continue;
        }
        let mut cursor_x = pad_x;
        let leading_spaces = paragraph.len() - paragraph.trim_start_matches(' ').len();
        if leading_spaces > 0 {
            let sp = scaled.h_advance(scaled.glyph_id(' '));
            cursor_x += (leading_spaces as f32) * (sp + 1.5 * tracking_px);
        }

        for word in paragraph.split_whitespace() {
            let word_w: f32 = word
                .chars()
                .map(|ch| scaled.h_advance(scaled.glyph_id(ch)) + tracking_px)
                .sum();
            if cursor_x > pad_x && cursor_x + word_w > max_x {
                cursor_x = pad_x;
                cursor_y += line_height;
            }
            if cursor_y - scaled.descent() > h as f32 {
                break;
            }

            for ch in word.chars() {
                let id = scaled.glyph_id(ch);
                let glyph = id.with_scale_and_position(scale, ab_glyph::point(cursor_x, cursor_y));
                if let Some(outlined) = font.outline_glyph(glyph) {
                    let bounds = outlined.px_bounds();
                    outlined.draw(|gx, gy, cov| {
                        let px = bounds.min.x as i32 + gx as i32;
                        let py = bounds.min.y as i32 + gy as i32;
                        if px >= 0 && px < w as i32 && py >= 0 && py < h as i32 {
                            let idx = (py as usize * w + px as usize) * 4;
                            let a = cov.clamp(0.0, 1.0);
                            for c in 0..3 {
                                let bg = buf[idx + c] as f32;
                                let fg = cfg.fg_rgb[c] as f32;
                                buf[idx + c] = (bg + (fg - bg) * a).round().clamp(0.0, 255.0) as u8;
                            }
                            buf[idx + 3] = 255;
                        }
                    });
                }
                cursor_x += scaled.h_advance(id) + tracking_px;
            }

            let sp = scaled.h_advance(scaled.glyph_id(' '));
            cursor_x += sp + 1.5 * tracking_px;
        }
        cursor_y += line_height;
    }

    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_16px_hidpi_text_and_widens_with_tracking() {
        let Some(font) = load_system_font() else {
            return;
        };
        let bg = [245, 245, 245];
        let fg = [24, 24, 24];
        let tight = rasterize_paragraph(
            &font,
            "ClearView optical tracking check",
            &RasterConfig {
                width: 600,
                height: 100,
                css_px: BASE_CSS_PX,
                scale_factor: 1.25,
                letter_spacing_em: 0.0,
                bg_rgb: bg,
                fg_rgb: fg,
            },
        );
        let wide = rasterize_paragraph(
            &font,
            "ClearView optical tracking check",
            &RasterConfig {
                width: 600,
                height: 100,
                css_px: BASE_CSS_PX,
                scale_factor: 1.25,
                letter_spacing_em: 0.045,
                bg_rgb: bg,
                fg_rgb: fg,
            },
        );
        assert_eq!(tight.len(), 600 * 100 * 4);
        let max_ink_x = |buf: &[u8]| -> usize {
            let mut mx = 0;
            for y in 0..100 {
                for x in 0..600 {
                    let i = (y * 600 + x) * 4;
                    if buf[i] < 200 {
                        mx = mx.max(x);
                    }
                }
            }
            mx
        };
        assert!(max_ink_x(&tight) > 50);
        assert!(max_ink_x(&wide) > max_ink_x(&tight));
    }

    #[test]
    fn rasterizes_true_css_cap_height() {
        let Some(font) = load_system_font() else {
            return;
        };
        let buf = rasterize_paragraph(
            &font,
            "H",
            &RasterConfig {
                width: 120,
                height: 100,
                css_px: BASE_CSS_PX,
                scale_factor: 1.25,
                letter_spacing_em: 0.0,
                bg_rgb: [22, 24, 29],
                fg_rgb: [214, 218, 226],
            },
        );
        let mut min_y = 100usize;
        let mut max_y = 0usize;
        for y in 0..100 {
            for x in 0..120 {
                let i = (y * 120 + x) * 4;
                if buf[i] > 100 {
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        let cap_rows = max_y.saturating_sub(min_y) + 1;
        assert!(cap_rows >= 13, "expected true 16px@1.25x cap height >= 13px, got {cap_rows}px");
    }
}
