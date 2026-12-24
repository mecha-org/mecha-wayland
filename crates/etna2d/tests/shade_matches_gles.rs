//! Device test (needs a GLES device): `etna2d::shade` against what `gles` draws, command by
//! command, each alone in its own 64×64 cell over a black clear. Compares RGB (an XRGB target
//! over black: the translucent pass adds exactly the shaded colour; the opaque pass writes it).
//! Prints a per-kind error summary and `FINDING:` lines; fails only above 2.

use atlas::{Atlas, Bitmap, Class, Format};
use etna2d::shade::{Kind, shade};
use geometry::{Color, Corners, Insets, Rect, Size};
use gles::{Budget, Device, Error};
use render::{Command, Pass, Queue};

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
}

const CELL: i32 = 64;
const SIDE: u32 = 1024;

#[test]
fn shade_matches_gles() {
    let mut dev = match Device::try_open(Budget::default()) {
        Ok(d) => d,
        Err(Error::NoDevice) => return eprintln!("skip: no render node"),
        Err(e) => panic!("{e:?}"),
    };
    let mut rng = Lcg(0x5eed);
    let mut atlas = Atlas::new();
    // Coverage icons and premultiplied images, drawn 1:1.
    let icons: Vec<_> = (0..8)
        .map(|_| {
            let (w, h) = (6 + rng.pick(20), 6 + rng.pick(20));
            let pixels = (0..w * h).map(|_| rng.pick(256) as u8).collect();
            let id = atlas
                .insert(
                    Class::Icon,
                    &Bitmap {
                        width: w,
                        height: h,
                        format: Format::R8,
                        pixels,
                    },
                )
                .unwrap();
            atlas.sprite(id).tile
        })
        .collect();
    let images: Vec<_> = (0..8)
        .map(|_| {
            let (w, h) = (10 + rng.pick(40), 10 + rng.pick(40));
            let pixels = (0..w * h * 4).map(|_| rng.pick(256) as u8).collect();
            let id = atlas
                .insert(
                    Class::Image,
                    &Bitmap {
                        width: w,
                        height: h,
                        format: Format::Rgba8,
                        pixels,
                    },
                )
                .unwrap();
            atlas.sprite(id).tile
        })
        .collect();
    dev.upload(&atlas);

    let per_row = SIDE as i32 / CELL;
    let n = (per_row * per_row) as usize;
    let mut cmds = Vec::new();
    for i in 0..n {
        let (cx, cy) = ((i as i32 % per_row) * CELL, (i as i32 / per_row) * CELL);
        let col = |r: &mut Lcg| {
            Color::rgba(
                r.f(),
                r.f(),
                r.f(),
                if r.pick(3) == 0 { r.f() } else { 1.0 },
            )
        };
        let kind = rng.pick(4);
        let opaque = kind < 2 && rng.pick(3) == 0;
        let (x, y) = (cx + 2 + rng.pick(6) as i32, cy + 2 + rng.pick(6) as i32);
        // Sizes in thirds of a pixel, as at scale 3.
        let (w, h) = (
            6.0 + rng.pick(130) as f32 / 3.0,
            6.0 + rng.pick(130) as f32 / 3.0,
        );
        let mut c = Command {
            rect: Rect::new(x as f32, y as f32, w, h),
            z: 2.0 * i as f32,
            color: col(&mut rng),
            border_color: Color::TRANSPARENT,
            background: if opaque {
                Color::rgba(rng.f(), rng.f(), rng.f(), 1.0)
            } else {
                Color::TRANSPARENT
            },
            radii: Corners::all(0.0),
            border: Insets::all(0.0),
            tile: atlas::AtlasTile {
                atlas: atlas::AtlasId(0),
                bounds: Rect::ZERO,
            },
            flags: 0,
            clip: Rect::new(cx as f32, cy as f32, CELL as f32, CELL as f32),
        };
        c.border_color = c.color;
        match kind {
            0 | 1 => {
                if kind == 1 {
                    let r = (rng.pick(13) as f32).min(w.min(h) / 2.0);
                    c.radii = Corners::new(r, rng.pick(2) as f32 * r, r, r);
                    if rng.pick(2) == 0 {
                        c.border = Insets::new(
                            rng.pick(5) as f32,
                            rng.pick(5) as f32,
                            rng.pick(5) as f32,
                            rng.pick(5) as f32,
                        );
                        c.border_color = col(&mut rng);
                    }
                }
                c.flags = Command::pack(Command::QUAD, opaque, false, 1.0);
            }
            2 => {
                let t = icons[rng.pick(icons.len() as u32) as usize];
                c.tile = t;
                c.rect = Rect::new(x as f32, y as f32, t.bounds.width(), t.bounds.height());
                c.flags = Command::pack(Command::SPRITE, false, false, 1.0);
            }
            _ => {
                let t = images[rng.pick(images.len() as u32) as usize];
                c.tile = t;
                c.rect = Rect::new(x as f32, y as f32, t.bounds.width(), t.bounds.height());
                c.color = Color::rgba(1.0, 1.0, 1.0, 1.0);
                let r = rng.pick(10) as f32;
                c.radii = Corners::all(r.min(t.bounds.width().min(t.bounds.height()) / 2.0));
                c.flags =
                    Command::pack(Command::IMAGE, false, rng.pick(3) == 0, 0.3 + 0.7 * rng.f());
            }
        }
        cmds.push(c);
    }
    let whole = Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32);
    let (opaque, translucent): (Vec<_>, Vec<_>) = cmds.iter().partition(|c| c.is_opaque());
    let queue = Queue {
        size: Size::new(SIDE as f32, SIDE as f32),
        scale: 1.0,
        clear: Color::rgb(0.0, 0.0, 0.0),
        depth: 2.0 * n as f32 + 2.0,
        scissor: vec![whole],
        copy: Vec::new(),
        opaque: Pass {
            scissor: vec![whole],
            commands: opaque.into_iter().copied().collect(),
        },
        translucent: Pass {
            scissor: vec![whole],
            commands: translucent.into_iter().copied().collect(),
        },
    };
    let target = dev.target(SIDE, SIDE, &[]);
    dev.draw(&target, &queue);
    let got = dev.read(&target);
    dev.destroy(target);

    let page = |id: atlas::AtlasId| atlas.pages().find(|p| p.id() == id).unwrap();
    let mut worst = [0u8; 4];
    let mut hist = [[0u64; 256]; 4];
    let mut examples = Vec::new();
    for c in &cmds {
        let kind = Kind::of(c);
        let k = kind as usize;
        let p = (c.kind() != Command::QUAD).then(|| page(c.tile.atlas));
        let sample = |u: f32, v: f32| -> [f32; 4] {
            let p = p.unwrap();
            let (x, y) = (u.floor() as usize, v.floor() as usize);
            let side = p.size() as usize;
            let lvl = p.level(0);
            match p.class() {
                Class::Image => {
                    let o = (y * side + x) * 4;
                    [0, 1, 2, 3].map(|i| lvl[o + i] as f32 / 255.0)
                }
                _ => [lvl[y * side + x] as f32 / 255.0, 0.0, 0.0, 0.0],
            }
        };
        let cl = c.clip;
        for py in cl.y() as i32..(cl.y() + cl.height()) as i32 {
            for px in cl.x() as i32..(cl.x() + cl.width()) as i32 {
                let r = c.rect;
                // Outside the rect GLES rasterises nothing; the clear stays.
                let inside = (px as f32) + 0.5 > r.x()
                    && (px as f32) + 0.5 < r.right()
                    && (py as f32) + 0.5 > r.y()
                    && (py as f32) + 0.5 < r.bottom();
                let want = if inside {
                    shade(c, px, py, &sample)
                } else {
                    [0, 0, 0, 0]
                };
                let o = ((py as u32 * SIDE + px as u32) * 4) as usize;
                for ch in 0..3 {
                    let e = got[o + ch].abs_diff(want[ch]);
                    hist[k][e as usize] += 1;
                    if e > worst[k] {
                        worst[k] = e;
                        examples.push(format!(
                            "{kind:?} px ({px},{py}) ch{ch} gles {} shade {} cmd {:?}",
                            got[o + ch],
                            want[ch],
                            c
                        ));
                    }
                }
            }
        }
    }
    for (k, name) in ["Fill", "Sprite", "Image", "Box"].iter().enumerate() {
        let nz: Vec<String> = hist[k]
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .map(|(e, n)| format!("{e}:{n}"))
            .collect();
        println!("SHADE {name}: max {} hist {}", worst[k], nz.join(" "));
    }
    for e in examples.iter().rev().take(8) {
        println!("FINDING: {e}");
    }
    assert!(
        worst.iter().all(|&w| w <= 2),
        "shade differs from GLES by more than 2: {worst:?}"
    );
}
