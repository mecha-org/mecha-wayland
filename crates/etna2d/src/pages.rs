//! The atlas on the 2D core: each page a BO of level 0 only (no mips: the 2D core does
//! not sample), mono pages A8, image pages ARGB8888 (BGRA bytes), updated from dirty cells.

use std::collections::HashMap;
use std::sync::Arc;

use atlas::{Atlas, AtlasId, CELL, Class, Page};

use crate::hw::EtnaError;
use crate::hw::cmd::{CmdBuf, SurfDesc, Tiling};
use crate::hw::device::{Bo, Device, PREP_WRITE};
use crate::hw::regs::{DE_FORMAT_A8, DE_FORMAT_A8R8G8B8};

/// One page's BO.
pub struct PageBo {
    pub bo: Arc<Bo>,
    pub class: Class,
    pub side: u32,
    pub stride: u32,
    /// Bytes per pixel: 1 (A8) or 4 (ARGB).
    pub bpp: u32,
}

impl PageBo {
    pub fn desc(&self, c: &mut CmdBuf) -> SurfDesc {
        SurfDesc {
            bo: c.add_bo(&self.bo),
            offset: 0,
            stride: self.stride,
            width: self.side,
            height: self.side,
            format: if self.bpp == 1 {
                DE_FORMAT_A8
            } else {
                DE_FORMAT_A8R8G8B8
            },
            tiling: Tiling::Linear,
            has_alpha: true,
            u: None,
            v: None,
        }
    }

    /// Copies `cell` of `page`'s level 0, or the whole level when `None`.
    fn write(&self, page: &Page, cell: Option<atlas::Cell>) -> Result<(), EtnaError> {
        let level = page.level(0);
        let (x0, y0, side) = match cell {
            Some(c) => (c.col as u32 * CELL, c.row as u32 * CELL, CELL),
            None => (0, 0, self.side),
        };
        let src_stride = (self.side * self.bpp) as usize;
        self.bo.cpu_prep(PREP_WRITE)?;
        // SAFETY: the BO is mapped for its whole size, `stride * side` bytes.
        let dst = unsafe { std::slice::from_raw_parts_mut(self.bo.map(), self.bo.size() as usize) };
        for y in y0..y0 + side {
            let s = y as usize * src_stride + (x0 * self.bpp) as usize;
            let d = (y * self.stride + x0 * self.bpp) as usize;
            let n = (side * self.bpp) as usize;
            if self.bpp == 4 {
                rgba_to_bgra(&level[s..s + n], &mut dst[d..d + n]);
            } else {
                dst[d..d + n].copy_from_slice(&level[s..s + n]);
            }
        }
        self.bo.cpu_fini();
        Ok(())
    }
}

/// Every atlas page resident as a BO.
#[derive(Default)]
pub struct Pages {
    map: HashMap<AtlasId, PageBo>,
    generation: u64,
    calls: u64,
}

impl Pages {
    pub fn new() -> Self {
        Self::default()
    }

    /// Brings the BOs up to date with `atlas`: a new generation drops them all, a new page is
    /// copied whole, a dirty cell is copied alone. External pages are not held. Returns the
    /// pages that changed (new or with a dirty cell).
    pub fn upload(&mut self, dev: &Device, atlas: &Atlas) -> Result<Vec<AtlasId>, EtnaError> {
        if atlas.generation() != self.generation {
            self.map.clear();
            self.generation = atlas.generation();
        }
        let mut fresh = Vec::new();
        for page in atlas.pages() {
            if page.class() == Class::External || self.map.contains_key(&page.id()) {
                continue;
            }
            let bpp = if page.class() == Class::Image { 4 } else { 1 };
            let side = page.size();
            let stride = (side * bpp).next_multiple_of(64);
            let bo = Arc::new(Bo::new(dev, stride * side)?);
            let p = PageBo {
                bo,
                class: page.class(),
                side,
                stride,
                bpp,
            };
            p.write(page, None)?;
            self.calls += 1;
            fresh.push(page.id());
            self.map.insert(page.id(), p);
        }
        let mut err = Ok(());
        let mut dirty = Vec::new();
        atlas.drain_dirty(|page, cell| {
            if fresh.contains(&page.id()) || err.is_err() {
                return;
            }
            if let Some(p) = self.map.get(&page.id()) {
                err = p.write(page, Some(cell));
                self.calls += 1;
                if !fresh.contains(&page.id()) {
                    dirty.push(page.id());
                }
            }
        });
        err?;
        for id in dirty {
            if !fresh.contains(&id) {
                fresh.push(id);
            }
        }
        Ok(fresh)
    }

    pub fn get(&self, id: AtlasId) -> Option<&PageBo> {
        self.map.get(&id)
    }

    /// How many whole-page or cell copies `upload` has made.
    pub fn calls(&self) -> u64 {
        self.calls
    }
}

/// RGBA bytes to the BGRA bytes of `DE_FORMAT_A8R8G8B8` (little-endian ARGB).
pub fn rgba_to_bgra(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0)
    {
        *d = [s[2], s[1], s[0], s[3]];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swizzle_rgba_to_bgra() {
        let mut out = [0u8; 8];
        rgba_to_bgra(&[1, 2, 3, 4, 5, 6, 7, 8], &mut out);
        assert_eq!(out, [3, 2, 1, 4, 7, 6, 5, 8]);
    }
}
