//! A `render::Queue` as 2D-core ops, in painter's order. Pure: no device, no atlas pixels.
//!
//! Every command of both passes is drawn by `z` ascending (ties: opaque first, then list
//! order). An opaque command replaces what is under it, as its GLES depth write does; a
//! translucent one blends OVER. A command's pixels are those whose centre lies in its rect and
//! its clip, inside a scissor rect of its pass.
//!
//! A command is split into pieces whose GLES output is known to be one colour (a fill, or a
//! tint of the all-ones A8 tile), varies along one axis only (a one-pixel strip baked and
//! stretched), or neither (a baked tile). A 1:1 sprite is a tint of its page; a 1:1 plain image
//! a blit; a scaled plain image a filter blit; everything else is baked.

use std::hash::{Hash, Hasher};

use atlas::{AtlasId, Class};
use render::{Command, Queue};

use crate::bake::BakeKey;
use crate::hw::cmd::{Blend, Rect as IRect};
use crate::shade::{Kind, shade};

/// A tile computed on the CPU with `shade` over `area` (device pixels) of `cmd`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BakeReq {
    pub key: BakeKey,
    pub cmd: Command,
    pub area: IRect,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Replace `rects` with premultiplied `argb`.
    Fill { rects: Vec<IRect>, argb: u32 },
    /// `argb` (premultiplied) OVER `rects`: the all-ones A8 tile tinted.
    TintOnes { rects: Vec<IRect>, argb: u32 },
    /// An A8 page tinted by `argb`, 1:1 per `(src, dst)` pair, OVER.
    Tint {
        page: AtlasId,
        pairs: Vec<(IRect, IRect)>,
        argb: u32,
    },
    /// An ARGB page 1:1 per pair.
    Blit {
        page: AtlasId,
        pairs: Vec<(IRect, IRect)>,
        blend: Blend,
    },
    /// `src` of an ARGB page scaled onto `dst` by the filter blit, written inside `clips`.
    Filter {
        page: AtlasId,
        src: (f64, f64, f64, f64),
        dst: IRect,
        clips: Vec<IRect>,
        blend: Blend,
    },
    /// A baked tile 1:1 per pair; `src` rects are tile-relative.
    Baked {
        bake: BakeReq,
        pairs: Vec<(IRect, IRect)>,
        blend: Blend,
    },
    /// A one-pixel baked strip nearest-stretched over `dst`, written inside `clips`.
    Stretched {
        bake: BakeReq,
        dst: IRect,
        clips: Vec<IRect>,
        blend: Blend,
    },
}

/// What [`plan`] did, for the frame stats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlanStats {
    pub commands: u32,
    pub ops: u32,
    /// Pixels of baked tiles the ops read (a tile counted once per op).
    pub baked_px: u64,
    /// Commands of an External page, which are not drawn.
    pub skipped: u32,
}

/// The ops for `q`, after a clear of its scissor. `class` names an atlas page's class.
pub fn plan(q: &Queue, class: &dyn Fn(AtlasId) -> Class) -> (Vec<Op>, PlanStats) {
    let mut ops = Vec::new();
    let mut stats = PlanStats::default();
    let clear = q.clear;
    // GLES clears to the colour premultiplied, alpha included (an XRGB target ignores it).
    let argb = pm_argb(
        [
            clear.r * clear.a,
            clear.g * clear.a,
            clear.b * clear.a,
            clear.a,
        ]
        .map(crate::shade::unorm8),
    );
    let rects: Vec<IRect> = q.scissor.iter().filter_map(|&r| outward(r)).collect();
    if rects.is_empty() {
        return (ops, stats);
    }
    push(&mut ops, Op::Fill { rects, argb });

    // Painter's order, z ascending. Ties as GLES's depth test (LESS) settles them: the
    // translucent pass is rejected where an opaque command wrote, so it goes under; among
    // opaque commands the first GLES draws wins, so they go in reverse of its draw order
    // (the list grouped by program, stable).
    let program = |c: &Command| match Kind::of(c) {
        Kind::Fill => 0,
        Kind::Sprite => 1,
        Kind::Image => 2,
        Kind::Box => 3,
    };
    let mut gles_order: Vec<usize> = (0..q.opaque.commands.len()).collect();
    gles_order.sort_by_key(|&i| program(&q.opaque.commands[i]));
    let mut all: Vec<(&Command, &[geometry::Rect], (u8, isize))> = Vec::new();
    for (n, &i) in gles_order.iter().enumerate() {
        all.push((
            &q.opaque.commands[i],
            &q.opaque.scissor[..],
            (1, -(n as isize)),
        ));
    }
    for (i, c) in q.translucent.commands.iter().enumerate() {
        all.push((c, &q.translucent.scissor[..], (0, i as isize)));
    }
    all.sort_by(|a, b| a.0.z.total_cmp(&b.0.z).then(a.2.cmp(&b.2)));
    for (c, scissor, _) in all {
        stats.commands += 1;
        command(&mut ops, &mut stats, c, scissor, class);
    }
    stats.ops = ops.len() as u32;
    stats.baked_px = ops
        .iter()
        .map(|o| match o {
            Op::Baked { bake, .. } | Op::Stretched { bake, .. } => {
                (bake.area.w * bake.area.h) as u64
            }
            _ => 0,
        })
        .sum();
    (ops, stats)
}

/// A rect rounded outward to whole pixels, as GL's scissor; `None` if empty.
fn outward(r: geometry::Rect) -> Option<IRect> {
    let (x0, y0) = (r.x().floor() as i32, r.y().floor() as i32);
    let (x1, y1) = (r.right().ceil() as i32, r.bottom().ceil() as i32);
    nonempty(IRect::new(x0, y0, x1 - x0, y1 - y0))
}

/// The pixels GL rasterises for `r`: centre on or after the left/top edge and before the
/// right/bottom one (the top-left rule); `None` if none.
fn centres(r: geometry::Rect) -> Option<IRect> {
    let span = |a: f32, b: f32| ((a - 0.5).ceil() as i32, (b - 0.5).ceil() as i32);
    let (x0, x1) = span(r.x(), r.right());
    let (y0, y1) = span(r.y(), r.bottom());
    nonempty(IRect::new(x0, y0, x1 - x0, y1 - y0))
}

fn nonempty(r: IRect) -> Option<IRect> {
    (r.w > 0 && r.h > 0).then_some(r)
}

fn meet(a: IRect, b: IRect) -> Option<IRect> {
    a.intersect(&b)
}

fn pm_argb(p: [u8; 4]) -> u32 {
    (p[3] as u32) << 24 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32
}

fn no_sample(_: f32, _: f32) -> [f32; 4] {
    [0.0; 4]
}

/// Appends `op`, merged into the last op when both draw the same thing the same way.
fn push(ops: &mut Vec<Op>, op: Op) {
    match (ops.last_mut(), op) {
        (Some(Op::Fill { rects, argb }), Op::Fill { rects: r, argb: a }) if *argb == a => {
            rects.extend(r)
        }
        (Some(Op::TintOnes { rects, argb }), Op::TintOnes { rects: r, argb: a }) if *argb == a => {
            rects.extend(r)
        }
        (
            Some(Op::Tint { page, pairs, argb }),
            Op::Tint {
                page: p,
                pairs: q,
                argb: a,
            },
        ) if *page == p && *argb == a => pairs.extend(q),
        (
            Some(Op::Blit { page, pairs, blend }),
            Op::Blit {
                page: p,
                pairs: q,
                blend: b,
            },
        ) if *page == p && *blend == b => pairs.extend(q),
        (_, op) => ops.push(op),
    }
}

fn key(c: &Command, area: IRect) -> BakeKey {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let (ox, oy) = (c.rect.x().floor() as i32, c.rect.y().floor() as i32);
    (area.x - ox, area.y - oy, area.w, area.h).hash(&mut h);
    let f = |v: f32, h: &mut std::collections::hash_map::DefaultHasher| v.to_bits().hash(h);
    for v in [
        c.rect.x().fract(),
        c.rect.y().fract(),
        c.rect.width(),
        c.rect.height(),
    ] {
        f(v, &mut h);
    }
    for col in [c.color, c.border_color, c.background] {
        for v in [col.r, col.g, col.b, col.a] {
            f(v, &mut h);
        }
    }
    let (r, b) = (c.radii, c.border);
    for v in [
        r.top_left,
        r.top_right,
        r.bottom_right,
        r.bottom_left,
        b.top,
        b.right,
        b.bottom,
        b.left,
    ] {
        f(v, &mut h);
    }
    c.tile.atlas.0.hash(&mut h);
    for v in [
        c.tile.bounds.x(),
        c.tile.bounds.y(),
        c.tile.bounds.width(),
        c.tile.bounds.height(),
    ] {
        f(v, &mut h);
    }
    c.flags.hash(&mut h);
    h.finish()
}

fn bake(c: &Command, area: IRect) -> BakeReq {
    BakeReq {
        key: key(c, area),
        cmd: *c,
        area,
    }
}

/// Where a nine-patch piece sits along one axis of its box.
#[derive(Clone, Copy, PartialEq)]
enum Axis {
    /// Within the reach of the near (left/top) edge.
    Start,
    /// Within the reach of the far (right/bottom) edge.
    End,
    /// A one-pixel strip of a band: its pixels do not depend on where along the axis it is.
    Mid,
}

/// A quad piece's key, anchored on the edges it is near, so that the same corner or band
/// strip of a box that moved or changed size bakes once. Keys are in the shader's own
/// coordinates: it measures a pixel from the truncated origin (`v_rel`, see `shade`), so a
/// start-anchored piece is keyed by its integer offset from `trunc(edge)` and an end-anchored
/// one by its distance from `trunc(edge) + size`. A piece that crosses the box's centre on
/// an anchored axis takes the full key: there the shader picks the other corner's radius.
fn quad_key(c: &Command, area: IRect, ax: Axis, ay: Axis) -> BakeKey {
    let axis = |h: &mut std::collections::hash_map::DefaultHasher,
                a: Axis,
                at: i32,
                len: i32,
                edge: f32,
                size: f32|
     -> bool {
        let rel = at - edge as i32;
        let half = size * 0.5;
        match a {
            Axis::Start if (rel + len) as f32 - 0.5 < half => (0u8, rel, len).hash(h),
            Axis::End if rel as f32 + 0.5 > half => {
                (1u8, len, (size - rel as f32).to_bits()).hash(h)
            }
            Axis::Mid => (2u8, len).hash(h),
            _ => return false,
        }
        true
    };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if !axis(&mut h, ax, area.x, area.w, c.rect.x(), c.rect.width())
        || !axis(&mut h, ay, area.y, area.h, c.rect.y(), c.rect.height())
    {
        return key(c, area);
    }
    let f = |v: f32, h: &mut std::collections::hash_map::DefaultHasher| v.to_bits().hash(h);
    for col in [c.color, c.border_color, c.background] {
        for v in [col.r, col.g, col.b, col.a] {
            f(v, &mut h);
        }
    }
    let (r, b) = (c.radii, c.border);
    for v in [
        r.top_left,
        r.top_right,
        r.bottom_right,
        r.bottom_left,
        b.top,
        b.right,
        b.bottom,
        b.left,
    ] {
        f(v, &mut h);
    }
    c.flags.hash(&mut h);
    h.finish()
}

/// The regions a command may write: its pixels, cut by its clip and each scissor rect.
fn regions(c: &Command, scissor: &[geometry::Rect]) -> Vec<IRect> {
    let Some(p) = centres(c.rect) else {
        return Vec::new();
    };
    let Some(p) = centres(c.clip).and_then(|k| meet(p, k)) else {
        return Vec::new();
    };
    scissor
        .iter()
        .filter_map(|&s| outward(s).and_then(|s| meet(p, s)))
        .collect()
}

fn cut(piece: IRect, regions: &[IRect]) -> Vec<IRect> {
    regions.iter().filter_map(|r| meet(piece, *r)).collect()
}

fn command(
    ops: &mut Vec<Op>,
    stats: &mut PlanStats,
    c: &Command,
    scissor: &[geometry::Rect],
    class: &dyn Fn(AtlasId) -> Class,
) {
    let regions = regions(c, scissor);
    if regions.is_empty() {
        return;
    }
    let p = centres(c.rect).expect("regions are inside the rect");
    let blend = if c.is_opaque() {
        Blend::Copy
    } else {
        Blend::Over { global_alpha: 255 }
    };
    let whole_bake = |ops: &mut Vec<Op>| {
        let b = bake(c, p);
        let pairs = cut(p, &regions)
            .into_iter()
            .map(|d| (IRect::new(d.x - p.x, d.y - p.y, d.w, d.h), d))
            .collect();
        push(
            ops,
            Op::Baked {
                bake: b,
                pairs,
                blend,
            },
        );
    };
    let aligned = c.rect.x().fract() == 0.0
        && c.rect.y().fract() == 0.0
        && c.rect.width().fract() == 0.0
        && c.rect.height().fract() == 0.0;
    let t = c.tile.bounds;
    let one_to_one = aligned
        && t.width() == c.rect.width()
        && t.height() == c.rect.height()
        && t.x().fract() == 0.0
        && t.y().fract() == 0.0;
    // An opaque sprite or image composites onto its background: lay that down first.
    let background = |ops: &mut Vec<Op>| {
        if c.is_opaque() {
            let bg = shade(
                &Command {
                    flags: c.flags & !Command::KIND,
                    color: geometry::Color::TRANSPARENT,
                    ..*c
                },
                p.x,
                p.y,
                &no_sample,
            );
            push(
                ops,
                Op::Fill {
                    rects: cut(p, &regions),
                    argb: pm_argb(bg),
                },
            );
        }
    };
    let src_of =
        |d: IRect| IRect::new(t.x() as i32 + d.x - p.x, t.y() as i32 + d.y - p.y, d.w, d.h);
    match Kind::of(c) {
        Kind::Fill | Kind::Box => quad(ops, c, p, &regions, blend),
        Kind::Sprite => {
            if !one_to_one {
                return whole_bake(ops);
            }
            background(ops);
            let col = c.color;
            let argb = pm_argb(
                [col.r * col.a, col.g * col.a, col.b * col.a, col.a].map(crate::shade::unorm8),
            );
            let pairs = cut(p, &regions)
                .into_iter()
                .map(|d| (src_of(d), d))
                .collect();
            push(
                ops,
                Op::Tint {
                    page: c.tile.atlas,
                    pairs,
                    argb,
                },
            );
        }
        Kind::Image => {
            if class(c.tile.atlas) == Class::External {
                stats.skipped += 1;
                return;
            }
            let r = c.radii;
            let col = c.color;
            let plain = r.top_left == 0.0
                && r.top_right == 0.0
                && r.bottom_right == 0.0
                && r.bottom_left == 0.0
                && !c.is_grayscale()
                && (col.r, col.g, col.b) == (1.0, 1.0, 1.0);
            // One filter pass is measured safe up to 16x per axis. A downscale is baked: GLES
            // samples the mip chain there, which the filter blit cannot.
            let in_range = |src: f32, dst: f32| (1.0..=16.0).contains(&(dst / src));
            if !plain
                || !aligned
                || !in_range(t.width(), c.rect.width())
                || !in_range(t.height(), c.rect.height())
            {
                return whole_bake(ops);
            }
            background(ops);
            let over = Blend::Over {
                global_alpha: crate::shade::unorm8(c.opacity() * col.a),
            };
            if one_to_one {
                let pairs = cut(p, &regions)
                    .into_iter()
                    .map(|d| (src_of(d), d))
                    .collect();
                push(
                    ops,
                    Op::Blit {
                        page: c.tile.atlas,
                        pairs,
                        blend: over,
                    },
                );
            } else {
                let src = (
                    t.x() as f64,
                    t.y() as f64,
                    t.width() as f64,
                    t.height() as f64,
                );
                push(
                    ops,
                    Op::Filter {
                        page: c.tile.atlas,
                        src,
                        dst: p,
                        clips: cut(p, &regions),
                        blend: over,
                    },
                );
            }
        }
    }
}

/// A fill or a box as a nine-patch over its pixels `p`: corners baked, edge bands baked as
/// one-pixel strips and stretched, the middle one colour. Bands and corners reach one pixel
/// past the radius plus the border, beyond which the shader's output along a band does not
/// depend on the position along it (see the module notes in the spike report).
fn quad(ops: &mut Vec<Op>, c: &Command, p: IRect, regions: &[IRect], blend: Blend) {
    let (r, b) = (c.radii, c.border);
    // Whole columns/rows from the far edges that are partly covered.
    let frac_r = (p.x + p.w) - (c.rect.right()).floor() as i32;
    let frac_b = (p.y + p.h) - (c.rect.bottom()).floor() as i32;
    let reach = |radius: f32, border: f32| {
        if radius == 0.0 && border == 0.0 {
            0
        } else {
            (radius + border).ceil() as i32 + 1
        }
    };
    let kl = reach(r.top_left.max(r.bottom_left), b.left);
    let kt = reach(r.top_left.max(r.top_right), b.top);
    let kr = reach(r.top_right.max(r.bottom_right), b.right) + frac_r.max(0);
    let kb = reach(r.bottom_left.max(r.bottom_right), b.bottom) + frac_b.max(0);
    let constant = |ops: &mut Vec<Op>, piece: IRect| {
        let s = shade(c, piece.x, piece.y, &no_sample);
        let rects = cut(piece, regions);
        if rects.is_empty() {
            return;
        }
        let argb = pm_argb(s);
        match blend {
            Blend::Copy => push(ops, Op::Fill { rects, argb }),
            Blend::Over { .. } if argb == 0 => {}
            Blend::Over { .. } => push(ops, Op::TintOnes { rects, argb }),
        }
    };
    let baked = |ops: &mut Vec<Op>, piece: IRect, key: BakeKey| {
        let pairs: Vec<_> = cut(piece, regions)
            .into_iter()
            .map(|d| (IRect::new(d.x - piece.x, d.y - piece.y, d.w, d.h), d))
            .collect();
        if !pairs.is_empty() {
            push(
                ops,
                Op::Baked {
                    bake: BakeReq {
                        key,
                        cmd: *c,
                        area: piece,
                    },
                    pairs,
                    blend,
                },
            );
        }
    };
    let along = |i: usize| [Axis::Start, Axis::Mid, Axis::End][i];
    let anchored = |area: IRect, i: usize, j: usize| BakeReq {
        key: quad_key(c, area, along(i), along(j)),
        cmd: *c,
        area,
    };
    if kl + kr >= p.w || kt + kb >= p.h {
        if p.w == 1 && p.h == 1 {
            constant(ops, p)
        } else {
            baked(ops, p, key(c, p))
        }
        return;
    }
    let xs = [p.x, p.x + kl, p.x + p.w - kr, p.x + p.w];
    let ys = [p.y, p.y + kt, p.y + p.h - kb, p.y + p.h];
    for j in 0..3 {
        for i in 0..3 {
            let Some(piece) = nonempty(IRect::new(
                xs[i],
                ys[j],
                xs[i + 1] - xs[i],
                ys[j + 1] - ys[j],
            )) else {
                continue;
            };
            match (i == 1, j == 1) {
                (true, true) => constant(ops, piece),
                // A band along x: varies with y only.
                (true, false) if piece.h == 1 => constant(ops, piece),
                (true, false) => {
                    let clips = cut(piece, regions);
                    if !clips.is_empty() {
                        let strip = IRect::new(piece.x, piece.y, 1, piece.h);
                        push(
                            ops,
                            Op::Stretched {
                                bake: anchored(strip, i, j),
                                dst: piece,
                                clips,
                                blend,
                            },
                        );
                    }
                }
                // A band along y: varies with x only.
                (false, true) if piece.w == 1 => constant(ops, piece),
                (false, true) => {
                    let clips = cut(piece, regions);
                    if !clips.is_empty() {
                        let strip = IRect::new(piece.x, piece.y, piece.w, 1);
                        push(
                            ops,
                            Op::Stretched {
                                bake: anchored(strip, i, j),
                                dst: piece,
                                clips,
                                blend,
                            },
                        );
                    }
                }
                (false, false) if piece.w == 1 && piece.h == 1 => constant(ops, piece),
                (false, false) => baked(ops, piece, anchored(piece, i, j).key),
            }
        }
    }
}

#[cfg(test)]
mod tests;
