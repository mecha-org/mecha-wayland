//! Device test (Comet): the same queue drawn by `gles` and by `etna2d`, diffed per channel.
//! Prints `MATCH <name>: max .. mean .. p99.9 ..` per scene, `FINDING:` where max > 2, and
//! writes both images as PPM pairs under `$MATCH_OUT` (default /tmp/match) for review. Fails
//! only on gross divergence (mean > 1.0 or p99.9 > 16), which means a planning bug.

use atlas::{Atlas, AtlasTile, Bitmap, Class, Format};
use geometry::{Color, Corners, Insets, Point, Rect, Size};
use render::{Command, Pass, Queue, Shift};

const W: u32 = 540;
const H: u32 = 620;

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }
    fn f(&mut self) -> f32 {
        self.next() as f32 / (1u64 << 31) as f32
    }
    fn pick(&mut self, n: u32) -> u32 {
        self.next() % n
    }
    fn color(&mut self, alpha: bool) -> Color {
        Color::rgba(
            self.f(),
            self.f(),
            self.f(),
            if alpha && self.pick(2) == 0 {
                0.2 + 0.8 * self.f()
            } else {
                1.0
            },
        )
    }
}

struct Devices {
    gles: gles::Device,
    etna: etna2d::Device,
}

fn devices() -> Option<Devices> {
    let gles = match gles::Device::try_open(gles::Budget::default()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("skip: no gles ({e:?})");
            return None;
        }
    };
    let etna = match etna2d::Device::try_open() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("skip: no 2D core ({e:?})");
            return None;
        }
    };
    Some(Devices { gles, etna })
}

fn base(cmd: Rect, color: Color, z: f32) -> Command {
    Command {
        rect: cmd,
        z,
        color,
        border_color: color,
        background: Color::TRANSPARENT,
        radii: Corners::all(0.0),
        border: Insets::all(0.0),
        tile: AtlasTile {
            atlas: atlas::AtlasId(0),
            bounds: Rect::ZERO,
        },
        flags: Command::pack(Command::QUAD, false, false, 1.0),
        clip: Rect::new(0.0, 0.0, W as f32, H as f32),
    }
}

fn queue(cmds: Vec<Command>, clear: Color) -> Queue {
    let whole = Rect::new(0.0, 0.0, W as f32, H as f32);
    let n = cmds.len();
    let (mut o, t): (Vec<Command>, Vec<Command>) = cmds.into_iter().partition(|c| c.is_opaque());
    o.sort_by(|a, b| b.z.total_cmp(&a.z));
    Queue {
        size: Size::new(W as f32, H as f32),
        scale: 3.0,
        clear,
        depth: 2.0 * n as f32 + 4.0,
        scissor: vec![whole],
        copy: Vec::new(),
        opaque: Pass {
            scissor: vec![whole],
            commands: o,
        },
        translucent: Pass {
            scissor: vec![whole],
            commands: t,
        },
    }
}

struct Diff {
    max: u8,
    mean: f64,
    p999: u8,
}

fn diff(a: &[u8], b: &[u8], channels: usize) -> Diff {
    let mut hist = [0u64; 256];
    let mut sum = 0u64;
    let mut n = 0u64;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0) {
        for c in 0..channels {
            let e = pa[c].abs_diff(pb[c]);
            hist[e as usize] += 1;
            sum += e as u64;
            n += 1;
        }
    }
    let max = hist.iter().rposition(|&h| h > 0).unwrap_or(0) as u8;
    let mut acc = 0;
    let mut p999 = 0;
    for (e, h) in hist.iter().enumerate() {
        acc += h;
        if acc as f64 >= 0.999 * n as f64 {
            p999 = e as u8;
            break;
        }
    }
    Diff {
        max,
        mean: sum as f64 / n as f64,
        p999,
    }
}

fn ppm(name: &str, rgba: &[u8]) {
    let dir = std::env::var("MATCH_OUT").unwrap_or_else(|_| "/tmp/match".into());
    let _ = std::fs::create_dir_all(&dir);
    let mut out = format!("P6\n{W} {H}\n255\n").into_bytes();
    for p in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&p[..3]);
    }
    let _ = std::fs::write(format!("{dir}/{name}.ppm"), out);
}

/// Draws `q` on both devices into fresh targets and reports the difference.
fn compare(d: &mut Devices, name: &str, atlas: &Atlas, q: &Queue, alpha: bool) -> Diff {
    d.gles.upload(atlas);
    d.etna.upload(atlas);
    let gt = if alpha {
        d.gles.target_with_alpha(W, H, &[])
    } else {
        d.gles.target(W, H, &[])
    };
    d.gles.draw(&gt, q);
    let g = d.gles.read(&gt);
    d.gles.destroy(gt);
    let et = if alpha {
        d.etna.target_with_alpha(W, H, &[])
    } else {
        d.etna.target(W, H, &[])
    };
    d.etna.draw(&et, q);
    let e = d.etna.read(&et);
    let s = d.etna.stats();
    d.etna.destroy(et);
    report(name, &g, &e, if alpha { 4 } else { 3 }, &format!("{s:?}"))
}

fn report(name: &str, g: &[u8], e: &[u8], channels: usize, stats: &str) -> Diff {
    let r = diff(g, e, channels);
    println!(
        "MATCH {name}: max {} mean {:.4} p99.9 {}  [{stats}]",
        r.max, r.mean, r.p999
    );
    if r.max > 2 {
        println!("FINDING: {name} max error {}", r.max);
        let mut worst: Vec<(u8, usize)> = g
            .as_chunks::<4>()
            .0
            .iter()
            .zip(e.as_chunks::<4>().0)
            .enumerate()
            .map(|(i, (a, b))| ((0..channels).map(|c| a[c].abs_diff(b[c])).max().unwrap(), i))
            .filter(|(d, _)| *d > 2)
            .collect();
        let bad = worst.len();
        worst.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (d, i) in worst.iter().take(6) {
            let (x, y) = (i % W as usize, i / W as usize);
            println!(
                "  ({x},{y}) err {d}: gles {:?} etna {:?}",
                &g[i * 4..i * 4 + 4],
                &e[i * 4..i * 4 + 4]
            );
        }
        println!("  {bad} pixels off by more than 2");
        ppm(&format!("{name}-gles"), g);
        ppm(&format!("{name}-etna"), e);
    }
    assert!(
        r.mean <= 1.0 && r.p999 <= 16,
        "{name}: gross divergence (mean {:.3}, p99.9 {})",
        r.mean,
        r.p999
    );
    r
}

fn grid(
    rng: &mut Lcg,
    n: usize,
    mut make: impl FnMut(&mut Lcg, Rect, f32) -> Command,
) -> Vec<Command> {
    let cols = 9;
    let (cw, ch) = (W as f32 / cols as f32, 60.0);
    (0..n)
        .map(|i| {
            let (cx, cy) = ((i % cols) as f32 * cw, (i / cols) as f32 * ch);
            let w = 8.0 + (rng.f() * (cw - 14.0) * 3.0).floor() / 3.0;
            let h = 8.0 + (rng.f() * (ch - 14.0) * 3.0).floor() / 3.0;
            let r = Rect::new(cx.floor() + 3.0, cy + 3.0, w, h);
            make(rng, r, 2.0 + 2.0 * i as f32)
        })
        .collect()
}

#[test]
fn fills() {
    let Some(mut d) = devices() else { return };
    let mut rng = Lcg(1);
    let cmds = grid(&mut rng, 90, |rng, r, z| {
        let mut c = base(r, rng.color(true), z);
        if rng.pick(3) == 0 {
            c.flags |= Command::OPAQUE;
            c.background = Color::rgb(0.9, 0.9, 0.95);
            c.color.a = 1.0;
        }
        c
    });
    compare(
        &mut d,
        "fills",
        &Atlas::new(),
        &queue(cmds, Color::rgb(0.9, 0.9, 0.95)),
        false,
    );
}

#[test]
fn rounded_boxes_and_borders() {
    let Some(mut d) = devices() else { return };
    let mut rng = Lcg(2);
    let cmds = grid(&mut rng, 90, |rng, r, z| {
        let mut c = base(r, rng.color(true), z);
        let rad = (rng.f() * 25.0)
            .floor()
            .min(r.width().min(r.height()) / 2.0);
        c.radii = Corners::new(rad, rad, (rng.f() * rad).floor(), rad);
        if rng.pick(2) == 0 {
            c.border = Insets::all((rng.f() * 5.0).floor() + 1.0);
            c.border_color = rng.color(false);
        }
        if rng.pick(3) == 0 {
            c.flags |= Command::OPAQUE;
            c.background = Color::rgb(0.1, 0.1, 0.12);
        }
        c
    });
    compare(
        &mut d,
        "rounded_boxes_and_borders",
        &Atlas::new(),
        &queue(cmds, Color::rgb(0.1, 0.1, 0.12)),
        false,
    );
}

/// Coverage sprites drawn 1:1 (text-like runs, some overlapping) and a few scaled.
#[test]
fn sprites() {
    let Some(mut d) = devices() else { return };
    let mut rng = Lcg(3);
    let mut atlas = Atlas::new();
    let tiles: Vec<AtlasTile> = (0..40)
        .map(|_| {
            let (w, h) = (6 + rng.pick(10), 10 + rng.pick(14));
            let px = (0..w * h)
                .map(|_| {
                    if rng.pick(3) == 0 {
                        0
                    } else {
                        rng.pick(256) as u8
                    }
                })
                .collect();
            let id = atlas
                .insert(
                    Class::Icon,
                    &Bitmap {
                        width: w,
                        height: h,
                        format: Format::R8,
                        pixels: px,
                    },
                )
                .unwrap();
            atlas.sprite(id).tile
        })
        .collect();
    let mut cmds = Vec::new();
    let mut z = 2.0;
    for line in 0..20 {
        let opaque = line % 3 == 0;
        let tint = rng.color(!opaque);
        let mut x = 4.0;
        while x < W as f32 - 30.0 {
            let t = tiles[rng.pick(tiles.len() as u32) as usize];
            let mut c = base(
                Rect::new(
                    x,
                    6.0 + 30.0 * line as f32,
                    t.bounds.width(),
                    t.bounds.height(),
                ),
                tint,
                z,
            );
            c.tile = t;
            c.flags = Command::pack(Command::SPRITE, opaque, false, 1.0);
            if opaque {
                c.background = Color::rgb(0.95, 0.95, 0.9);
            }
            cmds.push(c);
            z += 2.0;
            x += t.bounds.width() - 1.0; // overlap by one column
        }
    }
    for (i, &t) in tiles.iter().enumerate().take(6) {
        let s = 1.5 + i as f32 * 0.5;
        let mut c = base(
            Rect::new(
                20.0 + 80.0 * i as f32,
                600.0 - t.bounds.height() * s,
                t.bounds.width() * s,
                t.bounds.height() * s,
            ),
            Color::rgb(0.1, 0.1, 0.4),
            z,
        );
        c.tile = t;
        c.flags = Command::pack(Command::SPRITE, false, false, 1.0);
        cmds.push(c);
        z += 2.0;
    }
    compare(
        &mut d,
        "sprites",
        &atlas,
        &queue(cmds, Color::rgb(0.95, 0.95, 0.9)),
        false,
    );
}

#[test]
fn images() {
    let Some(mut d) = devices() else { return };
    let mut rng = Lcg(4);
    let mut atlas = Atlas::new();
    let tiles: Vec<AtlasTile> = (0..6)
        .map(|i| {
            let (w, h) = (40 + 10 * i, 30 + 8 * i);
            // a smooth gradient with an alpha ramp, so filtering differences show as small errors
            let mut px = Vec::new();
            for y in 0..h {
                for x in 0..w {
                    px.extend_from_slice(&[
                        (x * 255 / w) as u8,
                        (y * 255 / h) as u8,
                        128,
                        if i % 2 == 0 { 255 } else { (x * 255 / w) as u8 },
                    ]);
                }
            }
            let id = atlas
                .insert(
                    Class::Image,
                    &Bitmap {
                        width: w,
                        height: h,
                        format: Format::Rgba8,
                        pixels: px,
                    },
                )
                .unwrap();
            atlas.sprite(id).tile
        })
        .collect();
    let mut cmds = Vec::new();
    let mut z = 2.0;
    for (i, t) in tiles.iter().enumerate() {
        for (j, (scale, radius, gray, opacity)) in [
            (1.0, 0.0, false, 1.0),
            (1.0, 0.0, false, 0.6),
            (2.0, 0.0, false, 1.0),
            (0.75, 0.0, false, 1.0),
            (1.0, 8.0, false, 1.0),
            (1.0, 0.0, true, 1.0),
        ]
        .iter()
        .enumerate()
        {
            let r = Rect::new(
                4.0 + 90.0 * j as f32,
                4.0 + 100.0 * i as f32,
                (t.bounds.width() * scale).round(),
                (t.bounds.height() * scale).round(),
            );
            let mut c = base(r, Color::rgba(1.0, 1.0, 1.0, 1.0), z);
            c.tile = *t;
            c.radii = Corners::all(*radius);
            c.flags = Command::pack(Command::IMAGE, false, *gray, *opacity);
            c.clip = Rect::new(4.0 + 90.0 * j as f32, 4.0 + 100.0 * i as f32, 88.0, 98.0);
            cmds.push(c);
            z += 2.0;
            let _ = rng.next();
        }
    }
    compare(
        &mut d,
        "images",
        &atlas,
        &queue(cmds, Color::rgb(0.3, 0.3, 0.3)),
        false,
    );
}

#[test]
fn clip_by_viewport() {
    let Some(mut d) = devices() else { return };
    let mut rng = Lcg(5);
    let clip = Rect::new(30.5, 40.25, 400.0, 300.5);
    let cmds = grid(&mut rng, 80, |rng, r, z| {
        let mut c = base(r, rng.color(true), z);
        c.radii = Corners::all(6.0);
        c.clip = clip;
        c
    });
    compare(
        &mut d,
        "clip_by_viewport",
        &Atlas::new(),
        &queue(cmds, Color::rgb(1.0, 1.0, 1.0)),
        false,
    );
}

#[test]
fn transparent_background_alpha() {
    let Some(mut d) = devices() else { return };
    let mut rng = Lcg(6);
    let cmds = grid(&mut rng, 60, |rng, r, z| {
        let mut c = base(r, rng.color(true), z);
        c.radii = Corners::all(5.0);
        if rng.pick(2) == 0 {
            c.flags |= Command::OPAQUE;
            c.background = Color::TRANSPARENT;
        }
        c
    });
    compare(
        &mut d,
        "transparent_background_alpha",
        &Atlas::new(),
        &queue(cmds, Color::rgba(0.0, 0.0, 0.0, 0.0)),
        true,
    );
}

#[test]
fn damage_rects_only() {
    let Some(mut d) = devices() else { return };
    let mut rng = Lcg(7);
    let cmds = grid(&mut rng, 90, |rng, r, z| {
        let mut c = base(r, rng.color(true), z);
        c.radii = Corners::all(4.0);
        c
    });
    let mut q = queue(cmds, Color::rgb(0.5, 0.5, 0.5));
    let damage = vec![
        Rect::new(10.0, 10.0, 200.5, 100.0),
        Rect::new(250.0, 300.0, 100.0, 200.25),
    ];
    q.scissor = damage.clone();
    q.opaque.scissor = damage.clone();
    q.translucent.scissor = damage;
    compare(&mut d, "damage_rects_only", &Atlas::new(), &q, false);
}

#[test]
fn shift_matches() {
    let Some(mut d) = devices() else { return };
    let mut rng = Lcg(8);
    let cmds = grid(&mut rng, 90, |rng, r, z| base(r, rng.color(false), z));
    let q = queue(cmds, Color::rgb(0.2, 0.2, 0.2));
    let atlas = Atlas::new();
    d.gles.upload(&atlas);
    d.etna.upload(&atlas);
    let shift = Shift {
        area: Rect::new(20.0, 30.0, 400.0, 500.0),
        by: Point::new(0.0, 37.0),
    };
    let copy = [Rect::new(0.0, 0.0, W as f32, 30.0)];
    let (ga, gb) = (d.gles.target(W, H, &[]), d.gles.target(W, H, &[]));
    d.gles.draw(&ga, &q);
    d.gles.shift(&ga, &gb, shift, &copy);
    let g = d.gles.read(&gb);
    let (ea, eb) = (d.etna.target(W, H, &[]), d.etna.target(W, H, &[]));
    d.etna.draw(&ea, &q);
    d.etna.shift(&ea, &eb, shift, &copy);
    let e = d.etna.read(&eb);
    // Outside what the shift writes, both targets hold their own uninitialised contents.
    let mask = |v: &[u8]| {
        let mut v = v.to_vec();
        for y in 0..H {
            for x in 0..W {
                let inside = (y < 30) || ((20..420).contains(&x) && (30..530 - 37).contains(&y));
                if !inside {
                    let o = ((y * W + x) * 4) as usize;
                    v[o..o + 4].copy_from_slice(&[0, 0, 0, 255]);
                }
            }
        }
        v
    };
    report("shift_matches", &mask(&g), &mask(&e), 3, "");
    d.gles.destroy(ga);
    d.gles.destroy(gb);
    d.etna.destroy(ea);
    d.etna.destroy(eb);
}
