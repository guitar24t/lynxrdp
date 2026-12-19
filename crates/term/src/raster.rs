//! Glyphs: egui's monospace font, Hack, and where Hack has no glyph the
//! system's own fonts -- its monospace one first, then its symbol and CJK
//! ones -- and egui's emoji font, rasterised by ab_glyph into coverage
//! masks, kept once made.
//!
//! What a terminal shows is not only text: Claude Code alone draws ⏺ ✻ ⎿
//! and the block elements of its logo, and a shell prompt may have any of
//! the Nerd Font icons. Hack and egui's emoji subset have few of them; the
//! system's fonts have most. They are read only when a character needs one,
//! once for the process.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use ab_glyph::{point, Font, FontArc, FontRef, PxScale, ScaleFont};

/// One glyph's coverage, placed relative to its cell's top left.
#[derive(Clone, Debug)]
pub struct Raster {
    pub w: u32,
    pub h: u32,
    pub left: i32,
    pub top: i32,
    pub coverage: Vec<u8>,
}

/// A font of the system's to look in, read the first time it is needed.
struct SystemFont {
    paths: Vec<PathBuf>,
    font: OnceLock<Option<FontArc>>,
}

impl SystemFont {
    fn get(&self) -> Option<&FontArc> {
        self.font
            .get_or_init(|| {
                let path = self.paths.iter().find(|p| p.is_file())?;
                let bytes = std::fs::read(path).ok()?;
                FontArc::try_from_vec(bytes).ok()
            })
            .as_ref()
    }
}

/// The system's fonts to fall back on, in order, for this platform: the
/// first of each list that exists. The emoji font is egui's, between the
/// monospace font and the rest.
fn system_fonts() -> &'static [SystemFont] {
    static FONTS: OnceLock<Vec<SystemFont>> = OnceLock::new();
    FONTS.get_or_init(|| {
        system_font_paths()
            .into_iter()
            .map(|paths| SystemFont {
                paths,
                font: OnceLock::new(),
            })
            .collect()
    })
}

fn system_font_paths() -> Vec<Vec<PathBuf>> {
    let lists: Vec<Vec<String>> = if cfg!(target_os = "macos") {
        vec![
            vec!["/System/Library/Fonts/Menlo.ttc".into()],
            vec!["/System/Library/Fonts/Apple Symbols.ttf".into()],
            // ⏺ and ⏵, which only it and the colour emoji have.
            vec!["/System/Library/Fonts/Supplemental/STIXTwoMath.otf".into()],
            vec!["/System/Library/Fonts/Supplemental/Arial Unicode.ttf".into()],
        ]
    } else if cfg!(windows) {
        let dir = std::env::var("WINDIR").unwrap_or_else(|_| String::from("C:\\Windows"));
        [
            "consola.ttf",
            "seguisym.ttf",
            "seguiemj.ttf",
            "msgothic.ttc",
            "malgun.ttf",
        ]
        .into_iter()
        .map(|f| vec![format!("{dir}\\Fonts\\{f}")])
        .collect()
    } else {
        let sets: [&[&str]; 4] = [
            &[
                "truetype/dejavu/DejaVuSansMono.ttf",
                "dejavu-sans-mono-fonts/DejaVuSansMono.ttf",
                "TTF/DejaVuSansMono.ttf",
                "dejavu/DejaVuSansMono.ttf",
            ],
            &[
                "truetype/noto/NotoSansSymbols2-Regular.ttf",
                "google-noto/NotoSansSymbols2-Regular.ttf",
                "noto/NotoSansSymbols2-Regular.ttf",
            ],
            &[
                "truetype/noto/NotoSansMath-Regular.ttf",
                "google-noto/NotoSansMath-Regular.ttf",
                "noto/NotoSansMath-Regular.ttf",
            ],
            &[
                "opentype/noto/NotoSansCJK-Regular.ttc",
                "google-noto-cjk/NotoSansCJK-Regular.ttc",
                "noto-cjk/NotoSansCJK-Regular.ttc",
                "truetype/droid/DroidSansFallbackFull.ttf",
            ],
        ];
        sets.iter()
            .map(|set| {
                set.iter()
                    .map(|f| format!("/usr/share/fonts/{f}"))
                    .collect()
            })
            .collect()
    };
    lists
        .into_iter()
        .map(|l| l.into_iter().map(PathBuf::from).collect())
        .collect()
}

pub struct Fonts {
    text: FontRef<'static>,
    emoji: FontRef<'static>,
    pub px: f32,
    pub cell_w: u32,
    pub cell_h: u32,
    /// From the cell's top to the baseline.
    pub baseline: u32,
    ascent: f32,
    glyphs: HashMap<char, Option<Raster>>,
}

impl Fonts {
    pub fn new(px: f32) -> Self {
        let px = px.clamp(4.0, 200.0);
        let text = FontRef::try_from_slice(epaint_default_fonts::HACK_REGULAR).expect("Hack");
        let emoji =
            FontRef::try_from_slice(epaint_default_fonts::NOTO_EMOJI_REGULAR).expect("Noto Emoji");
        let scaled = text.as_scaled(PxScale::from(px));
        let cell_w = scaled.h_advance(text.glyph_id('M')).round().max(1.0) as u32;
        let ascent = scaled.ascent();
        let height = scaled.ascent() - scaled.descent() + scaled.line_gap();
        let cell_h = height.ceil().max(1.0) as u32;
        Self {
            text,
            emoji,
            px,
            cell_w,
            cell_h,
            baseline: ascent.round().max(0.0) as u32,
            ascent,
            glyphs: HashMap::new(),
        }
    }

    /// The grid that fits `width` by `height` pixels: at least one cell.
    pub fn grid(&self, width: u32, height: u32) -> (usize, usize) {
        (
            (width / self.cell_w).max(1) as usize,
            (height / self.cell_h).max(1) as usize,
        )
    }

    /// `c`'s glyph, or `None` for one neither font has.
    pub fn raster(&mut self, c: char) -> Option<&Raster> {
        if !self.glyphs.contains_key(&c) {
            let made = self.make(c);
            self.glyphs.insert(c, made);
        }
        self.glyphs.get(&c).and_then(Option::as_ref)
    }

    fn make(&self, c: char) -> Option<Raster> {
        if self.text.glyph_id(c).0 != 0 {
            return self.outline(&self.text, c, self.px);
        }
        let system = system_fonts();
        // The system's monospace font, then egui's emoji, then the rest.
        let (mono, rest) = system
            .split_first()
            .map_or((None, system), |(m, r)| (Some(m), r));
        if let Some(font) = mono.and_then(SystemFont::get) {
            if font.glyph_id(c).0 != 0 {
                return self.fitted(font, c);
            }
        }
        if self.emoji.glyph_id(c).0 != 0 {
            return self.fitted(&self.emoji, c);
        }
        for font in rest.iter().filter_map(SystemFont::get) {
            if font.glyph_id(c).0 != 0 {
                return self.fitted(font, c);
            }
        }
        None
    }

    /// A glyph from a font other than the text's, made small enough for the
    /// cells it takes: one, or two for a wide character.
    fn fitted<F: Font>(&self, font: &F, c: char) -> Option<Raster> {
        let span = unicode_width::UnicodeWidthChar::width(c)
            .unwrap_or(1)
            .clamp(1, 2) as f32;
        let room = span * self.cell_w as f32;
        let scaled = font.as_scaled(PxScale::from(self.px));
        let advance = scaled.h_advance(font.glyph_id(c)).max(1.0);
        let px = self.px * (room / advance).min(1.0);
        let mut raster = self.outline(font, c, px)?;
        // One that would stick out of its cells is centred in them instead.
        let room = room as i32;
        if raster.left < 0 || raster.left + raster.w as i32 > room {
            raster.left = (room - raster.w as i32).max(0) / 2;
        }
        Some(raster)
    }

    fn outline<F: Font>(&self, font: &F, c: char, px: f32) -> Option<Raster> {
        let glyph = font
            .glyph_id(c)
            .with_scale_and_position(PxScale::from(px), point(0.0, self.ascent));
        let outlined = font.outline_glyph(glyph)?;
        let bounds = outlined.px_bounds();
        let (w, h) = (bounds.width().ceil() as u32, bounds.height().ceil() as u32);
        if w == 0 || h == 0 {
            return None;
        }
        let mut coverage = vec![0u8; (w * h) as usize];
        outlined.draw(|x, y, v| {
            if x < w && y < h {
                coverage[(y * w + x) as usize] = (v.clamp(0.0, 1.0) * 255.0) as u8;
            }
        });
        Some(Raster {
            w,
            h,
            left: bounds.min.x.floor() as i32,
            top: bounds.min.y.floor() as i32,
            coverage,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_hack_lacks_comes_from_the_system_where_it_has_it() {
        let mut fonts = Fonts::new(20.0);
        assert!(fonts.raster('A').is_some());
        // Box drawing is Hack's own.
        assert!(fonts.raster('─').is_some());
        if cfg!(target_os = "macos") {
            // Claude Code's marks, from Menlo, Apple Symbols and STIX.
            for c in ['✓', '⎿', '✻', '⏺', '◐', '中'] {
                assert!(fonts.raster(c).is_some(), "{c}");
            }
        }
        // Whatever font it came from, a narrow character stays in its cell.
        let cell_w = fonts.cell_w;
        for c in ['✓', '●', '★'] {
            if let Some(r) = fonts.raster(c) {
                assert!(
                    r.left >= 0 && r.left as u32 + r.w <= cell_w + 1,
                    "{c}: {r:?}"
                );
            }
        }
    }
}
