//! Command buffer: 2D-pipe words, BO relocations and op boundaries. Pure Rust, no FFI.
//!
//! The register programming was validated on the i.MX8MP GC520L (rev 0x5341). 2D state persists
//! across submits and processes, so every op re-emits its full state: destination block, source
//! block, blend block, draws, then a PE2D cache flush.

use std::{ops::Range, sync::Arc};

use super::device::Bo;
use super::filter::{bilinear_kernel_3tap, vr_axis};
use super::regs::*;
/// Largest surface side the 2D core takes.
pub const MAX_DIM: u32 = 8192;

#[cfg(test)]
pub use super::regs::{
    VIVS_GL_FLUSH_CACHE as GL_FLUSH_CACHE, VIVS_GL_FLUSH_CACHE_PE2D as GL_FLUSH_CACHE_PE2D,
};

/// Largest `VIV_FE_LOAD_STATE_HEADER_COUNT` (10-bit field).
const LOAD_STATE_MAX: usize = 0x3ff;
/// Most rectangles one `DRAW_2D` carries (the 8-bit count field encodes 256 as 0).
const DRAW_2D_MAX: usize = 256;
/// Most rectangles (or blit pairs, or stretch clips) per op, so that one op stays far below a
/// command stream; a longer list becomes several ops, each re-emitting its full state.
const OP_RECTS_MAX: usize = 1024;
/// `TILE_CONFIG.SUPERTILE_VERSION` that reads Mesa's super-tiled layout (measured on the i.MX8MP
/// GC520L, rev 0x5341).
const SUPERTILE_VERSION: u32 = 2;

/// Index into [`CmdBuf::bos`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoId(pub usize);

/// A word of the stream that the kernel patches with a BO's GPU address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reloc {
    /// Index of the placeholder word in [`CmdBuf::words`].
    pub word: usize,
    pub bo: BoId,
    pub offset: u32,
    pub write: bool,
}

/// Memory layout of a surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tiling {
    Linear,
    /// `DRM_FORMAT_MOD_VIVANTE_TILED`.
    Tiled,
    /// `DRM_FORMAT_MOD_VIVANTE_SUPER_TILED`.
    SuperTiled,
}

/// How a source is combined with the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blend {
    /// Replace the destination.
    Copy,
    /// Premultiplied OVER, the source scaled by `global_alpha / 255`.
    Over { global_alpha: u8 },
}

/// The four blend registers one op loads, as raw values: `ALPHA_CONTROL`,
/// `GLOBAL_SRC_COLOR`, `ALPHA_MODES`, `COLOR_MULTIPLY_MODES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlendRegs {
    pub control: u32,
    pub global: u32,
    pub modes: u32,
    pub multiply: u32,
}

/// A rectangle in 2D-core pixel coordinates; `x2 = x + w`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }

    fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    /// The overlap of two rectangles, `None` if it is empty.
    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let x2 = (self.x.saturating_add(self.w)).min(o.x.saturating_add(o.w));
        let y2 = (self.y.saturating_add(self.h)).min(o.y.saturating_add(o.h));
        let r = Rect::new(x, y, x2.saturating_sub(x), y2.saturating_sub(y));
        (!self.is_empty() && !o.is_empty() && !r.is_empty()).then_some(r)
    }

    fn translate(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }

    fn contains(&self, o: &Rect) -> bool {
        o.x >= self.x
            && o.y >= self.y
            && o.x + o.w <= self.x + self.w
            && o.y + o.h <= self.y + self.h
    }
}

/// A chroma plane of a YUV source: where the 2D core reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneDesc {
    pub bo: BoId,
    /// Byte offset of the plane's first sample in the BO.
    pub offset: u32,
    /// Bytes per row.
    pub stride: u32,
}

/// A surface as the 2D core sees it: one plane in one BO, plus the U and V planes of a planar
/// YUV source (`DE_UPLANE_*`, `DE_VPLANE_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfDesc {
    pub bo: BoId,
    /// Byte offset of the first pixel in the BO.
    pub offset: u32,
    /// Bytes per row (of tiles, for tiled layouts, as the 2D core expects).
    pub stride: u32,
    pub width: u32,
    pub height: u32,
    /// `DE_FORMAT_*`.
    pub format: u32,
    pub tiling: Tiling,
    /// Whether the alpha channel is meaningful (ARGB) or undefined (XRGB, read as opaque).
    pub has_alpha: bool,
    /// The U plane: NV12's interleaved UV plane, or I420/YV12's U (Cb) plane. `None` for RGB and
    /// packed YUV.
    pub u: Option<PlaneDesc>,
    /// The V (Cr) plane of I420/YV12. `None` otherwise.
    pub v: Option<PlaneDesc>,
}

impl SurfDesc {
    fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width as i32, self.height as i32)
    }

    /// Whether the 2D core reads this surface as YUV (converted to RGB by the filter blit only).
    pub fn is_yuv(&self) -> bool {
        matches!(
            self.format,
            DE_FORMAT_NV12 | DE_FORMAT_YV12 | DE_FORMAT_YUY2 | DE_FORMAT_UYVY
        )
    }
}

/// `PE_CONTROL` of an op reading a YUV source: YUV→RGB, BT.601 limited range (GLES's default).
const YUV_TO_RGB_601: u32 = VIVS_DE_PE_CONTROL_YUVRGB_ENABLE | VIVS_DE_PE_CONTROL_YUV_601;

/// `BIT_BLT` and `STRETCH_BLT` never read a YUV source (the colour conversion is validated
/// through the filter blit only). A YUV source there is a caller bug: refused, with a `debug_assert!`.
fn refuse_yuv(op: &str, src: &SurfDesc) -> bool {
    let yuv = src.is_yuv();
    debug_assert!(!yuv, "{op} from a YUV source; use the filter blit");
    yuv
}

/// A 2D-pipe command buffer, copied into an `etna_cmd_stream` by `Device::submit`.
#[derive(Debug, Default)]
pub struct CmdBuf {
    pub words: Vec<u32>,
    /// Sorted by `word`, strictly increasing.
    pub relocs: Vec<Reloc>,
    /// Word index just past each op; a submit may split only here.
    pub op_ends: Vec<usize>,
    pub bos: Vec<Arc<Bo>>,
}

impl CmdBuf {
    /// An empty buffer for host tests, whose [`SurfDesc`]s use made-up [`BoId`]s.
    #[cfg(test)]
    pub fn new_for_test() -> Self {
        Self::default()
    }

    /// Append a raw word.
    pub fn push(&mut self, word: u32) {
        self.words.push(word);
    }

    /// LOAD_STATE of `values` to consecutive registers starting at byte address `addr`,
    /// padded to 64 bits.
    pub fn load_state(&mut self, addr: u32, values: &[u32]) {
        assert!(!values.is_empty() && values.len() <= LOAD_STATE_MAX);
        debug_assert!(
            self.words.len().is_multiple_of(2),
            "LOAD_STATE must start 64-bit aligned"
        );
        self.push(
            VIV_FE_LOAD_STATE_HEADER_OP_LOAD_STATE
                | VIV_FE_LOAD_STATE_HEADER_COUNT(values.len() as u32)
                | VIV_FE_LOAD_STATE_HEADER_OFFSET(addr >> 2),
        );
        self.words.extend_from_slice(values);
        if values.len().is_multiple_of(2) {
            self.push(0);
        }
    }

    /// Mark the end of an op.
    pub fn end_op(&mut self) {
        self.op_ends.push(self.words.len());
    }

    /// Number of words.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.words.len()
    }

    /// Whether no word was pushed.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
}

impl CmdBuf {
    /// The [`BoId`] of `bo` in this buffer, adding it on first use. The buffer keeps it alive
    /// until the buffer is dropped, i.e. past the submit.
    pub fn add_bo(&mut self, bo: &Arc<Bo>) -> BoId {
        match self.bos.iter().position(|b| Arc::ptr_eq(b, bo)) {
            Some(i) => BoId(i),
            None => {
                self.bos.push(bo.clone());
                BoId(self.bos.len() - 1)
            }
        }
    }

    /// Fill `rects` of `dst` with `argb` (no blending). Rects are clipped to `dst`.
    pub fn clear(&mut self, dst: &SurfDesc, argb: u32, rects: &[Rect]) {
        let target = dst.bounds();
        let rects: Vec<Rect> = rects.iter().filter_map(|r| r.intersect(&target)).collect();
        for chunk in rects.chunks(OP_RECTS_MAX) {
            self.dst_block(dst, VIVS_DE_DEST_CONFIG_COMMAND_CLEAR);
            self.state(VIVS_DE_CLEAR_PIXEL_VALUE32, argb);
            self.blend_block(Blend::Copy, true);
            self.draw_rects(chunk);
            self.finish_op();
        }
    }

    /// 1:1 copy or blend of `src` into `dst`, one `(src rect, dst rect)` pair at a time.
    /// Each pair is clipped to both surfaces.
    /// Never from a YUV source (see [`refuse_yuv`]).
    pub fn blit(&mut self, dst: &SurfDesc, src: &SurfDesc, blend: Blend, pairs: &[(Rect, Rect)]) {
        if refuse_yuv("blit", src) {
            return;
        }
        let (sb, db) = (src.bounds(), dst.bounds());
        let pairs: Vec<(Rect, Rect)> = pairs
            .iter()
            .filter_map(|(s, d)| {
                assert!(s.w == d.w && s.h == d.h, "blit is 1:1: {s:?} -> {d:?}");
                let (dx, dy) = (d.x - s.x, d.y - s.y);
                let d = s.intersect(&sb)?.translate(dx, dy).intersect(&db)?;
                Some((d.translate(-dx, -dy), d))
            })
            .collect();
        for chunk in pairs.chunks(OP_RECTS_MAX) {
            self.dst_block(dst, VIVS_DE_DEST_CONFIG_COMMAND_BIT_BLT);
            self.src_block(src);
            self.blend_block(blend, src.has_alpha);
            for (s, d) in chunk {
                self.src_rect(s);
                self.draw_rects(std::slice::from_ref(d));
            }
            self.finish_op();
        }
    }

    /// [`Self::blit`] with the blend registers given raw: for sources whose colour comes from
    /// `GLOBAL_SRC_COLOR`, such as an A8 coverage tile tinted by a colour.
    pub fn blit_with(
        &mut self,
        dst: &SurfDesc,
        src: &SurfDesc,
        regs: BlendRegs,
        pairs: &[(Rect, Rect)],
    ) {
        if refuse_yuv("blit_with", src) {
            return;
        }
        let (sb, db) = (src.bounds(), dst.bounds());
        let pairs: Vec<(Rect, Rect)> = pairs
            .iter()
            .filter_map(|(s, d)| {
                assert!(s.w == d.w && s.h == d.h, "blit is 1:1: {s:?} -> {d:?}");
                let (dx, dy) = (d.x - s.x, d.y - s.y);
                let d = s.intersect(&sb)?.translate(dx, dy).intersect(&db)?;
                Some((d.translate(-dx, -dy), d))
            })
            .collect();
        for chunk in pairs.chunks(OP_RECTS_MAX) {
            self.dst_block(dst, VIVS_DE_DEST_CONFIG_COMMAND_BIT_BLT);
            self.src_block(src);
            self.blend_regs(regs);
            for (s, d) in chunk {
                self.src_rect(s);
                self.draw_rects(std::slice::from_ref(d));
            }
            self.finish_op();
        }
    }

    /// An A8 coverage source tinted by `argb_pm` (premultiplied ARGB) and blended OVER `dst`,
    /// 1:1 per pair: `out = c_pm * m + dst * (1 - c.a * m)`.
    ///
    /// Measured on the GC520L (rev 0x5341): an A8 source reads as `(m, G.rgb)`, its colour
    /// taken from `GLOBAL_SRC_COLOR`; `SRC_PREMULTIPLY` scales it by `m` and the SCALED alpha
    /// mode gives `m * G.a`. Within 2 of GLES per channel, mostly one low at small `m` (the
    /// core truncates its 8-bit products where GLES rounds).
    pub fn tint(&mut self, dst: &SurfDesc, src: &SurfDesc, argb_pm: u32, pairs: &[(Rect, Rect)]) {
        debug_assert_eq!(src.format, DE_FORMAT_A8, "tint reads an A8 source");
        let regs = BlendRegs {
            control: VIVS_DE_ALPHA_CONTROL_ENABLE_ON,
            global: argb_pm,
            modes: VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_SCALED
                | VIVS_DE_ALPHA_MODES_SRC_BLENDING_MODE(DE_BLENDMODE_ONE)
                | VIVS_DE_ALPHA_MODES_DST_BLENDING_MODE(DE_BLENDMODE_INVERSED),
            multiply: VIVS_DE_COLOR_MULTIPLY_MODES_SRC_PREMULTIPLY_ENABLE,
        };
        self.blit_with(dst, src, regs, pairs);
    }

    /// Nearest-neighbour scale of `src_rect` of a LINEAR `src` onto `dst_rect` of `dst`,
    /// writing only inside `clips` (each clipped to `dst_rect` and `dst`).
    ///
    /// Destination pixel `dst_rect.x + i` samples source pixel
    /// `src_rect.x + i * (src_rect.w - 1) / (dst_rect.w - 1)` (endpoint to endpoint), likewise
    /// for y. Where `dst_rect` sticks out of the top or left of `dst`, the draw
    /// starts at the edge and the source origin moves on by the skipped pixels, rounded down to
    /// a whole source pixel.
    #[allow(clippy::too_many_arguments)]
    pub fn stretch(
        &mut self,
        dst: &SurfDesc,
        src: &SurfDesc,
        blend: Blend,
        src_rect: Rect,
        dst_rect: Rect,
        clips: &[Rect],
    ) {
        if refuse_yuv("stretch", src) {
            return;
        }
        debug_assert_eq!(
            src.tiling,
            Tiling::Linear,
            "stretch from a tiled source; de-tile it first"
        );
        debug_assert!(
            src.bounds().contains(&src_rect),
            "stretch source {src_rect:?} outside the {}x{} surface",
            src.width,
            src.height
        );
        // Never read outside the source, even if the caller got it wrong.
        let Some(src_rect) = src_rect.intersect(&src.bounds()) else {
            return;
        };
        let Some(vis) = dst_rect.intersect(&dst.bounds()) else {
            return;
        };
        let clips: Vec<Rect> = clips.iter().filter_map(|c| c.intersect(&vis)).collect();
        if clips.is_empty() {
            return;
        }
        let fx = stretch_factor(src_rect.w, dst_rect.w);
        let fy = stretch_factor(src_rect.h, dst_rect.h);
        let skip = |n: i32, f: u32| ((n as u64 * f as u64) >> 16) as i32;
        let sx = skip(vis.x - dst_rect.x, fx);
        let sy = skip(vis.y - dst_rect.y, fy);
        let src_rect = Rect::new(
            src_rect.x + sx,
            src_rect.y + sy,
            src_rect.w - sx,
            src_rect.h - sy,
        );

        for chunk in clips.chunks(OP_RECTS_MAX) {
            self.dst_block(dst, VIVS_DE_DEST_CONFIG_COMMAND_STRETCH_BLT);
            self.src_block(src);
            self.src_rect(&src_rect);
            self.blend_block(blend, src.has_alpha);
            self.state(VIVS_DE_STRETCH_FACTOR_LOW, VIVS_DE_STRETCH_FACTOR_LOW_X(fx));
            self.state(
                VIVS_DE_STRETCH_FACTOR_HIGH,
                VIVS_DE_STRETCH_FACTOR_HIGH_Y(fy),
            );
            for c in chunk {
                self.clip(c);
                self.draw_rects(std::slice::from_ref(&vis));
            }
            self.finish_op();
        }
    }

    /// One-pass 3-tap bilinear filter blit of `src_rect` (in source pixels, fractional) of a
    /// LINEAR `src` onto `dst_rect` of `dst`, writing only inside `windows`.
    ///
    /// The video rasterizer has no clip, so damage is drawn as target windows: each window is
    /// intersected with `dst_rect` and the target, empty ones are dropped and every other one is
    /// one VR kick whose source origin is the whole rect's advanced by whole steps (so window
    /// seams sample exactly as a single window would). Destination pixel `dst_rect.x + i`
    /// samples `src_rect.x + (i + 0.5)·step − 0.5` (GL centre sampling, see [`vr_axis`]); reads
    /// clamp to `src_bounds` (`VR_SOURCE_IMAGE`, normally the whole source surface, never past
    /// it).
    ///
    /// Hardware limits, measured on the i.MX8MP GC520L (rev 0x5341): only 3 taps (1 and 9 hang
    /// the core), and never from a tiled or super-tiled source (that MMU-faults the core): such
    /// a call is a bug and emits nothing. Each op ends with a full stall barrier
    /// ([`Self::finish_vr_op`]).
    ///
    /// A YUV `src` is converted to RGB on the way (`PE_CONTROL.YUVRGB`, BT.601 limited range)
    /// and blended as XRGB; its U/V planes are programmed with the source. One pass per target
    /// window (`ONE_PASS_FILTER_BLT`).
    #[allow(clippy::too_many_arguments)]
    pub fn filter(
        &mut self,
        dst: &SurfDesc,
        src: &SurfDesc,
        blend: Blend,
        src_rect: (f64, f64, f64, f64),
        dst_rect: Rect,
        src_bounds: Rect,
        windows: &[Rect],
    ) {
        debug_assert_eq!(
            src.tiling,
            Tiling::Linear,
            "filter from a tiled source faults the core; de-tile it first"
        );
        if src.tiling != Tiling::Linear {
            return;
        }
        let (sx, sy, sw, sh) = src_rect;
        if !(sx.is_finite() && sy.is_finite() && sw.is_finite() && sh.is_finite())
            || sw <= 0.0
            || sh <= 0.0
        {
            return;
        }
        let Some(bounds) = src_bounds.intersect(&src.bounds()) else {
            return;
        };
        let Some(vis) = dst_rect.intersect(&dst.bounds()) else {
            return;
        };
        // Last line of defence: the VR never ran on a target or source window above the core's
        // 8192 px, and the clip fields wrap; the Frame plans around this (`filter_chain`).
        let max = MAX_DIM as i32;
        if vis.w > max || vis.h > max || bounds.w > max || bounds.h > max {
            debug_assert!(
                false,
                "filter window above MAX_DIM: target {vis:?}, source {bounds:?}"
            );
            return;
        }
        let windows: Vec<Rect> = windows.iter().filter_map(|w| w.intersect(&vis)).collect();
        if windows.is_empty() {
            return;
        }
        let h = vr_axis(sx, sw, dst_rect.w);
        let v = vr_axis(sy, sh, dst_rect.h);
        let kernel = bilinear_kernel_3tap();

        for chunk in windows.chunks(OP_RECTS_MAX) {
            // One pass, 3 taps, block walker on auto (all BW_CONFIG bits 0); both persist across
            // submits and processes, so every op sets them, and the HORI/VERTI kernel tables.
            self.state(
                VIVS_DE_VR_CONFIG_EX,
                VIVS_DE_VR_CONFIG_EX_VERTICAL_LINE_WIDTH_AUTO | VIVS_DE_VR_CONFIG_EX_FILTER_TAP(3),
            );
            self.state(VIVS_DE_BW_CONFIG, 0);
            self.load_state(VIVS_DE_HORI_FILTER_KERNEL(0), &kernel);
            self.load_state(VIVS_DE_VERTI_FILTER_KERNEL(0), &kernel);
            self.dst_block(dst, VIVS_DE_DEST_CONFIG_COMMAND_ONE_PASS_FILTER_BLT);
            self.vr_src_block(src);
            // After the dst block's reset to 0: YUV→RGB for a YUV source.
            if src.is_yuv() {
                self.state(VIVS_DE_PE_CONTROL, YUV_TO_RGB_601);
            }
            self.blend_block(blend, src.has_alpha);
            self.state(
                VIVS_DE_STRETCH_FACTOR_LOW,
                VIVS_DE_STRETCH_FACTOR_LOW_X(h.step),
            );
            self.state(
                VIVS_DE_STRETCH_FACTOR_HIGH,
                VIVS_DE_STRETCH_FACTOR_HIGH_Y(v.step),
            );
            let (l, t) = (bounds.x as u32, bounds.y as u32);
            let (r, b) = ((bounds.x + bounds.w) as u32, (bounds.y + bounds.h) as u32);
            self.state(
                VIVS_DE_VR_SOURCE_IMAGE_LOW,
                VIVS_DE_VR_SOURCE_IMAGE_LOW_LEFT(l) | VIVS_DE_VR_SOURCE_IMAGE_LOW_TOP(t),
            );
            self.state(
                VIVS_DE_VR_SOURCE_IMAGE_HIGH,
                VIVS_DE_VR_SOURCE_IMAGE_HIGH_RIGHT(r) | VIVS_DE_VR_SOURCE_IMAGE_HIGH_BOTTOM(b),
            );
            for w in chunk {
                // Windows lie inside dst_rect, so the offsets are >= 0; 16.16 wraps mod 2^32.
                let ox = h
                    .origin
                    .wrapping_add(((w.x - dst_rect.x) as u32).wrapping_mul(h.step));
                let oy = v
                    .origin
                    .wrapping_add(((w.y - dst_rect.y) as u32).wrapping_mul(v.step));
                self.vr_kick(ox, oy, w);
            }
            self.finish_vr_op();
        }
    }

    /// A full stall barrier as an op of its own: everything before it has written memory before
    /// anything after it runs. Between a de-tile blit and the filter op reading its target.
    pub fn barrier(&mut self) {
        self.finish_vr_op();
    }

    /// Word ranges of at most `max_words` each, cut only at op boundaries, covering every word
    /// once. A single op longer than `max_words` gets a range of its own.
    pub fn split_ops(&self, max_words: usize) -> Vec<Range<usize>> {
        let tail = (self.op_ends.last() != Some(&self.words.len()) && !self.words.is_empty())
            .then_some(self.words.len());
        let mut out = Vec::new();
        let (mut start, mut last) = (0, 0);
        for end in self.op_ends.iter().copied().chain(tail) {
            if end - start > max_words && last > start {
                out.push(start..last);
                start = last;
            }
            last = end;
        }
        if last > start {
            out.push(start..last);
        }
        out
    }

    /// The words of `range` (from [`Self::split_ops`]) as a buffer of their own: relocs and op
    /// ends rebased to the slice, every BO kept (so `BoId`s stay valid and alive until the
    /// slice is dropped).
    pub fn slice(&self, range: Range<usize>) -> CmdBuf {
        let start = range.start;
        CmdBuf {
            words: self.words[range.clone()].to_vec(),
            relocs: self
                .relocs
                .iter()
                .filter(|r| range.contains(&r.word))
                .map(|r| Reloc {
                    word: r.word - start,
                    ..*r
                })
                .collect(),
            op_ends: self
                .op_ends
                .iter()
                .filter(|&&e| e > start && e <= range.end)
                .map(|e| e - start)
                .collect(),
            bos: self.bos.clone(),
        }
    }

    // --- register blocks -------------------------------------------------------------------

    /// One register write.
    fn state(&mut self, addr: u32, value: u32) {
        self.load_state(addr, &[value]);
    }

    /// One register write whose value the kernel patches with `bo`'s GPU address + `offset`.
    fn reloc(&mut self, addr: u32, bo: BoId, offset: u32, write: bool) {
        let word = self.words.len() + 1;
        self.state(addr, 0);
        self.relocs.push(Reloc {
            word,
            bo,
            offset,
            write,
        });
    }

    /// Clip: writes are limited to `c` (bottom-right exclusive).
    fn clip(&mut self, c: &Rect) {
        let (x, y, x2, y2) = (
            c.x as u32,
            c.y as u32,
            (c.x + c.w) as u32,
            (c.y + c.h) as u32,
        );
        self.state(
            VIVS_DE_CLIP_TOP_LEFT,
            VIVS_DE_CLIP_TOP_LEFT_X(x) | VIVS_DE_CLIP_TOP_LEFT_Y(y),
        );
        self.state(
            VIVS_DE_CLIP_BOTTOM_RIGHT,
            VIVS_DE_CLIP_BOTTOM_RIGHT_X(x2) | VIVS_DE_CLIP_BOTTOM_RIGHT_Y(y2),
        );
    }

    /// Destination block: ROP, PE, tiling, rotation and full-target clip state, then the target itself.
    /// No rotation or mirror: `ROT_ANGLE` = 0 writes every field (no mask bit set).
    fn dst_block(&mut self, dst: &SurfDesc, command: u32) {
        self.dst_block_rot(dst, command, 0);
    }

    /// [`Self::dst_block`] with `rot_angle` as the `ROT_ANGLE` value.
    fn dst_block_rot(&mut self, dst: &SurfDesc, command: u32, rot_angle: u32) {
        debug_assert_eq!(dst.tiling, Tiling::Linear, "render targets are LINEAR");
        debug_assert!(dst.stride.is_multiple_of(4) && dst.offset.is_multiple_of(4));
        debug_assert!(
            dst.stride <= VIVS_DE_DEST_STRIDE_STRIDE__MASK,
            "stride above 18 bits"
        );
        // ROP 0xcc: plain source copy (for CLEAR the "source" is the clear colour).
        self.state(
            VIVS_DE_ROP,
            VIVS_DE_ROP_ROP_FG(0xcc) | VIVS_DE_ROP_ROP_BG(0xcc) | VIVS_DE_ROP_TYPE_ROP4,
        );
        // No YUV conversion (a filter from a YUV source sets it after this); dithering off.
        self.state(VIVS_DE_PE_CONTROL, 0);
        self.state(VIVS_DE_PE_DITHER_LOW, 0xffff_ffff);
        self.state(VIVS_DE_PE_DITHER_HIGH, 0xffff_ffff);
        self.state(VIVS_DE_CONFIG, 0);
        self.state(VIVS_DE_SRC_ORIGIN_FRACTION, 0);
        // The super-tile layout Mesa writes.
        self.state(
            VIVS_DE_TILE_CONFIG,
            VIVS_DE_TILE_CONFIG_SUPERTILE_VERSION(SUPERTILE_VERSION),
        );
        self.reloc(VIVS_DE_DEST_ADDRESS, dst.bo, dst.offset, true);
        self.state(VIVS_DE_DEST_STRIDE, dst.stride);
        self.state(
            VIVS_DE_DEST_ROTATION_HEIGHT,
            VIVS_DE_DEST_ROTATION_HEIGHT_HEIGHT(dst.height),
        );
        self.state(
            VIVS_DE_DEST_ROTATION_CONFIG,
            VIVS_DE_DEST_ROTATION_CONFIG_WIDTH(dst.width),
        );
        self.clip(&dst.bounds());
        self.state(
            VIVS_DE_DEST_CONFIG,
            command
                | VIVS_DE_DEST_CONFIG_FORMAT(dst.format)
                | VIVS_DE_DEST_CONFIG_SWIZZLE(DE_SWIZZLE_ARGB)
                | VIVS_DE_DEST_CONFIG_TILED_DISABLE
                | VIVS_DE_DEST_CONFIG_MINOR_TILED_DISABLE,
        );
        self.state(VIVS_DE_ROT_ANGLE, rot_angle);
    }

    /// Source block without the origin and size (see [`Self::src_rect`]).
    fn src_block(&mut self, src: &SurfDesc) {
        debug_assert!(src.stride.is_multiple_of(4) && src.offset.is_multiple_of(4));
        debug_assert!(
            src.stride <= VIVS_DE_SRC_STRIDE_STRIDE__MASK,
            "stride above 18 bits"
        );
        self.reloc(VIVS_DE_SRC_ADDRESS, src.bo, src.offset, false);
        self.state(VIVS_DE_SRC_STRIDE, src.stride);
        self.state(
            VIVS_DE_SRC_ROTATION_HEIGHT,
            VIVS_DE_SRC_ROTATION_HEIGHT_HEIGHT(src.height),
        );
        self.state(
            VIVS_DE_SRC_ROTATION_CONFIG,
            VIVS_DE_SRC_ROTATION_CONFIG_WIDTH(src.width),
        );
        // Weston MR !1622: both Vivante tiled layouts set SRC_CONFIG.TILED; super-tiled adds
        // SRC_EX_CONFIG.SUPER_TILED and reads with TILE_CONFIG.SUPERTILE_VERSION (dst_block).
        let tiled = match src.tiling {
            Tiling::Linear => VIVS_DE_SRC_CONFIG_TILED_DISABLE,
            Tiling::Tiled | Tiling::SuperTiled => VIVS_DE_SRC_CONFIG_TILED_ENABLE,
        };
        self.state(
            VIVS_DE_SRC_CONFIG,
            VIVS_DE_SRC_CONFIG_SOURCE_FORMAT(src.format)
                | VIVS_DE_SRC_CONFIG_SWIZZLE(DE_SWIZZLE_ARGB)
                | tiled,
        );
        let super_tiled = match src.tiling {
            Tiling::SuperTiled => VIVS_DE_SRC_EX_CONFIG_SUPER_TILED_ENABLE,
            Tiling::Linear | Tiling::Tiled => VIVS_DE_SRC_EX_CONFIG_SUPER_TILED_DISABLE,
        };
        self.state(VIVS_DE_SRC_EX_CONFIG, super_tiled);
    }

    /// The VR source: the VR reads address, stride and config only (not `SRC_ORIGIN`/`SIZE`,
    /// which it replaces with its own registers), plus a planar YUV source's U and V planes.
    /// LINEAR only (see [`Self::filter`]).
    fn vr_src_block(&mut self, src: &SurfDesc) {
        debug_assert!(src.stride.is_multiple_of(4) && src.offset.is_multiple_of(4));
        debug_assert!(
            src.stride <= VIVS_DE_SRC_STRIDE_STRIDE__MASK,
            "stride above 18 bits"
        );
        self.reloc(VIVS_DE_SRC_ADDRESS, src.bo, src.offset, false);
        self.state(VIVS_DE_SRC_STRIDE, src.stride);
        self.state(
            VIVS_DE_SRC_ROTATION_CONFIG,
            VIVS_DE_SRC_ROTATION_CONFIG_ROTATION_DISABLE,
        );
        self.state(
            VIVS_DE_SRC_CONFIG,
            VIVS_DE_SRC_CONFIG_PE10_SOURCE_FORMAT(src.format & 0xf)
                | VIVS_DE_SRC_CONFIG_LOCATION_MEMORY
                | VIVS_DE_SRC_CONFIG_PACK_PACKED8
                | VIVS_DE_SRC_CONFIG_SWIZZLE(DE_SWIZZLE_ARGB)
                | VIVS_DE_SRC_CONFIG_SOURCE_FORMAT(src.format)
                | VIVS_DE_SRC_CONFIG_TILED_DISABLE,
        );
        self.state(
            VIVS_DE_SRC_EX_CONFIG,
            VIVS_DE_SRC_EX_CONFIG_SUPER_TILED_DISABLE,
        );
        debug_assert_eq!(
            (src.u.is_some(), src.v.is_some()),
            match src.format {
                DE_FORMAT_NV12 => (true, false),
                DE_FORMAT_YV12 => (true, true),
                _ => (false, false),
            },
            "chroma planes of DE_FORMAT {:#x}",
            src.format
        );
        if let Some(u) = src.u {
            debug_assert!(u.stride.is_multiple_of(4) && u.offset.is_multiple_of(4));
            self.reloc(VIVS_DE_UPLANE_ADDRESS, u.bo, u.offset, false);
            self.state(
                VIVS_DE_UPLANE_STRIDE,
                VIVS_DE_UPLANE_STRIDE_STRIDE(u.stride),
            );
        }
        if let Some(v) = src.v {
            debug_assert!(v.stride.is_multiple_of(4) && v.offset.is_multiple_of(4));
            self.reloc(VIVS_DE_VPLANE_ADDRESS, v.bo, v.offset, false);
            self.state(
                VIVS_DE_VPLANE_STRIDE,
                VIVS_DE_VPLANE_STRIDE_STRIDE(v.stride),
            );
        }
    }

    /// One VR draw of target window `w`, its first pixel sampling `(ox, oy)`.
    fn vr_kick(&mut self, ox: u32, oy: u32, w: &Rect) {
        debug_assert!(!w.is_empty() && w.x >= 0 && w.y >= 0);
        let (x, y, x2, y2) = (
            w.x as u32,
            w.y as u32,
            (w.x + w.w) as u32,
            (w.y + w.h) as u32,
        );
        self.state(
            VIVS_DE_VR_SOURCE_ORIGIN_LOW,
            VIVS_DE_VR_SOURCE_ORIGIN_LOW_X(ox),
        );
        self.state(
            VIVS_DE_VR_SOURCE_ORIGIN_HIGH,
            VIVS_DE_VR_SOURCE_ORIGIN_HIGH_Y(oy),
        );
        self.state(
            VIVS_DE_VR_TARGET_WINDOW_LOW,
            VIVS_DE_VR_TARGET_WINDOW_LOW_LEFT(x) | VIVS_DE_VR_TARGET_WINDOW_LOW_TOP(y),
        );
        self.state(
            VIVS_DE_VR_TARGET_WINDOW_HIGH,
            VIVS_DE_VR_TARGET_WINDOW_HIGH_RIGHT(x2) | VIVS_DE_VR_TARGET_WINDOW_HIGH_BOTTOM(y2),
        );
        self.state(VIVS_DE_VR_CONFIG, VIVS_DE_VR_CONFIG_START_ONE_PASS_BLIT);
    }

    /// Source origin and size of the next draw.
    fn src_rect(&mut self, r: &Rect) {
        let (x, y, w, h) = (r.x as u32, r.y as u32, r.w as u32, r.h as u32);
        self.state(
            VIVS_DE_SRC_ORIGIN,
            VIVS_DE_SRC_ORIGIN_X(x) | VIVS_DE_SRC_ORIGIN_Y(y),
        );
        self.state(
            VIVS_DE_SRC_SIZE,
            VIVS_DE_SRC_SIZE_X(w) | VIVS_DE_SRC_SIZE_Y(h),
        );
    }

    /// Every blend and colour-multiply register, every op. The colour-multiply stage
    /// runs even with blending off and 2D state persists across submits, so `Copy` resets it or
    /// a previous op's global premultiply would scale this copy (measured on the i.MX8MP GC520L,
    /// rev 0x5341).
    fn blend_block(&mut self, blend: Blend, src_alpha: bool) {
        let (control, global, modes, multiply) = match blend {
            Blend::Copy => (
                VIVS_DE_ALPHA_CONTROL_ENABLE_OFF,
                0xff00_0000,
                VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_NORMAL
                    | VIVS_DE_ALPHA_MODES_SRC_BLENDING_MODE(DE_BLENDMODE_ONE)
                    | VIVS_DE_ALPHA_MODES_DST_BLENDING_MODE(DE_BLENDMODE_ZERO),
                VIVS_DE_COLOR_MULTIPLY_MODES_SRC_PREMULTIPLY_DISABLE
                    | VIVS_DE_COLOR_MULTIPLY_MODES_DST_PREMULTIPLY_DISABLE
                    | VIVS_DE_COLOR_MULTIPLY_MODES_SRC_GLOBAL_PREMULTIPLY_DISABLE
                    | VIVS_DE_COLOR_MULTIPLY_MODES_DST_DEMULTIPLY_DISABLE,
            ),
            // Premultiplied OVER: src ONE, dst INVERSED (1 - src alpha).
            Blend::Over { global_alpha } => {
                let faded = global_alpha < 255;
                let alpha_mode = match (faded, src_alpha) {
                    // Per-pixel alpha scaled by the global one.
                    (true, true) => VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_SCALED,
                    // XRGB: alpha in memory is undefined; use the global alpha (255 = opaque).
                    (_, false) => VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_GLOBAL,
                    (false, true) => VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_NORMAL,
                };
                // A fade also scales the premultiplied colour by the global alpha.
                let global_premultiply = if faded {
                    VIVS_DE_COLOR_MULTIPLY_MODES_SRC_GLOBAL_PREMULTIPLY_ALPHA
                } else {
                    VIVS_DE_COLOR_MULTIPLY_MODES_SRC_GLOBAL_PREMULTIPLY_DISABLE
                };
                (
                    VIVS_DE_ALPHA_CONTROL_ENABLE_ON,
                    (global_alpha as u32) << 24,
                    alpha_mode
                        | VIVS_DE_ALPHA_MODES_SRC_BLENDING_MODE(DE_BLENDMODE_ONE)
                        | VIVS_DE_ALPHA_MODES_DST_BLENDING_MODE(DE_BLENDMODE_INVERSED),
                    global_premultiply
                        | VIVS_DE_COLOR_MULTIPLY_MODES_SRC_PREMULTIPLY_DISABLE
                        | VIVS_DE_COLOR_MULTIPLY_MODES_DST_PREMULTIPLY_DISABLE
                        | VIVS_DE_COLOR_MULTIPLY_MODES_DST_DEMULTIPLY_DISABLE,
                )
            }
        };
        self.blend_regs(BlendRegs {
            control,
            global,
            modes,
            multiply,
        });
    }

    fn blend_regs(&mut self, r: BlendRegs) {
        self.state(VIVS_DE_ALPHA_CONTROL, r.control);
        self.state(VIVS_DE_GLOBAL_SRC_COLOR, r.global);
        self.state(VIVS_DE_ALPHA_MODES, r.modes);
        self.state(VIVS_DE_COLOR_MULTIPLY_MODES, r.multiply);
    }

    /// `DRAW_2D` commands of at most 256 rects. The rects must be non-empty and
    /// inside the target.
    fn draw_rects(&mut self, rects: &[Rect]) {
        for chunk in rects.chunks(DRAW_2D_MAX) {
            // The count field is 8 bits wide; 256 is encoded as 0.
            self.push(
                VIV_FE_DRAW_2D_HEADER_OP_DRAW_2D
                    | VIV_FE_DRAW_2D_HEADER_COUNT(chunk.len() as u32 & 0xff),
            );
            // Pad so the rects stay 64-bit aligned.
            self.push(0xdead_beef);
            for r in chunk {
                debug_assert!(!r.is_empty() && r.x >= 0 && r.y >= 0);
                let (x, y, x2, y2) = (
                    r.x as u32,
                    r.y as u32,
                    (r.x + r.w) as u32,
                    (r.y + r.h) as u32,
                );
                self.push(VIV_FE_DRAW_2D_TOP_LEFT_X(x) | VIV_FE_DRAW_2D_TOP_LEFT_Y(y));
                self.push(VIV_FE_DRAW_2D_BOTTOM_RIGHT_X(x2) | VIV_FE_DRAW_2D_BOTTOM_RIGHT_Y(y2));
            }
        }
    }

    /// End an op: flush the PE2D cache, mark the boundary. No barrier: consecutive DRAW_2D ops
    /// need none (measured on the i.MX8MP GC520L, rev 0x5341).
    fn finish_op(&mut self) {
        self.state(VIVS_GL_FLUSH_CACHE, VIVS_GL_FLUSH_CACHE_PE2D);
        self.end_op();
    }

    /// End a video-rasterizer op with a full stall barrier: three writes to state 0x4, the
    /// PE2D flush, then SEMAPHORE and STALL FE→PE, and mark the boundary. Every VR pass validated
    /// on hardware had this stall after it; the no-barrier result for DRAW_2D chains does not
    /// cover a VR kick followed by the next op's state loads.
    fn finish_vr_op(&mut self) {
        self.stall_barrier();
        self.end_op();
    }

    /// A full stall barrier inside an op: three writes to state 0x4, the PE2D flush, then
    /// SEMAPHORE and STALL FE→PE.
    fn stall_barrier(&mut self) {
        // As Weston MR !1622 does: writes to state 0x4 before the flush.
        for _ in 0..3 {
            self.state(1 << 2, 0);
        }
        self.state(VIVS_GL_FLUSH_CACHE, VIVS_GL_FLUSH_CACHE_PE2D);
        self.state(
            VIVS_GL_SEMAPHORE_TOKEN,
            VIVS_GL_SEMAPHORE_TOKEN_FROM(SYNC_RECIPIENT_FE)
                | VIVS_GL_SEMAPHORE_TOKEN_TO(SYNC_RECIPIENT_PE),
        );
        self.push(VIV_FE_STALL_HEADER_OP_STALL);
        self.push(
            VIV_FE_STALL_TOKEN_FROM(SYNC_RECIPIENT_FE) | VIV_FE_STALL_TOKEN_TO(SYNC_RECIPIENT_PE),
        );
    }
}

/// 16.16 source step per destination pixel, endpoint to endpoint (Weston MR !1622's convention).
/// 0 when either side is a single pixel: every destination pixel samples the first source pixel.
fn stretch_factor(src: i32, dst: i32) -> u32 {
    if dst <= 1 || src <= 1 {
        return 0;
    }
    (((src as u64 - 1) << 16) / (dst as u64 - 1)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_state_one_value_is_header_plus_value() {
        let mut c = CmdBuf::default();
        c.load_state(GL_FLUSH_CACHE, &[GL_FLUSH_CACHE_PE2D]);
        c.end_op();
        assert_eq!(c.words, vec![0x0801_0e03, 0x8]);
        assert_eq!(c.op_ends, vec![2]);
    }

    #[test]
    fn load_state_pads_to_64_bits() {
        let mut c = CmdBuf::default();
        c.load_state(0x1200, &[1, 2]);
        assert_eq!(c.words, vec![0x0802_0480, 1, 2, 0]);
    }

    // --- stream decoder -------------------------------------------------------------------

    #[derive(Debug)]
    enum Cmd {
        /// `at` is the index of the header word.
        State {
            at: usize,
            addr: u32,
            values: Vec<u32>,
        },
        Draw {
            rects: Vec<(u32, u32)>,
        },
        Stall {
            token: u32,
        },
    }

    /// Decode a stream (or an op-aligned slice of it); panics on anything malformed.
    fn decode(words: &[u32], base: usize) -> Vec<Cmd> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < words.len() {
            assert!(
                (base + i).is_multiple_of(2),
                "command header at odd word {}",
                base + i
            );
            let h = words[i];
            match h >> 27 {
                1 => {
                    let n = ((h >> 16) & 0x3ff) as usize;
                    assert!(n > 0);
                    let addr = (h & 0xffff) << 2;
                    out.push(Cmd::State {
                        at: base + i,
                        addr,
                        values: words[i + 1..i + 1 + n].to_vec(),
                    });
                    i += 1 + n;
                    if !(1 + n).is_multiple_of(2) {
                        assert_eq!(words[i], 0, "LOAD_STATE pad word");
                        i += 1;
                    }
                }
                4 => {
                    let n = match (h >> 8) & 0xff {
                        0 => 256,
                        n => n as usize,
                    };
                    let rects = (0..n)
                        .map(|k| (words[i + 2 + 2 * k], words[i + 3 + 2 * k]))
                        .collect();
                    out.push(Cmd::Draw { rects });
                    i += 2 + 2 * n;
                }
                9 => {
                    out.push(Cmd::Stall {
                        token: words[i + 1],
                    });
                    i += 2;
                }
                op => panic!("unknown opcode {op} at word {}", base + i),
            }
        }
        assert_eq!(i, words.len(), "stream ends inside a command");
        out
    }

    fn op_range(c: &CmdBuf, op: usize) -> Range<usize> {
        let start = if op == 0 { 0 } else { c.op_ends[op - 1] };
        start..c.op_ends[op]
    }

    fn decode_op(c: &CmdBuf, op: usize) -> Vec<Cmd> {
        let r = op_range(c, op);
        decode(&c.words[r.clone()], r.start)
    }

    /// Every value written to `addr`, in order.
    fn writes(cmds: &[Cmd], addr: u32) -> Vec<u32> {
        cmds.iter()
            .flat_map(|c| match c {
                Cmd::State {
                    addr: a, values, ..
                } => values
                    .iter()
                    .enumerate()
                    .filter(|(k, _)| *a + 4 * *k as u32 == addr)
                    .map(|(_, v)| *v)
                    .collect(),
                Cmd::Draw { .. } | Cmd::Stall { .. } => Vec::new(),
            })
            .collect()
    }

    fn last_write(cmds: &[Cmd], addr: u32) -> u32 {
        *writes(cmds, addr)
            .last()
            .unwrap_or_else(|| panic!("no write to {addr:#x}"))
    }

    fn draw_counts(cmds: &[Cmd]) -> Vec<usize> {
        cmds.iter()
            .filter_map(|c| match c {
                Cmd::Draw { rects } => Some(rects.len()),
                _ => None,
            })
            .collect()
    }

    fn surf(bo: usize, w: u32, h: u32, tiling: Tiling, has_alpha: bool) -> SurfDesc {
        SurfDesc {
            bo: BoId(bo),
            offset: 64 * bo as u32,
            stride: w * 4,
            width: w,
            height: h,
            format: if has_alpha {
                DE_FORMAT_A8R8G8B8
            } else {
                DE_FORMAT_X8R8G8B8
            },
            tiling,
            has_alpha,
            u: None,
            v: None,
        }
    }

    fn dst() -> SurfDesc {
        surf(0, 100, 80, Tiling::Linear, true)
    }

    fn src(tiling: Tiling) -> SurfDesc {
        surf(1, 64, 64, tiling, true)
    }

    const R: Rect = Rect::new(4, 4, 16, 16);

    // --- the brief's tests ----------------------------------------------------------------

    #[test]
    fn copy_after_fade_resets_colour_multiply() {
        let mut c = CmdBuf::new_for_test();
        c.blit(
            &dst(),
            &src(Tiling::Linear),
            Blend::Over { global_alpha: 64 },
            &[(R, R)],
        );
        c.blit(&dst(), &src(Tiling::Linear), Blend::Copy, &[(R, R)]);
        assert_eq!(c.op_ends.len(), 2);

        let fade = decode_op(&c, 0);
        assert_eq!(
            last_write(&fade, VIVS_DE_ALPHA_CONTROL),
            VIVS_DE_ALPHA_CONTROL_ENABLE_ON
        );
        assert_eq!(last_write(&fade, VIVS_DE_GLOBAL_SRC_COLOR), 64 << 24);
        assert_eq!(
            last_write(&fade, VIVS_DE_COLOR_MULTIPLY_MODES),
            VIVS_DE_COLOR_MULTIPLY_MODES_SRC_GLOBAL_PREMULTIPLY_ALPHA
        );
        assert_eq!(
            last_write(&fade, VIVS_DE_ALPHA_MODES),
            VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_SCALED
                | VIVS_DE_ALPHA_MODES_SRC_BLENDING_MODE(DE_BLENDMODE_ONE)
                | VIVS_DE_ALPHA_MODES_DST_BLENDING_MODE(DE_BLENDMODE_INVERSED)
        );

        let copy = decode_op(&c, 1);
        assert_eq!(last_write(&copy, VIVS_DE_COLOR_MULTIPLY_MODES), 0);
        assert_eq!(
            last_write(&copy, VIVS_DE_ALPHA_CONTROL),
            VIVS_DE_ALPHA_CONTROL_ENABLE_OFF
        );
    }

    #[test]
    fn every_op_reemits_tile_config_v2() {
        let mut c = CmdBuf::new_for_test();
        c.clear(&dst(), 0xff00_ff00, &[R]);
        c.blit(&dst(), &src(Tiling::SuperTiled), Blend::Copy, &[(R, R)]);
        c.stretch(
            &dst(),
            &src(Tiling::Linear),
            Blend::Over { global_alpha: 255 },
            Rect::new(0, 0, 64, 64),
            Rect::new(0, 0, 32, 32),
            &[Rect::new(0, 0, 32, 32)],
        );
        assert_eq!(c.op_ends.len(), 3);
        for op in 0..3 {
            let cmds = decode_op(&c, op);
            let tile = writes(&cmds, VIVS_DE_TILE_CONFIG);
            assert_eq!(tile.len(), 1, "op {op}");
            assert_eq!(
                tile[0] & VIVS_DE_TILE_CONFIG_SUPERTILE_VERSION__MASK,
                2,
                "op {op}"
            );
            assert_eq!(last_write(&cmds, VIVS_DE_ROT_ANGLE), 0, "op {op}");
            assert_eq!(
                writes(&cmds, VIVS_DE_COLOR_MULTIPLY_MODES).len(),
                1,
                "op {op}"
            );
            assert_eq!(writes(&cmds, VIVS_DE_ALPHA_CONTROL).len(), 1, "op {op}");
            assert_eq!(
                last_write(&cmds, VIVS_GL_FLUSH_CACHE),
                VIVS_GL_FLUSH_CACHE_PE2D,
                "op {op}"
            );
            assert!(matches!(
                cmds.last(),
                Some(Cmd::State {
                    addr: VIVS_GL_FLUSH_CACHE,
                    ..
                })
            ));
        }
    }

    #[test]
    fn draw_rects_splits_at_256() {
        let mut c = CmdBuf::new_for_test();
        let rects: Vec<Rect> = (0..600)
            .map(|i| Rect::new(i % 100, i / 100, 1, 1))
            .collect();
        c.clear(&dst(), 0xffff_ffff, &rects);
        assert_eq!(c.op_ends.len(), 1);
        let cmds = decode_op(&c, 0);
        assert_eq!(draw_counts(&cmds), vec![256, 256, 88]);
        // The rects come out in order, as (x | y << 16, x2 | y2 << 16).
        let drawn: Vec<(u32, u32)> = cmds
            .iter()
            .flat_map(|c| match c {
                Cmd::Draw { rects } => rects.clone(),
                _ => Vec::new(),
            })
            .collect();
        let want: Vec<(u32, u32)> = rects
            .iter()
            .map(|r| {
                let (x, y) = (r.x as u32, r.y as u32);
                (x | y << 16, (x + 1) | (y + 1) << 16)
            })
            .collect();
        assert_eq!(drawn, want);
    }

    #[test]
    fn empty_rect_lists_emit_no_draw() {
        let mut c = CmdBuf::new_for_test();
        c.clear(&dst(), 0, &[]);
        c.blit(&dst(), &src(Tiling::Linear), Blend::Copy, &[]);
        c.stretch(
            &dst(),
            &src(Tiling::Linear),
            Blend::Copy,
            Rect::new(0, 0, 8, 8),
            Rect::new(0, 0, 16, 16),
            &[],
        );
        // Rects that are empty or wholly outside the target emit nothing either.
        c.clear(
            &dst(),
            0,
            &[
                Rect::new(0, 0, 0, 5),
                Rect::new(-20, -20, 10, 10),
                Rect::new(100, 0, 5, 5),
            ],
        );
        c.blit(
            &dst(),
            &src(Tiling::Linear),
            Blend::Copy,
            &[(Rect::new(70, 0, 4, 4), Rect::new(0, 0, 4, 4))],
        );
        assert!(c.words.is_empty());
        assert!(c.op_ends.is_empty());
        assert!(c.relocs.is_empty());
    }

    #[test]
    fn relocs_point_at_address_words() {
        let mut c = CmdBuf::new_for_test();
        let (d, s) = (dst(), src(Tiling::Linear));
        c.blit(&d, &s, Blend::Copy, &[(R, R)]);
        let cmds = decode(&c.words, 0);
        let value_word = |addr| {
            let at: Vec<usize> = cmds
                .iter()
                .filter_map(|c| match c {
                    Cmd::State {
                        at,
                        addr: a,
                        values,
                    } if *a == addr => {
                        assert_eq!(values.len(), 1);
                        Some(*at + 1)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(at.len(), 1, "{addr:#x}");
            at[0]
        };
        let src_word = value_word(VIVS_DE_SRC_ADDRESS);
        let dst_word = value_word(VIVS_DE_DEST_ADDRESS);
        let mut want = vec![
            Reloc {
                word: src_word,
                bo: s.bo,
                offset: s.offset,
                write: false,
            },
            Reloc {
                word: dst_word,
                bo: d.bo,
                offset: d.offset,
                write: true,
            },
        ];
        want.sort_by_key(|r| r.word);
        assert_eq!(c.relocs, want);
        // What `Device::submit` requires: strictly increasing, inside the stream.
        assert!(c.relocs.windows(2).all(|w| w[0].word < w[1].word));
        assert!(c.relocs.iter().all(|r| r.word < c.words.len()));
    }

    #[test]
    fn supertiled_source_sets_tiled_and_super_tiled_bits() {
        let cfg = |tiling| {
            let mut c = CmdBuf::new_for_test();
            c.blit(&dst(), &src(tiling), Blend::Copy, &[(R, R)]);
            let cmds = decode(&c.words, 0);
            (
                last_write(&cmds, VIVS_DE_SRC_CONFIG) & VIVS_DE_SRC_CONFIG_TILED__MASK,
                last_write(&cmds, VIVS_DE_SRC_EX_CONFIG) & VIVS_DE_SRC_EX_CONFIG_SUPER_TILED__MASK,
            )
        };
        assert_eq!(
            cfg(Tiling::SuperTiled),
            (
                VIVS_DE_SRC_CONFIG_TILED_ENABLE,
                VIVS_DE_SRC_EX_CONFIG_SUPER_TILED_ENABLE
            )
        );
        assert_eq!(cfg(Tiling::Tiled), (VIVS_DE_SRC_CONFIG_TILED_ENABLE, 0));
        assert_eq!(cfg(Tiling::Linear), (0, 0));
    }

    #[test]
    fn chunking_over_1024_rects() {
        use super::super::device::STREAM_WORDS;
        const N: usize = 2500;
        let at = |k: usize, w: usize, h: usize| Rect::new((k % w) as i32, (k / w % h) as i32, 1, 1);
        let (d, s) = (dst(), src(Tiling::Linear));
        // Rects drawn (DRAW_2D rects, or VR kicks for the filter) in each op of `c`.
        let per_op = |c: &CmdBuf, vr: bool| -> Vec<usize> {
            (0..c.op_ends.len())
                .map(|op| {
                    let cmds = decode_op(c, op);
                    if vr {
                        kicks(&cmds).len()
                    } else {
                        draw_counts(&cmds).iter().sum()
                    }
                })
                .collect()
        };
        let rects = |w, h| (0..N).map(|k| at(k, w, h)).collect::<Vec<_>>();
        let (fills, clips, windows) = (rects(100, 80), rects(60, 60), rects(32, 32));
        let pairs: Vec<(Rect, Rect)> = rects(64, 64).into_iter().map(|r| (r, r)).collect();
        type Call<'a> = (&'a str, bool, Box<dyn Fn(&mut CmdBuf) + 'a>);
        let calls: [Call<'_>; 4] = [
            (
                "clear",
                false,
                Box::new(|c| c.clear(&d, 0xff00_00ff, &fills)),
            ),
            (
                "blit",
                false,
                Box::new(|c| c.blit(&d, &s, Blend::Over { global_alpha: 200 }, &pairs)),
            ),
            (
                "stretch",
                false,
                Box::new(|c| {
                    let (sr, dr) = (Rect::new(0, 0, 10, 10), Rect::new(0, 0, 60, 60));
                    c.stretch(&d, &s, Blend::Copy, sr, dr, &clips)
                }),
            ),
            (
                "filter",
                true,
                Box::new(|c| {
                    c.filter(
                        &d,
                        &s,
                        Blend::Copy,
                        (0.0, 0.0, 64.0, 64.0),
                        Rect::new(0, 0, 32, 32),
                        s.bounds(),
                        &windows,
                    )
                }),
            ),
        ];
        let limit = STREAM_WORDS as usize - 64;
        for (name, vr, call) in &calls {
            let mut c = CmdBuf::new_for_test();
            call(&mut c);
            assert_eq!(c.op_ends.len(), N.div_ceil(OP_RECTS_MAX), "{name}");
            let drawn = per_op(&c, *vr);
            assert!(
                drawn.iter().all(|&n| n <= OP_RECTS_MAX),
                "{name}: {drawn:?}"
            );
            assert_eq!(drawn.iter().sum::<usize>(), N, "{name}");
            // Even a full op of the costliest kind fits one submit, so no range is over the limit.
            let ranges = c.split_ops(limit);
            assert!(
                ranges.iter().all(|r| r.len() <= limit),
                "{name}: {ranges:?}"
            );
            assert_eq!(ranges.first().map(|r| r.start), Some(0), "{name}");
            assert!(
                ranges.windows(2).all(|w| w[0].end == w[1].start),
                "{name}: {ranges:?}"
            );
            assert_eq!(ranges.last().map(|r| r.end), Some(c.len()), "{name}");
        }
    }

    #[test]
    fn split_at_op_boundaries() {
        let mut c = CmdBuf::new_for_test();
        for i in 0..50 {
            let n = 1 + (i * 7) % 13;
            let rects: Vec<Rect> = (0..n).map(|k| Rect::new(k, i, 1, 1)).collect();
            match i % 3 {
                0 => c.clear(&dst(), i as u32, &rects),
                1 => {
                    let pairs: Vec<(Rect, Rect)> = rects.iter().map(|r| (*r, *r)).collect();
                    c.blit(
                        &dst(),
                        &src(Tiling::Linear),
                        Blend::Over { global_alpha: 200 },
                        &pairs,
                    )
                }
                _ => c.stretch(
                    &dst(),
                    &src(Tiling::Linear),
                    Blend::Copy,
                    Rect::new(0, 0, 10, 10),
                    Rect::new(0, 0, 60, 60),
                    &rects,
                ),
            }
        }
        assert_eq!(c.op_ends.len(), 50);
        let longest_op = (0..50).map(|op| op_range(&c, op).len()).max().unwrap();
        for max in [
            longest_op,
            longest_op + 1,
            2 * longest_op + 3,
            1000,
            c.len(),
            usize::MAX,
        ] {
            let ranges = c.split_ops(max);
            assert_eq!(ranges.first().unwrap().start, 0, "max {max}");
            assert_eq!(ranges.last().unwrap().end, c.len(), "max {max}");
            for w in ranges.windows(2) {
                assert_eq!(w[0].end, w[1].start, "max {max}");
            }
            for r in &ranges {
                assert!(!r.is_empty() && r.len() <= max, "max {max}: {r:?}");
                assert!(
                    c.op_ends.contains(&r.end),
                    "max {max}: cut inside an op at {}",
                    r.end
                );
                decode(&c.words[r.clone()], r.start);
            }
            if max >= c.len() {
                assert_eq!(ranges.len(), 1);
            }
        }
        // An op longer than the limit still gets a range of its own.
        let ranges = c.split_ops(1);
        assert_eq!(ranges.len(), 50);
    }

    #[test]
    fn slice_rebases_relocs_and_op_ends() {
        let mut c = CmdBuf::new_for_test();
        for i in 0..30 {
            let r = Rect::new(i, i, 4, 4);
            match i % 3 {
                0 => c.clear(&dst(), i as u32, &[r]),
                1 => c.blit(&dst(), &src(Tiling::SuperTiled), Blend::Copy, &[(r, r)]),
                _ => c.stretch(
                    &dst(),
                    &src(Tiling::Linear),
                    Blend::Over { global_alpha: 99 },
                    Rect::new(0, 0, 8, 8),
                    Rect::new(0, 0, 40, 40),
                    &[r],
                ),
            }
        }
        let ranges = c.split_ops(c.len() / 4);
        assert!(ranges.len() >= 4);
        let mut relocs = Vec::new();
        let mut op_ends = Vec::new();
        for range in &ranges {
            let s = c.slice(range.clone());
            assert_eq!(s.words, c.words[range.clone()]);
            assert!(s.relocs.windows(2).all(|w| w[0].word < w[1].word));
            assert!(s.relocs.iter().all(|r| r.word < s.words.len()));
            assert_eq!(s.op_ends.last(), Some(&s.words.len()));
            // Every BO a reloc names is in the slice's list, i.e. kept alive by the slice.
            assert_eq!(s.bos.len(), c.bos.len());
            decode(&s.words, 0);
            relocs.extend(s.relocs.iter().map(|r| Reloc {
                word: r.word + range.start,
                ..*r
            }));
            op_ends.extend(s.op_ends.iter().map(|e| e + range.start));
        }
        assert_eq!(relocs, c.relocs);
        assert_eq!(op_ends, c.op_ends);
    }

    #[test]
    fn partial_rects_are_clipped_to_target() {
        let all_draws = |cmds: &[Cmd]| -> Vec<(u32, u32)> {
            cmds.iter()
                .flat_map(|c| match c {
                    Cmd::Draw { rects } => rects.clone(),
                    _ => Vec::new(),
                })
                .collect()
        };
        let xy = |x: u32, y: u32| x | y << 16;

        // Clear: (-5,-5,10,10) on a 100x80 target draws (0,0)-(5,5).
        let mut c = CmdBuf::new_for_test();
        c.clear(
            &dst(),
            0,
            &[Rect::new(-5, -5, 10, 10), Rect::new(95, 75, 10, 10)],
        );
        assert_eq!(
            all_draws(&decode(&c.words, 0)),
            vec![(xy(0, 0), xy(5, 5)), (xy(95, 75), xy(100, 80))]
        );

        // Blit: dst sticking out left/top moves the source origin with it; src sticking out of
        // the 64x64 source shrinks the dst.
        let mut c = CmdBuf::new_for_test();
        c.blit(
            &dst(),
            &src(Tiling::Linear),
            Blend::Copy,
            &[
                (Rect::new(10, 20, 30, 30), Rect::new(-4, -6, 30, 30)),
                (Rect::new(50, 0, 20, 8), Rect::new(0, 0, 20, 8)),
            ],
        );
        let cmds = decode(&c.words, 0);
        assert_eq!(
            writes(&cmds, VIVS_DE_SRC_ORIGIN),
            vec![xy(14, 26), xy(50, 0)]
        );
        assert_eq!(writes(&cmds, VIVS_DE_SRC_SIZE), vec![xy(26, 24), xy(14, 8)]);
        assert_eq!(
            all_draws(&cmds),
            vec![(xy(0, 0), xy(26, 24)), (xy(0, 0), xy(14, 8))]
        );

        // Stretch 2x (src 11 -> dst 21 px, factor 0.5): dst starting at -4 draws from 0 and
        // starts the source 2 pixels in; clips are limited to the visible dst rect.
        let mut c = CmdBuf::new_for_test();
        c.stretch(
            &dst(),
            &src(Tiling::Linear),
            Blend::Copy,
            Rect::new(3, 3, 11, 11),
            Rect::new(-4, -4, 21, 21),
            &[
                Rect::new(-10, -10, 15, 15),
                Rect::new(16, 16, 50, 50),
                Rect::new(40, 40, 5, 5),
            ],
        );
        let cmds = decode(&c.words, 0);
        assert_eq!(last_write(&cmds, VIVS_DE_STRETCH_FACTOR_LOW), 0x8000);
        assert_eq!(last_write(&cmds, VIVS_DE_STRETCH_FACTOR_HIGH), 0x8000);
        assert_eq!(writes(&cmds, VIVS_DE_SRC_ORIGIN), vec![xy(5, 5)]);
        assert_eq!(writes(&cmds, VIVS_DE_SRC_SIZE), vec![xy(9, 9)]);
        assert_eq!(all_draws(&cmds), vec![(xy(0, 0), xy(17, 17)); 2]);
        // Full-target clip from the dst block, then one clip per visible clip rect.
        assert_eq!(
            writes(&cmds, VIVS_DE_CLIP_TOP_LEFT),
            vec![xy(0, 0), xy(0, 0), xy(16, 16)]
        );
        assert_eq!(
            writes(&cmds, VIVS_DE_CLIP_BOTTOM_RIGHT),
            vec![xy(100, 80), xy(5, 5), xy(17, 17)]
        );
    }

    #[test]
    fn words_are_aligned_pairs() {
        let mut c = CmdBuf::new_for_test();
        c.clear(&dst(), 1, &[R, Rect::new(0, 0, 3, 3)]);
        c.blit(
            &dst(),
            &src(Tiling::Tiled),
            Blend::Over { global_alpha: 255 },
            &[(R, R)],
        );
        c.blit(
            &dst(),
            &surf(2, 32, 32, Tiling::Linear, false),
            Blend::Over { global_alpha: 10 },
            &[(R, R)],
        );
        c.stretch(
            &dst(),
            &src(Tiling::Linear),
            Blend::Copy,
            Rect::new(0, 0, 1, 1),
            Rect::new(5, 5, 20, 20),
            &[Rect::new(6, 6, 3, 3), Rect::new(10, 10, 4, 4)],
        );
        assert!(!c.words.is_empty());
        assert!(c.words.len().is_multiple_of(2));
        assert!(c.op_ends.iter().all(|e| e.is_multiple_of(2)));
        // `decode` checks that every header sits on an even word and every pad word is 0.
        decode(&c.words, 0);
    }

    // --- one-pass filter blit ---------------------------------------------------------------

    const ONE_PASS_TAP3: u32 =
        VIVS_DE_VR_CONFIG_EX_VERTICAL_LINE_WIDTH_AUTO | VIVS_DE_VR_CONFIG_EX_FILTER_TAP(3);

    fn xy(x: u32, y: u32) -> u32 {
        x | y << 16
    }

    /// The values of every LOAD_STATE that starts at `addr`.
    fn loads_at(cmds: &[Cmd], addr: u32) -> Vec<Vec<u32>> {
        cmds.iter()
            .filter_map(|c| match c {
                Cmd::State {
                    addr: a, values, ..
                } if *a == addr => Some(values.clone()),
                _ => None,
            })
            .collect()
    }

    /// Writes to `VR_CONFIG`, i.e. VR kicks.
    fn kicks(cmds: &[Cmd]) -> Vec<u32> {
        writes(cmds, VIVS_DE_VR_CONFIG)
    }

    #[test]
    fn filter_emits_one_pass_three_taps() {
        let mut c = CmdBuf::new_for_test();
        let (d, s) = (dst(), src(Tiling::Linear));
        // 64x64 -> 32x32: step 2.0, origin 0 + 0.5 * 2 = 1.0.
        c.filter(
            &d,
            &s,
            Blend::Copy,
            (0.0, 0.0, 64.0, 64.0),
            Rect::new(0, 0, 32, 32),
            s.bounds(),
            &[Rect::new(0, 0, 32, 32)],
        );
        assert_eq!(c.op_ends, vec![c.words.len()]);
        let cmds = decode_op(&c, 0);
        assert_eq!(writes(&cmds, VIVS_DE_VR_CONFIG_EX), vec![ONE_PASS_TAP3]);
        assert_eq!(writes(&cmds, VIVS_DE_BW_CONFIG), vec![0]);
        assert_eq!(kicks(&cmds), vec![VIVS_DE_VR_CONFIG_START_ONE_PASS_BLIT]);
        assert_eq!(
            writes(&cmds, VIVS_DE_DEST_CONFIG)
                .iter()
                .map(|v| v & VIVS_DE_DEST_CONFIG_COMMAND__MASK)
                .collect::<Vec<_>>(),
            vec![VIVS_DE_DEST_CONFIG_COMMAND_ONE_PASS_FILTER_BLT]
        );
        let kernel = bilinear_kernel_3tap().to_vec();
        assert_eq!(
            loads_at(&cmds, VIVS_DE_HORI_FILTER_KERNEL(0)),
            vec![kernel.clone()]
        );
        assert_eq!(
            loads_at(&cmds, VIVS_DE_VERTI_FILTER_KERNEL(0)),
            vec![kernel]
        );
        assert_eq!(writes(&cmds, VIVS_DE_STRETCH_FACTOR_LOW), vec![0x20000]);
        assert_eq!(writes(&cmds, VIVS_DE_STRETCH_FACTOR_HIGH), vec![0x20000]);
        assert_eq!(writes(&cmds, VIVS_DE_VR_SOURCE_ORIGIN_LOW), vec![0x10000]);
        assert_eq!(writes(&cmds, VIVS_DE_VR_SOURCE_ORIGIN_HIGH), vec![0x10000]);
        assert_eq!(writes(&cmds, VIVS_DE_VR_TARGET_WINDOW_LOW), vec![xy(0, 0)]);
        assert_eq!(
            writes(&cmds, VIVS_DE_VR_TARGET_WINDOW_HIGH),
            vec![xy(32, 32)]
        );
        // A LINEAR VR source: no tiling bits, no rotation; no DRAW_2D (the VR kick draws).
        let src_cfg = last_write(&cmds, VIVS_DE_SRC_CONFIG);
        assert_eq!(src_cfg & VIVS_DE_SRC_CONFIG_TILED__MASK, 0);
        assert_eq!(
            src_cfg & VIVS_DE_SRC_CONFIG_SOURCE_FORMAT__MASK,
            VIVS_DE_SRC_CONFIG_SOURCE_FORMAT(DE_FORMAT_A8R8G8B8)
        );
        assert_eq!(
            src_cfg & VIVS_DE_SRC_CONFIG_PE10_SOURCE_FORMAT__MASK,
            DE_FORMAT_A8R8G8B8 & 0xf
        );
        assert_eq!(last_write(&cmds, VIVS_DE_SRC_EX_CONFIG), 0);
        assert_eq!(last_write(&cmds, VIVS_DE_SRC_ROTATION_CONFIG), 0);
        assert!(draw_counts(&cmds).is_empty());
        // The full per-op state of the other ops, ending in the PE2D flush and the stall.
        assert_eq!(writes(&cmds, VIVS_DE_TILE_CONFIG), vec![2]);
        assert_eq!(writes(&cmds, VIVS_DE_ALPHA_CONTROL).len(), 1);
        assert_eq!(writes(&cmds, VIVS_DE_COLOR_MULTIPLY_MODES).len(), 1);
        assert_eq!(
            writes(&cmds, VIVS_GL_FLUSH_CACHE),
            vec![VIVS_GL_FLUSH_CACHE_PE2D]
        );
        assert!(matches!(cmds.last(), Some(Cmd::Stall { .. })));
        // Source read, target written.
        assert_eq!(
            c.relocs
                .iter()
                .map(|r| (r.bo, r.offset, r.write))
                .collect::<Vec<_>>(),
            vec![(d.bo, d.offset, true), (s.bo, s.offset, false)]
        );
    }

    #[test]
    fn filter_never_emits_tap_1_or_9() {
        let mut c = CmdBuf::new_for_test();
        let s = src(Tiling::Linear);
        let mut filters = 0;
        for i in 0..12 {
            let r = Rect::new(i, i, 8, 8);
            match i % 4 {
                0 => c.clear(&dst(), i as u32, &[r]),
                1 => c.blit(&dst(), &src(Tiling::SuperTiled), Blend::Copy, &[(r, r)]),
                2 => c.stretch(
                    &dst(),
                    &s,
                    Blend::Over { global_alpha: 99 },
                    Rect::new(0, 0, 8, 8),
                    Rect::new(0, 0, 40, 40),
                    &[r],
                ),
                _ => {
                    let blend = if i == 3 {
                        Blend::Copy
                    } else {
                        Blend::Over { global_alpha: 77 }
                    };
                    // Thumbnail, 1:1 and upscale.
                    let src_w = [64.0, 17.0, 5.5][i as usize / 4];
                    c.filter(
                        &dst(),
                        &s,
                        blend,
                        (0.25, 1.0, src_w, src_w),
                        Rect::new(0, 0, 17, 17),
                        s.bounds(),
                        &[r],
                    );
                    filters += 1;
                }
            }
        }
        assert_eq!(c.op_ends.len(), 12);
        let cmds = decode(&c.words, 0);
        let cfg = writes(&cmds, VIVS_DE_VR_CONFIG_EX);
        assert_eq!(cfg.len(), filters);
        assert!(cfg.iter().all(|&v| v == ONE_PASS_TAP3), "{cfg:x?}");
        assert!(
            kicks(&cmds)
                .iter()
                .all(|&v| v == VIVS_DE_VR_CONFIG_START_ONE_PASS_BLIT)
        );
        assert!(c.words.len().is_multiple_of(2));
        assert!(c.op_ends.iter().all(|e| e.is_multiple_of(2)));
    }

    #[test]
    fn filter_one_kick_per_nonempty_window() {
        let mut c = CmdBuf::new_for_test();
        let s = src(Tiling::Linear);
        // 32x16 of the source onto 64x32 at (10, 10): step 0.5, origin 4.0 + 0.25.
        let dst_rect = Rect::new(10, 10, 64, 32);
        c.filter(
            &dst(),
            &s,
            Blend::Copy,
            (4.0, 6.0, 32.0, 16.0),
            dst_rect,
            s.bounds(),
            &[
                Rect::new(0, 0, 20, 20),     // -> (10, 10, 10, 10)
                Rect::new(200, 200, 5, 5),   // outside the target
                Rect::new(30, 30, 0, 10),    // empty
                Rect::new(80, 10, 10, 10),   // inside the target, outside dst_rect
                Rect::new(40, 30, 100, 100), // -> (40, 30, 34, 12)
                Rect::new(-5, 45, 200, 3),   // outside dst_rect (y 10..42)
                Rect::new(-5, 41, 200, 3),   // -> (10, 41, 64, 1)
            ],
        );
        assert_eq!(c.op_ends.len(), 1);
        let cmds = decode(&c.words, 0);
        assert_eq!(kicks(&cmds).len(), 3);
        assert_eq!(
            writes(&cmds, VIVS_DE_VR_TARGET_WINDOW_LOW),
            vec![xy(10, 10), xy(40, 30), xy(10, 41)]
        );
        assert_eq!(
            writes(&cmds, VIVS_DE_VR_TARGET_WINDOW_HIGH),
            vec![xy(20, 20), xy(74, 42), xy(74, 42)]
        );
        // Each window's origin is the full rect's origin advanced by whole steps, so seams
        // between windows sample exactly as one window would.
        let (ox, oy) = (
            ((4.0 + 0.25) * 65536.0) as u32,
            ((6.0 + 0.25) * 65536.0) as u32,
        );
        assert_eq!(
            writes(&cmds, VIVS_DE_VR_SOURCE_ORIGIN_LOW),
            vec![ox, ox + 30 * 0x8000, ox]
        );
        assert_eq!(
            writes(&cmds, VIVS_DE_VR_SOURCE_ORIGIN_HIGH),
            vec![oy, oy + 20 * 0x8000, oy + 31 * 0x8000]
        );

        // A dst rect sticking out of the top-left of the target starts the kick at the edge,
        // with the origin moved on by the skipped destination pixels.
        let mut c = CmdBuf::new_for_test();
        c.filter(
            &dst(),
            &s,
            Blend::Copy,
            (0.0, 0.0, 64.0, 64.0),
            Rect::new(-10, -4, 128, 128),
            s.bounds(),
            &[Rect::new(-50, -50, 500, 500)],
        );
        let cmds = decode(&c.words, 0);
        assert_eq!(writes(&cmds, VIVS_DE_VR_TARGET_WINDOW_LOW), vec![xy(0, 0)]);
        assert_eq!(
            writes(&cmds, VIVS_DE_VR_TARGET_WINDOW_HIGH),
            vec![xy(100, 80)]
        );
        assert_eq!(
            writes(&cmds, VIVS_DE_VR_SOURCE_ORIGIN_LOW),
            vec![0x4000 + 10 * 0x8000]
        );
        assert_eq!(
            writes(&cmds, VIVS_DE_VR_SOURCE_ORIGIN_HIGH),
            vec![0x4000 + 4 * 0x8000]
        );

        // No visible window, empty dst rect or empty source rect: nothing at all.
        let mut c = CmdBuf::new_for_test();
        let full = (0.0, 0.0, 64.0, 64.0);
        let w = [Rect::new(0, 0, 100, 80)];
        c.filter(
            &dst(),
            &s,
            Blend::Copy,
            full,
            Rect::new(0, 0, 32, 32),
            s.bounds(),
            &[],
        );
        c.filter(
            &dst(),
            &s,
            Blend::Copy,
            full,
            Rect::new(0, 0, 0, 32),
            s.bounds(),
            &w,
        );
        c.filter(
            &dst(),
            &s,
            Blend::Copy,
            full,
            Rect::new(100, 0, 9, 9),
            s.bounds(),
            &w,
        );
        c.filter(
            &dst(),
            &s,
            Blend::Copy,
            (0.0, 0.0, 0.0, 64.0),
            w[0],
            s.bounds(),
            &w,
        );
        c.filter(
            &dst(),
            &s,
            Blend::Copy,
            (0.0, 0.0, 64.0, f64::NAN),
            w[0],
            s.bounds(),
            &w,
        );
        c.filter(
            &dst(),
            &s,
            Blend::Copy,
            full,
            w[0],
            Rect::new(64, 0, 4, 4),
            &w,
        );
        assert!(c.words.is_empty() && c.op_ends.is_empty() && c.relocs.is_empty());
    }

    #[test]
    fn filter_reemits_blend_after_fade() {
        let mut c = CmdBuf::new_for_test();
        let s = src(Tiling::Linear);
        let args = ((0.0, 0.0, 64.0, 64.0), Rect::new(0, 0, 50, 50), s.bounds());
        let w = [Rect::new(0, 0, 50, 50)];
        c.filter(
            &dst(),
            &s,
            Blend::Over { global_alpha: 64 },
            args.0,
            args.1,
            args.2,
            &w,
        );
        c.filter(&dst(), &s, Blend::Copy, args.0, args.1, args.2, &w);
        assert_eq!(c.op_ends.len(), 2);

        let fade = decode_op(&c, 0);
        assert_eq!(
            last_write(&fade, VIVS_DE_ALPHA_CONTROL),
            VIVS_DE_ALPHA_CONTROL_ENABLE_ON
        );
        assert_eq!(last_write(&fade, VIVS_DE_GLOBAL_SRC_COLOR), 64 << 24);
        assert_eq!(
            last_write(&fade, VIVS_DE_COLOR_MULTIPLY_MODES),
            VIVS_DE_COLOR_MULTIPLY_MODES_SRC_GLOBAL_PREMULTIPLY_ALPHA
        );
        assert_eq!(
            last_write(&fade, VIVS_DE_ALPHA_MODES),
            VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_SCALED
                | VIVS_DE_ALPHA_MODES_SRC_BLENDING_MODE(DE_BLENDMODE_ONE)
                | VIVS_DE_ALPHA_MODES_DST_BLENDING_MODE(DE_BLENDMODE_INVERSED)
        );

        let copy = decode_op(&c, 1);
        assert_eq!(last_write(&copy, VIVS_DE_COLOR_MULTIPLY_MODES), 0);
        assert_eq!(
            last_write(&copy, VIVS_DE_ALPHA_CONTROL),
            VIVS_DE_ALPHA_CONTROL_ENABLE_OFF
        );
        // And the filter-specific state is re-emitted by the second op too.
        assert_eq!(writes(&copy, VIVS_DE_VR_CONFIG_EX), vec![ONE_PASS_TAP3]);
        assert_eq!(writes(&copy, VIVS_DE_BW_CONFIG), vec![0]);
        assert_eq!(loads_at(&copy, VIVS_DE_HORI_FILTER_KERNEL(0)).len(), 1);
        assert_eq!(loads_at(&copy, VIVS_DE_VERTI_FILTER_KERNEL(0)).len(), 1);
    }

    #[test]
    fn filter_programs_source_bounds() {
        let bounds = |b: Rect| {
            let mut c = CmdBuf::new_for_test();
            let s = src(Tiling::Linear);
            c.filter(
                &dst(),
                &s,
                Blend::Copy,
                (4.0, 4.0, 20.0, 20.0),
                Rect::new(0, 0, 40, 40),
                b,
                &[Rect::new(0, 0, 40, 40)],
            );
            let cmds = decode(&c.words, 0);
            (
                writes(&cmds, VIVS_DE_VR_SOURCE_IMAGE_LOW),
                writes(&cmds, VIVS_DE_VR_SOURCE_IMAGE_HIGH),
            )
        };
        assert_eq!(
            bounds(Rect::new(2, 3, 40, 50)),
            (vec![xy(2, 3)], vec![xy(42, 53)])
        );
        assert_eq!(
            bounds(Rect::new(0, 0, 64, 64)),
            (vec![xy(0, 0)], vec![xy(64, 64)])
        );
        // Never past the surface, whatever the caller asks for.
        assert_eq!(
            bounds(Rect::new(-4, 10, 100, 100)),
            (vec![xy(0, 10)], vec![xy(64, 64)])
        );
    }

    /// The full stall barrier as words: three writes to state 0x4, the PE2D flush, SEMAPHORE FE→PE
    /// and STALL FE→PE.
    fn stall_barrier_words() -> Vec<u32> {
        let ls = |addr: u32| {
            VIV_FE_LOAD_STATE_HEADER_OP_LOAD_STATE
                | VIV_FE_LOAD_STATE_HEADER_COUNT(1)
                | VIV_FE_LOAD_STATE_HEADER_OFFSET(addr >> 2)
        };
        let token = VIVS_GL_SEMAPHORE_TOKEN_FROM(SYNC_RECIPIENT_FE)
            | VIVS_GL_SEMAPHORE_TOKEN_TO(SYNC_RECIPIENT_PE);
        vec![
            ls(4),
            0,
            ls(4),
            0,
            ls(4),
            0,
            ls(VIVS_GL_FLUSH_CACHE),
            VIVS_GL_FLUSH_CACHE_PE2D,
            ls(VIVS_GL_SEMAPHORE_TOKEN),
            token,
            VIV_FE_STALL_HEADER_OP_STALL,
            VIV_FE_STALL_TOKEN_FROM(SYNC_RECIPIENT_FE) | VIV_FE_STALL_TOKEN_TO(SYNC_RECIPIENT_PE),
        ]
    }

    #[test]
    fn filter_op_ends_with_stall_barrier() {
        let mut c = CmdBuf::new_for_test();
        let s = src(Tiling::Linear);
        let w = [Rect::new(0, 0, 48, 48)];
        c.filter(
            &dst(),
            &s,
            Blend::Copy,
            (0.0, 0.0, 64.0, 64.0),
            w[0],
            s.bounds(),
            &w,
        );
        c.blit(&dst(), &s, Blend::Over { global_alpha: 200 }, &[(R, R)]);
        c.filter(
            &dst(),
            &s,
            Blend::Over { global_alpha: 90 },
            (1.5, 2.0, 20.0, 20.0),
            w[0],
            s.bounds(),
            &w,
        );
        c.clear(&dst(), 0, &[R]);
        assert_eq!(c.op_ends.len(), 4);
        let barrier = stall_barrier_words();
        for op in [0, 2] {
            let r = op_range(&c, op);
            assert!(c.words[r.clone()].ends_with(&barrier), "filter op {op}");
            // Exactly one stall, at the very end: nothing after the kicks but the barrier.
            let cmds = decode_op(&c, op);
            let stalls: Vec<u32> = cmds
                .iter()
                .filter_map(|c| match c {
                    Cmd::Stall { token } => Some(*token),
                    _ => None,
                })
                .collect();
            assert_eq!(*barrier.last().unwrap(), stalls[0]);
            assert_eq!(stalls.len(), 1);
            assert_eq!(writes(&cmds, 4), vec![0, 0, 0], "filter op {op}");
        }
        // Blit and clear ops keep the plain PE2D flush, no stall.
        for op in [1, 3] {
            let r = op_range(&c, op);
            let words = &c.words[r];
            let flush = [
                VIV_FE_LOAD_STATE_HEADER_OP_LOAD_STATE
                    | VIV_FE_LOAD_STATE_HEADER_COUNT(1)
                    | VIV_FE_LOAD_STATE_HEADER_OFFSET(VIVS_GL_FLUSH_CACHE >> 2),
                VIVS_GL_FLUSH_CACHE_PE2D,
            ];
            assert!(words.ends_with(&flush), "op {op}");
            let cmds = decode_op(&c, op);
            assert!(
                !cmds.iter().any(|c| matches!(c, Cmd::Stall { .. })),
                "op {op}"
            );
            assert!(writes(&cmds, 4).is_empty(), "op {op}");
        }
        // The barrier keeps the stream 64-bit aligned.
        assert!(c.op_ends.iter().all(|e| e.is_multiple_of(2)));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "tiled source")]
    fn filter_from_tiled_source_panics_in_debug() {
        let mut c = CmdBuf::new_for_test();
        let s = src(Tiling::SuperTiled);
        c.filter(
            &dst(),
            &s,
            Blend::Copy,
            (0.0, 0.0, 64.0, 64.0),
            Rect::new(0, 0, 32, 32),
            s.bounds(),
            &[Rect::new(0, 0, 32, 32)],
        );
    }

    /// A filter op whose visible target or source window is `w`×`h`.
    fn oversize_filter(c: &mut CmdBuf, tw: u32, th: u32, sw: u32, sh: u32) {
        let d = surf(0, tw, th, Tiling::Linear, true);
        let s = surf(1, sw, sh, Tiling::Linear, true);
        c.filter(
            &d,
            &s,
            Blend::Copy,
            (0.0, 0.0, sw as f64, sh as f64),
            d.bounds(),
            s.bounds(),
            &[d.bounds()],
        );
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "MAX_DIM")]
    fn filter_refuses_target_window_over_max_dim_in_debug() {
        oversize_filter(&mut CmdBuf::new_for_test(), 16, 10002, 16, 1000);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "MAX_DIM")]
    fn filter_refuses_source_window_over_max_dim_in_debug() {
        oversize_filter(&mut CmdBuf::new_for_test(), 16, 100, 8193, 4);
    }

    #[test]
    #[cfg(not(debug_assertions))]
    fn filter_refuses_windows_over_max_dim() {
        let mut c = CmdBuf::new_for_test();
        oversize_filter(&mut c, 16, 10002, 16, 1000);
        oversize_filter(&mut c, 16, 100, 8193, 4);
        assert!(c.is_empty());
    }

    // --- raw blend registers ----------------------------------------------------------------

    #[test]
    fn blit_with_emits_the_given_blend_registers() {
        let mut c = CmdBuf::new_for_test();
        let mut a8 = src(Tiling::Linear);
        a8.format = DE_FORMAT_A8;
        let regs = BlendRegs {
            control: 1,
            global: 0x8040_2010,
            modes: 0x1234,
            multiply: 0x0201,
        };
        c.blit_with(&dst(), &a8, regs, &[(R, R)]);
        assert_eq!(c.op_ends.len(), 1);
        let cmds = decode_op(&c, 0);
        assert_eq!(last_write(&cmds, VIVS_DE_ALPHA_CONTROL), 1);
        assert_eq!(last_write(&cmds, VIVS_DE_GLOBAL_SRC_COLOR), 0x8040_2010);
        assert_eq!(last_write(&cmds, VIVS_DE_ALPHA_MODES), 0x1234);
        assert_eq!(last_write(&cmds, VIVS_DE_COLOR_MULTIPLY_MODES), 0x0201);
        assert_eq!(
            last_write(&cmds, VIVS_DE_SRC_CONFIG) & VIVS_DE_SRC_CONFIG_SOURCE_FORMAT__MASK,
            VIVS_DE_SRC_CONFIG_SOURCE_FORMAT(DE_FORMAT_A8)
        );
        assert_eq!(draw_counts(&cmds), vec![1]);
    }

    #[test]
    fn tint_is_premultiplied_global_scaled_alpha_src_premultiply() {
        let mut c = CmdBuf::new_for_test();
        let mut a8 = src(Tiling::Linear);
        a8.format = DE_FORMAT_A8;
        c.tint(&dst(), &a8, 0x8040_2010, &[(R, R)]);
        let cmds = decode_op(&c, 0);
        assert_eq!(last_write(&cmds, VIVS_DE_GLOBAL_SRC_COLOR), 0x8040_2010);
        assert_eq!(
            last_write(&cmds, VIVS_DE_ALPHA_MODES),
            VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_SCALED
                | VIVS_DE_ALPHA_MODES_SRC_BLENDING_MODE(DE_BLENDMODE_ONE)
                | VIVS_DE_ALPHA_MODES_DST_BLENDING_MODE(DE_BLENDMODE_INVERSED)
        );
        assert_eq!(
            last_write(&cmds, VIVS_DE_COLOR_MULTIPLY_MODES),
            VIVS_DE_COLOR_MULTIPLY_MODES_SRC_PREMULTIPLY_ENABLE
        );
        assert_eq!(
            last_write(&cmds, VIVS_DE_ALPHA_CONTROL),
            VIVS_DE_ALPHA_CONTROL_ENABLE_ON
        );
    }

    // --- YUV sources ----------------------------------------------------------------------------

    const YUV_CSC: u32 = VIVS_DE_PE_CONTROL_YUVRGB_ENABLE | VIVS_DE_PE_CONTROL_YUV_601;

    fn plane(bo: usize, offset: u32, stride: u32) -> PlaneDesc {
        PlaneDesc {
            bo: BoId(bo),
            offset,
            stride,
        }
    }

    /// A 64×48 LINEAR YUV source in BO 1 with the given `DE_FORMAT` and chroma planes.
    fn yuv(format: u32, stride: u32, u: Option<PlaneDesc>, v: Option<PlaneDesc>) -> SurfDesc {
        SurfDesc {
            bo: BoId(1),
            offset: 0,
            stride,
            width: 64,
            height: 48,
            format,
            tiling: Tiling::Linear,
            has_alpha: false,
            u,
            v,
        }
    }

    fn nv12() -> SurfDesc {
        yuv(DE_FORMAT_NV12, 64, Some(plane(1, 64 * 48, 64)), None)
    }

    /// I420 or YV12 as the 2D core sees it: U and V already resolved from the DRM planes.
    fn yv12(u: PlaneDesc, v: PlaneDesc) -> SurfDesc {
        yuv(DE_FORMAT_YV12, 64, Some(u), Some(v))
    }

    fn yuv_filter(c: &mut CmdBuf, s: &SurfDesc) {
        c.filter(
            &dst(),
            s,
            Blend::Over { global_alpha: 255 },
            (0.0, 0.0, 64.0, 48.0),
            Rect::new(0, 0, 64, 48),
            s.bounds(),
            &[Rect::new(0, 0, 64, 48)],
        );
    }

    /// `(bo, offset)` of the reloc patched into the (single) write to `addr` in `cmds`.
    fn reloc_of(c: &CmdBuf, cmds: &[Cmd], addr: u32) -> (BoId, u32) {
        let at: Vec<usize> = cmds
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::State { at, addr: a, .. } if *a == addr => Some(at + 1),
                _ => None,
            })
            .collect();
        assert_eq!(at.len(), 1, "writes to {addr:#x}");
        let r = c
            .relocs
            .iter()
            .find(|r| r.word == at[0])
            .unwrap_or_else(|| panic!("no reloc at {addr:#x}"));
        assert!(!r.write);
        (r.bo, r.offset)
    }

    /// Index (in `cmds`) of the last write to `addr`.
    fn last_index(cmds: &[Cmd], addr: u32) -> usize {
        cmds.iter()
            .rposition(|cmd| matches!(cmd, Cmd::State { addr: a, .. } if *a == addr))
            .unwrap_or_else(|| panic!("no write to {addr:#x}"))
    }

    #[test]
    fn yuv_source_programs_planes_and_csc() {
        // NV12: U plane only, YUV→RGB with BT.601 after the dst block's reset.
        let mut c = CmdBuf::new_for_test();
        let s = nv12();
        yuv_filter(&mut c, &s);
        let cmds = decode_op(&c, 0);
        let src_cfg = last_write(&cmds, VIVS_DE_SRC_CONFIG);
        assert_eq!(
            src_cfg & VIVS_DE_SRC_CONFIG_SOURCE_FORMAT__MASK,
            VIVS_DE_SRC_CONFIG_SOURCE_FORMAT(DE_FORMAT_NV12)
        );
        assert_eq!(
            src_cfg & VIVS_DE_SRC_CONFIG_PE10_SOURCE_FORMAT__MASK,
            DE_FORMAT_NV12 & 0xf
        );
        assert_eq!(reloc_of(&c, &cmds, VIVS_DE_SRC_ADDRESS), (BoId(1), 0));
        assert_eq!(
            reloc_of(&c, &cmds, VIVS_DE_UPLANE_ADDRESS),
            (BoId(1), 64 * 48)
        );
        assert_eq!(writes(&cmds, VIVS_DE_UPLANE_STRIDE), vec![64]);
        assert!(writes(&cmds, VIVS_DE_VPLANE_ADDRESS).is_empty());
        assert!(writes(&cmds, VIVS_DE_VPLANE_STRIDE).is_empty());
        assert_eq!(last_write(&cmds, VIVS_DE_PE_CONTROL), YUV_CSC);
        assert!(last_index(&cmds, VIVS_DE_PE_CONTROL) > last_index(&cmds, VIVS_DE_DEST_CONFIG));
        // Blended as XRGB: the source alpha is never read.
        assert_eq!(
            last_write(&cmds, VIVS_DE_ALPHA_MODES)
                & VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE__MASK,
            VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_GLOBAL
        );
        assert_eq!(kicks(&cmds).len(), 1);

        // YUV420 (U = DRM plane 1) and YVU420 (U = DRM plane 2), planes in their own BOs.
        let (p1, p2) = (plane(2, 64, 32), plane(3, 128, 32));
        for (u, v) in [(p1, p2), (p2, p1)] {
            let mut c = CmdBuf::new_for_test();
            yuv_filter(&mut c, &yv12(u, v));
            let cmds = decode_op(&c, 0);
            assert_eq!(
                last_write(&cmds, VIVS_DE_SRC_CONFIG) & VIVS_DE_SRC_CONFIG_SOURCE_FORMAT__MASK,
                VIVS_DE_SRC_CONFIG_SOURCE_FORMAT(DE_FORMAT_YV12)
            );
            assert_eq!(
                reloc_of(&c, &cmds, VIVS_DE_UPLANE_ADDRESS),
                (u.bo, u.offset)
            );
            assert_eq!(writes(&cmds, VIVS_DE_UPLANE_STRIDE), vec![u.stride]);
            assert_eq!(
                reloc_of(&c, &cmds, VIVS_DE_VPLANE_ADDRESS),
                (v.bo, v.offset)
            );
            assert_eq!(writes(&cmds, VIVS_DE_VPLANE_STRIDE), vec![v.stride]);
            assert_eq!(last_write(&cmds, VIVS_DE_PE_CONTROL), YUV_CSC);
        }

        // Packed: no chroma planes, still converted.
        for format in [DE_FORMAT_YUY2, DE_FORMAT_UYVY] {
            let mut c = CmdBuf::new_for_test();
            yuv_filter(&mut c, &yuv(format, 128, None, None));
            let cmds = decode_op(&c, 0);
            assert!(writes(&cmds, VIVS_DE_UPLANE_ADDRESS).is_empty());
            assert!(writes(&cmds, VIVS_DE_VPLANE_ADDRESS).is_empty());
            assert_eq!(last_write(&cmds, VIVS_DE_PE_CONTROL), YUV_CSC);
        }
    }

    #[test]
    fn rgb_ops_reset_pe_control() {
        let mut c = CmdBuf::new_for_test();
        yuv_filter(&mut c, &nv12());
        let s = src(Tiling::Linear);
        c.filter(
            &dst(),
            &s,
            Blend::Copy,
            (0.0, 0.0, 64.0, 64.0),
            Rect::new(0, 0, 32, 32),
            s.bounds(),
            &[R],
        );
        c.blit(&dst(), &s, Blend::Copy, &[(R, R)]);
        c.clear(&dst(), 0, &[R]);
        c.stretch(
            &dst(),
            &s,
            Blend::Copy,
            Rect::new(0, 0, 8, 8),
            Rect::new(0, 0, 40, 40),
            &[R],
        );
        assert_eq!(c.op_ends.len(), 5);
        assert_eq!(last_write(&decode_op(&c, 0), VIVS_DE_PE_CONTROL), YUV_CSC);
        for op in 1..5 {
            let cmds = decode_op(&c, op);
            assert_eq!(writes(&cmds, VIVS_DE_PE_CONTROL), vec![0], "op {op}");
            assert!(writes(&cmds, VIVS_DE_UPLANE_ADDRESS).is_empty(), "op {op}");
        }
    }

    /// BIT_BLT and STRETCH never read a YUV source.
    #[allow(clippy::type_complexity)]
    fn yuv_bitblt_ops() -> Vec<(&'static str, fn(&mut CmdBuf, &SurfDesc))> {
        vec![
            ("blit", |c, s| c.blit(&dst(), s, Blend::Copy, &[(R, R)])),
            ("stretch", |c, s| {
                c.stretch(
                    &dst(),
                    s,
                    Blend::Copy,
                    Rect::new(0, 0, 8, 8),
                    Rect::new(0, 0, 40, 40),
                    &[R],
                )
            }),
        ]
    }

    #[test]
    #[cfg(not(debug_assertions))]
    fn yuv_never_bitblt() {
        let sources = [
            nv12(),
            yv12(plane(1, 64 * 48, 32), plane(1, 64 * 48 + 32 * 24, 32)),
            yuv(DE_FORMAT_YUY2, 128, None, None),
            yuv(DE_FORMAT_UYVY, 128, None, None),
        ];
        for (name, op) in yuv_bitblt_ops() {
            for s in &sources {
                let mut c = CmdBuf::new_for_test();
                op(&mut c, s);
                assert!(c.is_empty(), "{name} from {:#x}", s.format);
                assert!(c.relocs.is_empty() && c.op_ends.is_empty(), "{name}");
            }
        }
    }

    #[test]
    #[cfg(debug_assertions)]
    fn yuv_bitblt_panics_in_debug() {
        for (name, op) in yuv_bitblt_ops() {
            let r = std::panic::catch_unwind(|| op(&mut CmdBuf::new_for_test(), &nv12()));
            assert!(r.is_err(), "{name} did not refuse a YUV source");
        }
    }
}
