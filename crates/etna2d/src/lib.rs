//! Spike: mecha-wayland's `render::Queue` drawn on the etnaviv GC520L 2D core.
//!
//! [`Device`] mirrors `gles::Device`'s public API so `presentation` can hold either. A frame
//! is [`plan::plan`]ned into ops, the ops' baked tiles are found or computed with
//! [`shade::shade`], and the whole frame is one command stream submitted and waited for.

pub mod bake;
pub mod hw;
pub mod pages;
pub mod plan;
pub mod shade;
pub mod target;

use std::sync::Arc;
use std::time::Instant;

use atlas::{Atlas, AtlasId, Class};
use hw::cmd::{Blend, CmdBuf, Rect as IRect, SurfDesc, Tiling};
use hw::device::{Bo, PREP_WRITE};
use hw::regs::{DE_FORMAT_A8, DE_FORMAT_A8R8G8B8};
use plan::{BakeReq, Op};

pub use target::{ARGB8888, Plane, Target, XRGB8888};

/// Why the device did not open.
#[derive(Debug)]
pub enum Error {
    /// No etnaviv render node has a 2D-only core, or libdrm_etnaviv is missing.
    NoDevice,
    /// A 2D-core step failed; the string names it.
    Setup(String),
}

/// One frame's costs, from the last [`Device::draw`].
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameStats {
    pub plan_us: u32,
    pub bake_us: u32,
    pub build_us: u32,
    /// Handing the frame to the 2D core (not waiting for it).
    pub submit_us: u32,
    pub words: u32,
    pub ops: u32,
    pub commands: u32,
    pub baked_new_px: u64,
    pub skipped: u32,
}

/// A baked tile resident in a BO: ARGB8888 (BGRA bytes), premultiplied.
struct Tile {
    bo: Arc<Bo>,
    w: u32,
    h: u32,
    stride: u32,
}

impl Tile {
    fn desc(&self, c: &mut CmdBuf) -> SurfDesc {
        SurfDesc {
            bo: c.add_bo(&self.bo),
            offset: 0,
            stride: self.stride,
            width: self.w,
            height: self.h,
            format: DE_FORMAT_A8R8G8B8,
            tiling: Tiling::Linear,
            has_alpha: true,
            u: None,
            v: None,
        }
    }
}

/// A page's mip chain as the atlas holds it (RGBA or R8 per level).
struct CpuPage {
    class: Class,
    side: u32,
    levels: Vec<Vec<u8>>,
}

/// Side of the all-ones A8 tile a constant translucent colour is tinted from.
const ONES: u32 = 256;
/// Bytes of baked tiles kept between frames.
const BAKE_BUDGET: usize = 16 << 20;

/// The 2D core, the atlas resident on it, and the baked-tile cache.
pub struct Device {
    hw: hw::device::Device,
    pages: pages::Pages,
    /// Level 0 of every page as the atlas holds it (RGBA or R8), for baking sprites and
    /// images on the CPU: reading the write-combined BOs back would be slow.
    cpu_pages: std::collections::HashMap<AtlasId, CpuPage>,
    generation: u64,
    bakes: bake::Bakes<Arc<Tile>>,
    ones: Arc<Bo>,
    stats: FrameStats,
    /// The fence of the last submit, for `finish`.
    pending: Option<hw::device::SyncFileFence>,
}

impl Device {
    /// Opens the first 2D-only etnaviv core.
    pub fn try_open() -> Result<Device, Error> {
        let core = hw::device::find_2d_device()
            .map_err(|e| Error::Setup(e.to_string()))?
            .ok_or(Error::NoDevice)?;
        let hw = hw::device::Device::new(core.fd).map_err(|e| Error::Setup(e.to_string()))?;
        let ones = Arc::new(Bo::new(&hw, ONES * ONES).map_err(|e| Error::Setup(e.to_string()))?);
        ones.cpu_prep(PREP_WRITE)
            .map_err(|e| Error::Setup(e.to_string()))?;
        // SAFETY: the BO is mapped for its whole size.
        unsafe { std::ptr::write_bytes(ones.map(), 255, (ONES * ONES) as usize) };
        ones.cpu_fini();
        Ok(Device {
            hw,
            pages: pages::Pages::new(),
            cpu_pages: Default::default(),
            generation: 0,
            bakes: bake::Bakes::new(BAKE_BUDGET),
            ones,
            stats: FrameStats::default(),
            pending: None,
        })
    }

    pub fn target(&mut self, width: u32, height: u32, _modifiers: &[u64]) -> Target {
        Target::new(&self.hw, width, height, false).expect("etna2d: target")
    }

    pub fn target_with_alpha(&mut self, width: u32, height: u32, _modifiers: &[u64]) -> Target {
        Target::new(&self.hw, width, height, true).expect("etna2d: target")
    }

    pub fn destroy(&mut self, target: Target) {
        drop(target);
    }

    pub fn read(&mut self, target: &Target) -> Vec<u8> {
        target.read()
    }

    pub fn first_row(&mut self, target: &Target) -> Vec<u8> {
        target.first_row()
    }

    pub fn upload(&mut self, atlas: &Atlas) {
        if atlas.generation() != self.generation {
            self.cpu_pages.clear();
            self.generation = atlas.generation();
        }
        let changed = self
            .pages
            .upload(&self.hw, atlas)
            .expect("etna2d: page upload");
        // Keep the CPU copies of changed pages in step (whole pages, every level: a dirty cell
        // also dirties the mips above it).
        for page in atlas.pages() {
            if page.class() == Class::External || !changed.contains(&page.id()) {
                continue;
            }
            let entry = self.cpu_pages.entry(page.id()).or_insert_with(|| CpuPage {
                class: page.class(),
                side: page.size(),
                levels: Vec::new(),
            });
            entry.levels.resize(page.levels() as usize, Vec::new());
            for (k, mine) in entry.levels.iter_mut().enumerate() {
                mine.clear();
                mine.extend_from_slice(page.level(k as u32));
            }
        }
    }

    /// Waits until the 2D core has run everything submitted so far (1 s, then panics: a hung
    /// core). Nothing needs it for correctness; benches use it to time the core.
    pub fn finish(&mut self) {
        if let Some(f) = self.pending.take() {
            assert!(
                f.wait(1000).expect("etna2d: fence wait"),
                "etna2d: 2D core did not finish in 1 s"
            );
        }
    }

    pub fn upload_calls(&self) -> u64 {
        self.pages.calls()
    }

    pub fn stats(&self) -> FrameStats {
        self.stats
    }

    /// `from` into `to`: each of `copy`, then `shift.area` moved by `-shift.by`.
    pub fn shift(
        &mut self,
        from: &Target,
        to: &Target,
        shift: render::Shift,
        copy: &[geometry::Rect],
    ) {
        let mut c = CmdBuf::default();
        let (src, dst) = (from.desc(&mut c), to.desc(&mut c));
        let outward = |r: geometry::Rect| {
            let (x0, y0) = (r.x().floor() as i32, r.y().floor() as i32);
            IRect::new(
                x0,
                y0,
                r.right().ceil() as i32 - x0,
                r.bottom().ceil() as i32 - y0,
            )
        };
        let mut pairs: Vec<(IRect, IRect)> =
            copy.iter().map(|&r| (outward(r), outward(r))).collect();
        let a = outward(shift.area);
        let (bx, by) = (shift.by.x as i32, shift.by.y as i32);
        let (x, y) = (
            if bx > 0 { a.x } else { a.x - bx },
            if by > 0 { a.y } else { a.y - by },
        );
        let (w, h) = (a.w - bx.abs(), a.h - by.abs());
        if w > 0 && h > 0 {
            pairs.push((IRect::new(x + bx, y + by, w, h), IRect::new(x, y, w, h)));
        }
        c.blit(&dst, &src, Blend::Copy, &pairs);
        if let Some(f) = self.hw.submit_all(&c).expect("etna2d: shift") {
            self.pending = Some(f);
        }
    }

    pub fn draw(&mut self, target: &Target, queue: &render::Queue) {
        if queue.scissor.is_empty() {
            return;
        }
        let t0 = Instant::now();
        let class = |id: AtlasId| self.cpu_pages.get(&id).map_or(Class::External, |p| p.class);
        let (ops, ps) = plan::plan(queue, &class);
        let t1 = Instant::now();
        self.bakes.begin(self.generation);
        let mut baked_new_px = 0;
        let mut bake_time = std::time::Duration::ZERO;
        let mut c = CmdBuf::default();
        let dst = target.desc(&mut c);
        let ones = SurfDesc {
            bo: c.add_bo(&self.ones),
            offset: 0,
            stride: ONES,
            width: ONES,
            height: ONES,
            format: DE_FORMAT_A8,
            tiling: Tiling::Linear,
            has_alpha: true,
            u: None,
            v: None,
        };
        for op in &ops {
            match op {
                Op::Fill { rects, argb } => c.clear(&dst, *argb, rects),
                Op::TintOnes { rects, argb } => {
                    let mut pairs = Vec::new();
                    for r in rects {
                        let mut y = r.y;
                        while y < r.y + r.h {
                            let h = (r.y + r.h - y).min(ONES as i32);
                            let mut x = r.x;
                            while x < r.x + r.w {
                                let w = (r.x + r.w - x).min(ONES as i32);
                                pairs.push((IRect::new(0, 0, w, h), IRect::new(x, y, w, h)));
                                x += w;
                            }
                            y += h;
                        }
                    }
                    c.tint(&dst, &ones, *argb, &pairs);
                }
                Op::Tint { page, pairs, argb } => {
                    let Some(p) = self.pages.get(*page) else {
                        continue;
                    };
                    let src = p.desc(&mut c);
                    c.tint(&dst, &src, *argb, pairs);
                }
                Op::Blit { page, pairs, blend } => {
                    let Some(p) = self.pages.get(*page) else {
                        continue;
                    };
                    let src = p.desc(&mut c);
                    c.blit(&dst, &src, *blend, pairs);
                }
                Op::Filter {
                    page,
                    src,
                    dst: d,
                    clips,
                    blend,
                } => {
                    let Some(p) = self.pages.get(*page) else {
                        continue;
                    };
                    let s = p.desc(&mut c);
                    let bounds = IRect::new(0, 0, s.width as i32, s.height as i32);
                    c.filter(&dst, &s, *blend, *src, *d, bounds, clips);
                }
                Op::Baked { bake, pairs, blend } => {
                    let tb = Instant::now();
                    let (tile, new) = self.tile(bake);
                    bake_time += tb.elapsed();
                    baked_new_px += new;
                    let src = tile.desc(&mut c);
                    c.blit(&dst, &src, *blend, pairs);
                }
                Op::Stretched {
                    bake,
                    dst: d,
                    clips,
                    blend,
                } => {
                    let tb = Instant::now();
                    let (tile, new) = self.tile(bake);
                    bake_time += tb.elapsed();
                    baked_new_px += new;
                    let src = tile.desc(&mut c);
                    c.stretch(
                        &dst,
                        &src,
                        *blend,
                        IRect::new(0, 0, tile.w as i32, tile.h as i32),
                        *d,
                        clips,
                    );
                }
            }
        }
        let t2 = Instant::now();
        // No wait: the 2D core runs it in order after anything already queued; the target's
        // implicit fence holds back whoever reads it next (`read`, the compositor, KMS).
        if let Some(f) = self.hw.submit_all(&c).expect("etna2d: submit") {
            self.pending = Some(f);
        }
        let t3 = Instant::now();
        let us = |d: std::time::Duration| d.as_micros() as u32;
        self.stats = FrameStats {
            plan_us: us(t1 - t0),
            bake_us: us(bake_time),
            build_us: us(t2 - t1) - us(bake_time),
            submit_us: us(t3 - t2),
            words: c.words.len() as u32,
            ops: ps.ops,
            commands: ps.commands,
            baked_new_px,
            skipped: ps.skipped,
        };
        if std::env::var_os("MECHA_FRAME_STATS").is_some() {
            eprintln!("etna2d frame {:?}", self.stats);
        }
    }

    /// The baked tile for `b`, computed now if not cached; and how many pixels that took.
    fn tile(&mut self, b: &BakeReq) -> (Arc<Tile>, u64) {
        if let Some(t) = self.bakes.get(b.key) {
            return (t.clone(), 0);
        }
        let (w, h) = (b.area.w as u32, b.area.h as u32);
        if w * h >= 4096 && std::env::var_os("MECHA_FRAME_STATS").is_some() {
            let c = &b.cmd;
            eprintln!(
                "etna2d bake {w}x{h} key {:016x} gen {} kind {} rect {:?} tile {:?} flags {:x} color {:?}",
                b.key,
                self.generation,
                c.kind(),
                c.rect,
                c.tile,
                c.flags,
                c.color
            );
        }
        let stride = (w * 4).next_multiple_of(64);
        let bo = Arc::new(Bo::new(&self.hw, stride * h).expect("etna2d: bake bo"));
        let page = self.cpu_pages.get(&b.cmd.tile.atlas);
        // GLES: glyphs at level 0 (`textureLod`), icons and images through the mip chain.
        let t = b.cmd.tile.bounds;
        let rho = (t.width() / b.cmd.rect.width()).max(t.height() / b.cmd.rect.height());
        let lod = match page {
            Some(p) if p.class != Class::Glyph && b.cmd.kind() != render::Command::QUAD => {
                rho.log2().max(0.0)
            }
            _ => 0.0,
        };
        let sample = |u: f32, v: f32| -> [f32; 4] { sample_trilinear(page, u, v, lod) };
        bo.cpu_prep(PREP_WRITE).expect("etna2d: bake prep");
        // SAFETY: the BO is mapped for its whole size, `stride * h` bytes.
        let px = unsafe { std::slice::from_raw_parts_mut(bo.map(), (stride * h) as usize) };
        let mut row = vec![0u8; (w * 4) as usize];
        for j in 0..h {
            for i in 0..w {
                let s = shade::shade(&b.cmd, b.area.x + i as i32, b.area.y + j as i32, &sample);
                row[(i * 4) as usize..(i * 4 + 4) as usize]
                    .copy_from_slice(&[s[2], s[1], s[0], s[3]]);
            }
            px[(j * stride) as usize..(j * stride + w * 4) as usize].copy_from_slice(&row);
        }
        bo.cpu_fini();
        let tile = Arc::new(Tile { bo, w, h, stride });
        let t = self
            .bakes
            .insert(b.key, (stride * h) as usize, tile)
            .clone();
        (t, (w * h) as u64)
    }
}

/// GL `LINEAR_MIPMAP_LINEAR` at `lod`: bilinear on the two nearest levels, mixed.
/// `(u, v)` in level-0 page pixels. Mono pages give coverage in `.0[0]`; image pages
/// premultiplied RGBA.
fn sample_trilinear(page: Option<&CpuPage>, u: f32, v: f32, lod: f32) -> [f32; 4] {
    let Some(p) = page else { return [0.0; 4] };
    let top = p.levels.len().saturating_sub(1) as f32;
    let lod = lod.min(top);
    let k0 = lod.floor();
    let f = lod - k0;
    let a = sample_bilinear(p, k0 as u32, u, v);
    if f == 0.0 {
        return a;
    }
    let b = sample_bilinear(p, k0 as u32 + 1, u, v);
    std::array::from_fn(|i| a[i] * (1.0 - f) + b[i] * f)
}

/// GL bilinear on level `k` with clamp-to-edge: `(u, v)` in level-0 pixels.
fn sample_bilinear(p: &CpuPage, k: u32, u: f32, v: f32) -> [f32; 4] {
    let (class, side, px) = (&p.class, p.side >> k, &p.levels[k as usize]);
    let (u, v) = (u / (1 << k) as f32, v / (1 << k) as f32);
    let side = side as i32;
    let bpp = if *class == Class::Image { 4 } else { 1 };
    let texel = |x: i32, y: i32| -> [f32; 4] {
        let (x, y) = (x.clamp(0, side - 1), y.clamp(0, side - 1));
        let o = ((y * side + x) * bpp) as usize;
        if bpp == 4 {
            [0, 1, 2, 3].map(|k| px[o + k] as f32 / 255.0)
        } else {
            [px[o] as f32 / 255.0, 0.0, 0.0, 0.0]
        }
    };
    let (x, y) = (u - 0.5, v - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let (x0, y0) = (x0 as i32, y0 as i32);
    let (a, b, c, d) = (
        texel(x0, y0),
        texel(x0 + 1, y0),
        texel(x0, y0 + 1),
        texel(x0 + 1, y0 + 1),
    );
    std::array::from_fn(|k| {
        let top = a[k] * (1.0 - fx) + b[k] * fx;
        let bottom = c[k] * (1.0 - fx) + d[k] * fx;
        top * (1.0 - fy) + bottom * fy
    })
}
