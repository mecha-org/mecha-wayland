use super::*;
use atlas::AtlasTile;
use geometry::{Color, Corners, Insets, Rect, Size};
use render::Pass;

const W: i32 = 200;
const H: i32 = 120;

fn quad(rect: Rect, color: Color, z: f32) -> Command {
    Command {
        rect,
        z,
        color,
        border_color: color,
        background: Color::TRANSPARENT,
        radii: Corners::all(0.0),
        border: Insets::all(0.0),
        tile: AtlasTile { atlas: AtlasId(0), bounds: Rect::ZERO },
        flags: Command::pack(Command::QUAD, false, false, 1.0),
        clip: Rect::new(0.0, 0.0, W as f32, H as f32),
    }
}

fn opaque(mut c: Command, bg: Color) -> Command {
    c.flags |= Command::OPAQUE;
    c.background = bg;
    c
}

fn sprite(rect: Rect, tile: Rect, page: u32, z: f32) -> Command {
    let mut c = quad(rect, Color::rgba(0.1, 0.2, 0.3, 1.0), z);
    c.tile = AtlasTile { atlas: AtlasId(page), bounds: tile };
    c.flags = Command::pack(Command::SPRITE, false, false, 1.0);
    c
}

fn image(rect: Rect, tile: Rect, page: u32, z: f32) -> Command {
    let mut c = quad(rect, Color::rgba(1.0, 1.0, 1.0, 1.0), z);
    c.tile = AtlasTile { atlas: AtlasId(page), bounds: tile };
    c.flags = Command::pack(Command::IMAGE, false, false, 1.0);
    c
}

fn queue(cmds: &[Command]) -> Queue {
    let whole = Rect::new(0.0, 0.0, W as f32, H as f32);
    let (o, t): (Vec<Command>, Vec<Command>) = cmds.iter().partition(|c| c.is_opaque());
    // GLES's opaque list is nearest first; the planner must not rely on list order there.
    let mut o = o;
    o.reverse();
    Queue {
        size: Size::new(W as f32, H as f32),
        scale: 1.0,
        clear: Color::rgb(0.1, 0.2, 0.3),
        depth: 1000.0,
        scissor: vec![whole],
        copy: Vec::new(),
        opaque: Pass { scissor: if o.is_empty() { vec![] } else { vec![whole] }, commands: o },
        translucent: Pass { scissor: if t.is_empty() { vec![] } else { vec![whole] }, commands: t },
    }
}

fn classes(id: AtlasId) -> Class {
    match id.0 {
        1 => Class::Glyph,
        2 => Class::Icon,
        3 => Class::Image,
        _ => Class::External,
    }
}

fn ir(x: i32, y: i32, w: i32, h: i32) -> IRect {
    IRect::new(x, y, w, h)
}

// --- a CPU reference: GLES's result, and the ops' result -----------------------------------

type Px = [u8; 4];

fn over(src: Px, dst: Px) -> Px {
    let a = src[3] as f32 / 255.0;
    std::array::from_fn(|i| (src[i] as f32 + dst[i] as f32 * (1.0 - a)).round().min(255.0) as u8)
}

fn argb_px(argb: u32) -> Px {
    [(argb >> 16) as u8, (argb >> 8) as u8, argb as u8, (argb >> 24) as u8]
}

fn none(_: f32, _: f32) -> [f32; 4] {
    [0.0; 4]
}

fn centre_in(r: Rect, x: i32, y: i32) -> bool {
    let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
    cx > r.x() && cx < r.right() && cy > r.y() && cy < r.bottom()
}

/// Quads only: every command shaded per pixel, in z order.
fn truth(q: &Queue) -> Vec<Px> {
    let clear = [26, 51, 77, 255];
    let mut fb = vec![clear; (W * H) as usize];
    let mut all: Vec<&Command> = q.opaque.commands.iter().chain(&q.translucent.commands).collect();
    all.sort_by(|a, b| a.z.total_cmp(&b.z));
    for c in all {
        for y in 0..H {
            for x in 0..W {
                if !centre_in(c.rect, x, y) || !centre_in(c.clip, x, y) {
                    continue;
                }
                let s = shade(c, x, y, &none);
                let p = &mut fb[(y * W + x) as usize];
                *p = if c.is_opaque() { s } else { over(s, *p) };
            }
        }
    }
    fb
}

fn run(ops: &[Op]) -> Vec<Px> {
    let mut fb = vec![[0u8; 4]; (W * H) as usize];
    let mut put = |fb: &mut Vec<Px>, x: i32, y: i32, s: Px, blend: Blend| {
        let p = &mut fb[(y * W + x) as usize];
        *p = match blend {
            Blend::Copy => s,
            Blend::Over { .. } => over(s, *p),
        };
    };
    let baked = |b: &BakeReq, x: i32, y: i32| shade(&b.cmd, b.area.x + x, b.area.y + y, &none);
    for op in ops {
        match op {
            Op::Fill { rects, argb } => {
                for r in rects {
                    for y in r.y..r.y + r.h {
                        for x in r.x..r.x + r.w {
                            put(&mut fb, x, y, argb_px(*argb), Blend::Copy);
                        }
                    }
                }
            }
            Op::TintOnes { rects, argb } => {
                for r in rects {
                    for y in r.y..r.y + r.h {
                        for x in r.x..r.x + r.w {
                            put(&mut fb, x, y, argb_px(*argb), Blend::Over { global_alpha: 255 });
                        }
                    }
                }
            }
            Op::Baked { bake, pairs, blend } => {
                for (s, d) in pairs {
                    assert_eq!((s.w, s.h), (d.w, d.h));
                    for j in 0..d.h {
                        for i in 0..d.w {
                            put(&mut fb, d.x + i, d.y + j, baked(bake, s.x + i, s.y + j), *blend);
                        }
                    }
                }
            }
            Op::Stretched { bake, dst, clips, blend } => {
                assert!(bake.area.w == 1 || bake.area.h == 1, "a stretched bake is a strip");
                for c in clips {
                    for y in c.y..c.y + c.h {
                        for x in c.x..c.x + c.w {
                            assert!(x >= dst.x && x < dst.x + dst.w && y >= dst.y && y < dst.y + dst.h);
                            let (i, j) = if bake.area.w == 1 { (0, y - dst.y) } else { (x - dst.x, 0) };
                            put(&mut fb, x, y, baked(bake, i, j), *blend);
                        }
                    }
                }
            }
            other => panic!("quads never plan as {other:?}"),
        }
    }
    fb
}

fn assert_reproduces(q: &Queue) {
    let (ops, _) = plan(q, &classes);
    let (want, got) = (truth(q), run(&ops));
    for y in 0..H {
        for x in 0..W {
            let (a, b) = (want[(y * W + x) as usize], got[(y * W + x) as usize]);
            assert!(
                a.iter().zip(b).take(3).all(|(p, q)| p.abs_diff(q) <= 1),
                "pixel ({x},{y}): truth {a:?}, ops {b:?}"
            );
        }
    }
}

// --- the planner ------------------------------------------------------------------------------

#[test]
fn clear_then_opaque_then_translucent_by_z() {
    let back = quad(Rect::new(10.0, 10.0, 50.0, 50.0), Color::rgba(1.0, 0.0, 0.0, 0.5), 2.0);
    let front = opaque(quad(Rect::new(20.0, 20.0, 10.0, 10.0), Color::rgb(0.0, 1.0, 0.0), 4.0), Color::BLACK);
    let (ops, _) = plan(&queue(&[front, back]), &classes);
    assert_eq!(ops[0], Op::Fill { rects: vec![ir(0, 0, W, H)], argb: 0xff1a334d });
    assert!(matches!(ops[1], Op::TintOnes { .. }), "z 2 translucent first: {:?}", ops[1]);
    assert_eq!(ops[2], Op::Fill { rects: vec![ir(20, 20, 10, 10)], argb: 0xff00ff00 });
    assert_eq!(ops.len(), 3);
}

#[test]
fn opaque_glyphs_overlap_like_gles() {
    let bg = Color::rgb(1.0, 1.0, 1.0);
    let mut a = sprite(Rect::new(10.0, 10.0, 8.0, 12.0), Rect::new(0.0, 0.0, 8.0, 12.0), 1, 2.0);
    let mut b = sprite(Rect::new(15.0, 10.0, 8.0, 12.0), Rect::new(8.0, 0.0, 8.0, 12.0), 1, 4.0);
    a = opaque(a, bg);
    b = opaque(b, bg);
    let (ops, _) = plan(&queue(&[a, b]), &classes);
    // clear, a's background, a's tint, b's background (over a's ink), b's tint
    assert_eq!(ops.len(), 5, "{ops:#?}");
    assert_eq!(ops[1], Op::Fill { rects: vec![ir(10, 10, 8, 12)], argb: 0xffffffff });
    assert!(matches!(&ops[2], Op::Tint { page: AtlasId(1), pairs, .. } if pairs == &vec![(ir(0, 0, 8, 12), ir(10, 10, 8, 12))]));
    assert_eq!(ops[3], Op::Fill { rects: vec![ir(15, 10, 8, 12)], argb: 0xffffffff });
    assert!(matches!(&ops[4], Op::Tint { .. }));
}

#[test]
fn fractional_right_edge_is_a_constant_column() {
    // 10.667 wide: column 20 is centred 0.167 inside the edge, a partial-coverage column.
    let c = quad(Rect::new(10.0, 10.0, 10.0 + 2.0 / 3.0, 5.0), Color::rgba(1.0, 1.0, 1.0, 1.0), 2.0);
    let q = queue(&[c]);
    let (ops, _) = plan(&q, &classes);
    assert!(ops.iter().all(|o| matches!(o, Op::Fill { .. } | Op::TintOnes { .. })), "no bake: {ops:#?}");
    assert_reproduces(&q);
}

#[test]
fn clipped_away_emits_nothing() {
    let mut c = quad(Rect::new(10.0, 10.0, 20.0, 20.0), Color::rgb(1.0, 0.0, 0.0), 2.0);
    c.clip = Rect::new(100.0, 100.0, 10.0, 10.0);
    let (ops, stats) = plan(&queue(&[c]), &classes);
    assert_eq!(ops.len(), 1, "only the clear: {ops:#?}");
    assert_eq!(stats.commands, 1);
}

#[test]
fn rounded_box_is_interior_bands_corners() {
    let mut c = quad(Rect::new(20.0, 20.0, 100.0, 40.0), Color::rgb(0.2, 0.6, 0.4), 2.0);
    c.radii = Corners::all(8.0);
    let q = queue(&[c]);
    let (ops, _) = plan(&q, &classes);
    let fills = ops[1..].iter().filter(|o| matches!(o, Op::TintOnes { .. } | Op::Fill { .. })).count();
    let strips = ops.iter().filter(|o| matches!(o, Op::Stretched { .. })).count();
    let corners: Vec<_> = ops
        .iter()
        .filter_map(|o| match o {
            Op::Baked { bake, .. } => Some((bake.area.w, bake.area.h)),
            _ => None,
        })
        .collect();
    assert_eq!((fills, strips), (1, 4), "{ops:#?}");
    assert_eq!(corners, vec![(9, 9); 4]);
    assert_reproduces(&q);
}

#[test]
fn boxes_reproduce_shade() {
    let mut rng = 7u64;
    let mut f = || {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (rng >> 40) as f32 / (1u64 << 24) as f32
    };
    for i in 0..60 {
        let w = 4.0 + (f() * 150.0 / 3.0).floor() * 1.0 + (f() * 3.0).floor() / 3.0;
        let h = 4.0 + (f() * 90.0 / 3.0).floor() + (f() * 3.0).floor() / 3.0;
        let mut c = quad(Rect::new((f() * 30.0).floor(), (f() * 20.0).floor(), w, h), Color::rgba(f(), f(), f(), 0.3 + 0.7 * f()), 2.0);
        let r = (f() * 16.0).floor().min(w.min(h) / 2.0);
        c.radii = Corners::new(r, (f() * 2.0).floor() * r, r, (f() * r).floor());
        if f() < 0.5 {
            c.border = Insets::new((f() * 5.0).floor(), (f() * 5.0).floor(), (f() * 5.0).floor(), (f() * 5.0).floor());
            c.border_color = Color::rgba(f(), f(), f(), 1.0);
        }
        if f() < 0.4 {
            c = opaque(c, Color::rgb(f(), f(), f()));
        }
        if f() < 0.3 {
            c.clip = Rect::new(c.rect.x() + 3.0, c.rect.y() + 2.5, w * 0.5, h);
        }
        let q = queue(&[c]);
        eprintln!("case {i}: {c:?}");
        assert_reproduces(&q);
    }
}

#[test]
fn scaled_icon_is_baked() {
    let c = sprite(Rect::new(10.0, 10.0, 24.0, 24.0), Rect::new(0.0, 0.0, 48.0, 48.0), 2, 2.0);
    let (ops, _) = plan(&queue(&[c]), &classes);
    assert!(matches!(&ops[1], Op::Baked { bake, .. } if bake.area == ir(10, 10, 24, 24)), "{ops:#?}");
}

#[test]
fn rounded_image_is_baked() {
    let mut c = image(Rect::new(10.0, 10.0, 30.0, 20.0), Rect::new(0.0, 0.0, 30.0, 20.0), 3, 2.0);
    c.radii = Corners::all(4.0);
    let (ops, _) = plan(&queue(&[c]), &classes);
    assert!(matches!(&ops[1], Op::Baked { bake, .. } if bake.area == ir(10, 10, 30, 20)), "{ops:#?}");
}

#[test]
fn plain_images_blit_or_filter() {
    let one = image(Rect::new(10.0, 10.0, 30.0, 20.0), Rect::new(5.0, 6.0, 30.0, 20.0), 3, 2.0);
    let scaled = image(Rect::new(50.0, 10.0, 60.0, 40.0), Rect::new(5.0, 6.0, 30.0, 20.0), 3, 4.0);
    let (ops, _) = plan(&queue(&[one, scaled]), &classes);
    assert_eq!(
        ops[1],
        Op::Blit { page: AtlasId(3), pairs: vec![(ir(5, 6, 30, 20), ir(10, 10, 30, 20))], blend: Blend::Over { global_alpha: 255 } }
    );
    assert!(matches!(&ops[2], Op::Filter { page: AtlasId(3), dst, src, .. } if *dst == ir(50, 10, 60, 40) && *src == (5.0, 6.0, 30.0, 20.0)), "{ops:#?}");
}

#[test]
fn external_pages_are_skipped() {
    let c = image(Rect::new(10.0, 10.0, 30.0, 20.0), Rect::new(0.0, 0.0, 30.0, 20.0), 9, 2.0);
    let (ops, stats) = plan(&queue(&[c]), &classes);
    assert_eq!((ops.len(), stats.skipped), (1, 1));
}

#[test]
fn merges_adjacent_same_tint() {
    let glyphs: Vec<Command> = (0..5)
        .map(|i| sprite(Rect::new(10.0 + 9.0 * i as f32, 10.0, 8.0, 12.0), Rect::new(8.0 * i as f32, 0.0, 8.0, 12.0), 1, 2.0 + 2.0 * i as f32))
        .collect();
    let (ops, _) = plan(&queue(&glyphs), &classes);
    assert_eq!(ops.len(), 2, "{ops:#?}");
    assert!(matches!(&ops[1], Op::Tint { pairs, .. } if pairs.len() == 5));
}
