//! Loading icons into the atlas, each file at each size it is drawn at,
//! on the caller's thread when first asked for.
//!
//! An SVG becomes the atlas's own SVG sprite: the atlas rasterizes it at
//! its scale, and again when the scale changes. One its [`Recolor`] would
//! put all in the text colour is a mask ([`RowIcon::Mask`]), tinted by
//! whatever draws it; any other recoloured one has our colours written
//! into it first. A PNG is decoded once and only halved, down to no less
//! than its size at [`SHARP_SCALE`], so it stays sharp after a rescale
//! without being decoded again.

use std::collections::HashMap;

use app::prelude::*;
use atlas::prelude::*;

use super::recolor::{self, Palette};
use super::{IconFile, IconTheme, Recolor, RowIcon};

/// The scale icons are made sharp for up front, whatever the atlas's is
/// yet: lookups and PNGs aim at least this high, so a rescale up to it
/// needs neither again.
const SHARP_SCALE: f32 = 3.0;

/// A file at a size, in logical pixels.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    file: IconFile,
    size: u32,
}

#[derive(Debug, Clone, Copy)]
enum Slot {
    Ready(RowIcon),
    /// Unreadable or undrawable: the fallback stands in, and it isn't
    /// tried again (or logged again) until the theme or palette changes.
    Failed,
}

/// Icons in the atlas, by file and size. One for the app; see
/// [`IconsModule`](super::IconsModule).
pub struct IconCache {
    /// The SVG drawn when an icon can't be.
    fallback: &'static [u8],
    /// The fallback, by size.
    glyphs: HashMap<u32, SpriteId>,
    slots: HashMap<Key, Slot>,
    palette: Palette,
}

impl Resource for IconCache {}

impl IconCache {
    pub(crate) fn new(palette: Palette, fallback: &'static [u8]) -> IconCache {
        IconCache {
            fallback,
            glyphs: HashMap::new(),
            slots: HashMap::new(),
            palette,
        }
    }

    /// The icon for `icon` (a desktop entry's `Icon=`, a name or a path)
    /// drawn at `size` logical pixels: found in `theme`; the fallback
    /// without one, or when it can't be drawn.
    pub fn icon(
        &mut self,
        atlas: &mut Atlas,
        theme: &mut IconTheme,
        icon: Option<&str>,
        size: f32,
    ) -> RowIcon {
        self.find(atlas, theme, icon, size)
            .unwrap_or_else(|| self.glyph(atlas, whole_px(size)))
    }

    /// The first of `names` found in `theme`, drawn at `size` logical
    /// pixels, as [`IconCache::icon`]; `None` when it has none of them.
    pub fn find<'a>(
        &mut self,
        atlas: &mut Atlas,
        theme: &mut IconTheme,
        names: impl IntoIterator<Item = &'a str>,
        size: f32,
    ) -> Option<RowIcon> {
        let size = whole_px(size);
        let scale = sharp_scale(atlas).ceil() as u32;
        let file = names
            .into_iter()
            .find_map(|name| theme.lookup(name, size, scale))?;
        Some(self.file(atlas, file, size))
    }

    /// `file` drawn at `size` logical pixels, as [`IconCache::icon`].
    pub fn file(&mut self, atlas: &mut Atlas, file: IconFile, size: u32) -> RowIcon {
        self.try_file(atlas, file, size)
            .unwrap_or_else(|| self.glyph(atlas, size))
    }

    /// As [`IconCache::file`], `None` when the file can't be drawn.
    pub fn try_file(&mut self, atlas: &mut Atlas, file: IconFile, size: u32) -> Option<RowIcon> {
        let key = Key { file, size };
        let slot = match self.slots.get(&key) {
            Some(slot) => *slot,
            None => {
                let slot = match load(atlas, &key.file, size, &self.palette) {
                    Ok(icon) => Slot::Ready(icon),
                    Err(e) => {
                        eprintln!("icons: {} unusable: {e}", key.file.path.display());
                        Slot::Failed
                    }
                };
                self.slots.insert(key, slot);
                slot
            }
        };
        match slot {
            Slot::Ready(icon) => Some(icon),
            Slot::Failed => None,
        }
    }

    fn glyph(&mut self, atlas: &mut Atlas, size: u32) -> RowIcon {
        let fallback = self.fallback;
        let sprite = *self.glyphs.entry(size).or_insert_with(|| {
            atlas
                .insert_svg(fallback, size)
                .expect("the fallback icon is a valid SVG")
        });
        RowIcon::Mask(sprite)
    }

    /// Forget every icon (the theme changed): whatever shows them looks
    /// them up again. The atlas can't free sprites, so the old ones stay in
    /// it until the app restarts.
    pub(crate) fn clear(&mut self) {
        self.slots.clear();
    }

    /// Use `palette` from now on, forgetting the icons it was written into
    /// (masks, and icons drawn as they are, stay); whether it is another,
    /// for whatever shows icons to look them up again: masks are tinted
    /// where they are shown.
    pub(crate) fn set_palette(&mut self, palette: Palette) -> bool {
        if palette == self.palette {
            return false;
        }
        self.palette = palette;
        self.slots.retain(|key, slot| {
            let baked =
                matches!(slot, Slot::Ready(RowIcon::Image(_))) && key.file.recolor != Recolor::None;
            !baked
        });
        true
    }
}

/// A size in logical pixels, whole and at least one.
fn whole_px(size: f32) -> u32 {
    size.round().max(1.0) as u32
}

/// The atlas's scale, or [`SHARP_SCALE`] if it is lower.
fn sharp_scale(atlas: &Atlas) -> f32 {
    atlas.scale().max(SHARP_SCALE)
}

/// Put `file` in the atlas at `size` logical pixels.
fn load(
    atlas: &mut Atlas,
    file: &IconFile,
    size: u32,
    palette: &Palette,
) -> Result<RowIcon, String> {
    fn error(e: impl std::fmt::Display) -> String {
        e.to_string()
    }
    let bytes = std::fs::read(&file.path).map_err(|e| e.to_string())?;
    if !file.svg {
        let png = Bitmap::from_png(&bytes).map_err(error)?;
        let sharp = (size as f32 * sharp_scale(atlas)).ceil() as u32;
        let mut png = halved(png, sharp);
        if file.recolor == Recolor::SymbolicPng {
            if recolor::symbolic_png_is_one_colour(&png.pixels) {
                let mask = Bitmap {
                    width: png.width,
                    height: png.height,
                    format: Format::R8,
                    pixels: png.pixels.as_chunks::<4>().0.iter().map(|p| p[3]).collect(),
                };
                let sprite = atlas.insert(Class::Icon, &mask).map_err(error)?;
                return Ok(RowIcon::Mask(sprite));
            }
            recolor::symbolic_png(&mut png.pixels, palette);
        }
        let sprite = atlas.insert(Class::Image, &png).map_err(error)?;
        return Ok(RowIcon::Image(sprite));
    }
    let image = |atlas: &mut Atlas, svg: Vec<u8>| {
        atlas
            .insert_svg_image(svg, size)
            .map(RowIcon::Image)
            .map_err(error)
    };
    let mask = |atlas: &mut Atlas, svg: Vec<u8>| {
        atlas
            .insert_svg(svg, size)
            .map(RowIcon::Mask)
            .map_err(error)
    };
    match file.recolor {
        // A PNG's rule, on an SVG: drawn as it is.
        Recolor::None | Recolor::SymbolicPng => image(atlas, bytes),
        Recolor::Symbolic => {
            let svg = String::from_utf8_lossy(&bytes);
            if recolor::symbolic_is_one_colour(&svg) {
                mask(atlas, bytes)
            } else {
                image(atlas, recolor::symbolic(&svg, palette).into_bytes())
            }
        }
        Recolor::ColorScheme => {
            let svg = String::from_utf8_lossy(&bytes);
            if recolor::color_scheme_is_one_colour(&svg) {
                mask(atlas, bytes)
            } else {
                image(atlas, recolor::color_scheme(&svg, palette).into_bytes())
            }
        }
    }
}

/// `bitmap` halved while its longer side stays at least `px`: the cheap
/// filter only, never a resample.
fn halved(mut bitmap: Bitmap, px: u32) -> Bitmap {
    loop {
        let longer = bitmap.width.max(bitmap.height);
        if longer / 2 < px.max(1) {
            return bitmap;
        }
        bitmap = bitmap.fit(longer / 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bitmap(width: u32, height: u32) -> Bitmap {
        Bitmap {
            width,
            height,
            format: Format::Rgba8,
            pixels: vec![0; (width * height * 4) as usize],
        }
    }

    #[test]
    fn a_png_is_only_halved_and_never_below_its_sharp_size() {
        let size = |b: Bitmap| (b.width, b.height);
        // 48 at the sharp scale is 144: 512 halves once, to 256.
        assert_eq!(size(halved(bitmap(512, 512), 144)), (256, 256));
        assert_eq!(size(halved(bitmap(512, 256), 144)), (256, 128));
        // Already small enough to halve no more.
        assert_eq!(size(halved(bitmap(200, 200), 144)), (200, 200));
        assert_eq!(size(halved(bitmap(48, 48), 144)), (48, 48));
    }
}
