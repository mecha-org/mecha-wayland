//! Device probe (Comet): how the GC520L expands an A8 source, which blend-register recipe
//! tints it bit-exactly like GLES's sprite shader, and what a glyph blit costs.
//!
//! GLES reference (translucent sprite, and opaque sprite on its background `D`):
//! `out = round(255 * c_pm * m/255 + D * (1 - c.a * m/255))` per channel, `c_pm` the
//! premultiplied tint, `m` the coverage byte.
use std::{sync::Arc, time::Instant};

use etna2d::hw::{
    cmd::{Blend, BlendRegs, CmdBuf, Rect, SurfDesc, Tiling},
    device::{Bo, Device, PREP_READ, PREP_WRITE, find_2d_device},
    regs::*,
};

const W: u32 = 256;

struct Surf {
    bo: Arc<Bo>,
    w: u32,
    h: u32,
    bpp: u32,
    format: u32,
}

impl Surf {
    fn new(dev: &Device, w: u32, h: u32, bpp: u32, format: u32) -> Surf {
        let stride = (w * bpp).next_multiple_of(64);
        let bo = Arc::new(Bo::new(dev, stride * h).expect("bo"));
        Surf {
            bo,
            w,
            h,
            bpp,
            format,
        }
    }
    fn stride(&self) -> u32 {
        (self.w * self.bpp).next_multiple_of(64)
    }
    fn desc(&self, c: &mut CmdBuf) -> SurfDesc {
        SurfDesc {
            bo: c.add_bo(&self.bo),
            offset: 0,
            stride: self.stride(),
            width: self.w,
            height: self.h,
            format: self.format,
            tiling: Tiling::Linear,
            has_alpha: true,
            u: None,
            v: None,
        }
    }
    fn write(&self, f: impl FnOnce(&mut [u8])) {
        self.bo.cpu_prep(PREP_WRITE).unwrap();
        let s = unsafe { std::slice::from_raw_parts_mut(self.bo.map(), self.bo.size() as usize) };
        f(s);
        self.bo.cpu_fini();
    }
    fn read(&self) -> Vec<u8> {
        self.bo.cpu_prep(PREP_READ).unwrap();
        let s =
            unsafe { std::slice::from_raw_parts(self.bo.map(), self.bo.size() as usize) }.to_vec();
        self.bo.cpu_fini();
        s
    }
    /// ARGB8888 pixel (x, y) as [a, r, g, b].
    fn argb(buf: &[u8], stride: u32, x: u32, y: u32) -> [u8; 4] {
        let o = (y * stride + x * 4) as usize;
        [buf[o + 3], buf[o + 2], buf[o + 1], buf[o]]
    }
}

fn argb_u32(a: u8, r: u8, g: u8, b: u8) -> u32 {
    (a as u32) << 24 | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

/// Expected output channel, GLES rounding.
fn expect(c_pm: f32, ca: f32, m: u8, d: u8) -> u8 {
    let a = ca * m as f32 / 255.0;
    (255.0 * c_pm * (m as f32 / 255.0) + d as f32 * (1.0 - a))
        .round()
        .clamp(0.0, 255.0) as u8
}

type Recipe = (&'static str, fn([f32; 4]) -> BlendRegs);

fn pm(c: [f32; 4]) -> u32 {
    let q = |v: f32| (v * 255.0).round() as u8;
    argb_u32(q(c[3]), q(c[0] * c[3]), q(c[1] * c[3]), q(c[2] * c[3]))
}
fn straight(c: [f32; 4]) -> u32 {
    let q = |v: f32| (v * 255.0).round() as u8;
    argb_u32(q(c[3]), q(c[0]), q(c[1]), q(c[2]))
}

const OVER: u32 = VIVS_DE_ALPHA_MODES_SRC_BLENDING_MODE(DE_BLENDMODE_ONE)
    | VIVS_DE_ALPHA_MODES_DST_BLENDING_MODE(DE_BLENDMODE_INVERSED);
const OVER_NORMAL: u32 = VIVS_DE_ALPHA_MODES_SRC_BLENDING_MODE(DE_BLENDMODE_NORMAL)
    | VIVS_DE_ALPHA_MODES_DST_BLENDING_MODE(DE_BLENDMODE_INVERSED);
const ON: u32 = VIVS_DE_ALPHA_CONTROL_ENABLE_ON;

fn recipes() -> Vec<Recipe> {
    vec![
        ("pm global, scaled, srcPM+globalCOLOR", |c| BlendRegs {
            control: ON,
            global: pm(c),
            modes: VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_SCALED | OVER,
            multiply: VIVS_DE_COLOR_MULTIPLY_MODES_SRC_PREMULTIPLY_ENABLE
                | VIVS_DE_COLOR_MULTIPLY_MODES_SRC_GLOBAL_PREMULTIPLY_COLOR,
        }),
        ("pm global, scaled, globalCOLOR", |c| BlendRegs {
            control: ON,
            global: pm(c),
            modes: VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_SCALED | OVER,
            multiply: VIVS_DE_COLOR_MULTIPLY_MODES_SRC_GLOBAL_PREMULTIPLY_COLOR,
        }),
        ("straight global, scaled, srcPM+globalCOLOR", |c| {
            BlendRegs {
                control: ON,
                global: straight(c),
                modes: VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_SCALED | OVER,
                multiply: VIVS_DE_COLOR_MULTIPLY_MODES_SRC_PREMULTIPLY_ENABLE
                    | VIVS_DE_COLOR_MULTIPLY_MODES_SRC_GLOBAL_PREMULTIPLY_COLOR,
            }
        }),
        ("straight global, scaled, globalCOLOR, src NORMAL", |c| {
            BlendRegs {
                control: ON,
                global: straight(c),
                modes: VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_SCALED | OVER_NORMAL,
                multiply: VIVS_DE_COLOR_MULTIPLY_MODES_SRC_GLOBAL_PREMULTIPLY_COLOR,
            }
        }),
        ("pm global, scaled, srcPM only", |c| BlendRegs {
            control: ON,
            global: pm(c),
            modes: VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_SCALED | OVER,
            multiply: VIVS_DE_COLOR_MULTIPLY_MODES_SRC_PREMULTIPLY_ENABLE,
        }),
        ("pm global, scaled, srcPM+globalALPHA", |c| BlendRegs {
            control: ON,
            global: pm(c),
            modes: VIVS_DE_ALPHA_MODES_GLOBAL_SRC_ALPHA_MODE_SCALED | OVER,
            multiply: VIVS_DE_COLOR_MULTIPLY_MODES_SRC_PREMULTIPLY_ENABLE
                | VIVS_DE_COLOR_MULTIPLY_MODES_SRC_GLOBAL_PREMULTIPLY_ALPHA,
        }),
    ]
}

fn clear(c: &mut CmdBuf, d: &Surf, argb: u32) {
    let dd = d.desc(c);
    c.clear(&dd, argb, &[Rect::new(0, 0, d.w as i32, d.h as i32)]);
}

fn main() {
    let core = find_2d_device().expect("probe").expect("no 2D core");
    println!(
        "2D core {:#x} rev {:#x} at {}",
        core.model,
        core.revision,
        core.path.display()
    );
    let mut dev = Device::new(core.fd).expect("device");

    // A8 ramp: row 0 is m = x.
    let a8 = Surf::new(&dev, W, 1, 1, DE_FORMAT_A8);
    a8.write(|s| (0..W as usize).for_each(|x| s[x] = x as u8));
    let dst = Surf::new(&dev, W, 1, 4, DE_FORMAT_A8R8G8B8);

    // 1. Expansion: a plain copy of A8 into ARGB.
    let mut c = CmdBuf::default();
    clear(&mut c, &dst, 0x0000_0000);
    let (dd, sd) = (dst.desc(&mut c), a8.desc(&mut c));
    let r = Rect::new(0, 0, W as i32, 1);
    c.blit(&dd, &sd, Blend::Copy, &[(r, r)]);
    dev.submit_wait(&c).expect("submit");
    let out = dst.read();
    for m in [0u32, 1, 64, 128, 254, 255] {
        println!(
            "EXPAND m={m:3} -> argb {:?}",
            Surf::argb(&out, dst.stride(), m, 0)
        );
    }

    // 2. Recipes against the GLES formula.
    let tints: [[f32; 4]; 4] = [
        [1.0, 1.0, 1.0, 1.0],
        [0.2, 0.4, 0.6, 1.0],
        [1.0, 0.0, 0.0, 0.5],
        [0.9, 0.85, 0.1, 0.8],
    ];
    let dsts: [[u8; 3]; 3] = [[0, 0, 0], [255, 255, 255], [26, 51, 77]];
    let mut best: Option<(usize, u32)> = None;
    for (ri, (name, regs)) in recipes().iter().enumerate() {
        let mut worst = 0u32;
        let mut hist = [0u32; 256];
        for t in tints {
            for d in dsts {
                let mut c = CmdBuf::default();
                clear(&mut c, &dst, argb_u32(255, d[0], d[1], d[2]));
                let (dd, sd) = (dst.desc(&mut c), a8.desc(&mut c));
                c.blit_with(&dd, &sd, regs(t), &[(r, r)]);
                if let Err(e) = dev.submit_wait(&c) {
                    println!("RECIPE {name}: submit failed {e}");
                    worst = 999;
                    continue;
                }
                let out = dst.read();
                for m in 0..=255u8 {
                    let got = Surf::argb(&out, dst.stride(), m as u32, 0);
                    for ch in 0..3 {
                        let want = expect(t[ch] * t[3], t[3], m, d[ch]);
                        let e = (got[ch + 1] as i32 - want as i32).unsigned_abs();
                        hist[e.min(255) as usize] += 1;
                        worst = worst.max(e);
                    }
                }
            }
        }
        let nz: Vec<String> = hist
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .map(|(e, n)| format!("{e}:{n}"))
            .collect();
        println!(
            "RECIPE {ri} [{name}]: max err {worst}, hist {}",
            nz.join(" ")
        );
        if best.is_none_or(|(_, w)| worst < w) {
            best = Some((ri, worst));
        }
    }
    // Detail: got vs want across m for chosen recipes and cases.
    if std::env::var_os("DETAIL").is_some() {
        for ri in [4usize] {
            let (name, regs) = recipes()[ri];
            for (t, d) in [
                ([1.0f32, 1.0, 1.0, 1.0], [0u8, 0, 0]),
                ([0.2, 0.4, 0.6, 1.0], [0, 0, 0]),
                ([1.0, 1.0, 1.0, 1.0], [26, 51, 77]),
                ([1.0, 0.0, 0.0, 0.5], [0, 0, 0]),
            ] {
                let mut c = CmdBuf::default();
                clear(&mut c, &dst, argb_u32(255, d[0], d[1], d[2]));
                let (dd, sd) = (dst.desc(&mut c), a8.desc(&mut c));
                c.blit_with(&dd, &sd, regs(t), &[(r, r)]);
                dev.submit_wait(&c).unwrap();
                let out = dst.read();
                let row: Vec<String> = (0..=255u32)
                    .step_by(17)
                    .map(|m| {
                        let g = Surf::argb(&out, dst.stride(), m, 0);
                        let w: Vec<u8> = (0..3)
                            .map(|ch| expect(t[ch] * t[3], t[3], m as u8, d[ch]))
                            .collect();
                        format!("m{m}:{:?}/{:?}", g, w)
                    })
                    .collect();
                println!(
                    "DETAIL r{ri} [{name}] tint {t:?} dst {d:?}:\n   {}",
                    row.join("\n   ")
                );
            }
        }
    }
    let (bi, bw) = best.unwrap();
    println!("BEST recipe {bi} max err {bw}");
    if bw > 0 {
        let (name, regs) = recipes()[bi];
        println!("FINDING: no recipe is bit-exact; best [{name}] errors by (tint, dst, m):");
        for t in tints {
            for d in dsts {
                let mut c = CmdBuf::default();
                clear(&mut c, &dst, argb_u32(255, d[0], d[1], d[2]));
                let (dd, sd) = (dst.desc(&mut c), a8.desc(&mut c));
                c.blit_with(&dd, &sd, regs(t), &[(r, r)]);
                dev.submit_wait(&c).unwrap();
                let out = dst.read();
                let bad: Vec<String> = (0..=255u8)
                    .filter_map(|m| {
                        let got = Surf::argb(&out, dst.stride(), m as u32, 0);
                        let want: Vec<u8> = (0..3)
                            .map(|ch| expect(t[ch] * t[3], t[3], m, d[ch]))
                            .collect();
                        (got[1..] != want[..]).then(|| format!("m{m}:{:?}/{:?}", &got[1..], want))
                    })
                    .take(6)
                    .collect();
                if !bad.is_empty() {
                    println!("  tint {t:?} dst {d:?}: {}", bad.join(" "));
                }
            }
        }
    }

    // 3. Cost: N 10x14 glyph blits from a 1024² A8 page onto a 1080x1240 target.
    let page = Surf::new(&dev, 1024, 1024, 1, DE_FORMAT_A8);
    page.write(|s| {
        s.iter_mut()
            .enumerate()
            .for_each(|(i, v)| *v = (i * 7) as u8)
    });
    let fb = Surf::new(&dev, 1080, 1240, 4, DE_FORMAT_A8R8G8B8);
    let regs = recipes()[bi].1([0.1, 0.1, 0.1, 1.0]);
    for n in [1usize, 100, 500, 1000] {
        let pairs: Vec<(Rect, Rect)> = (0..n)
            .map(|k| {
                let k = k as i32;
                (
                    Rect::new((k % 100) * 10, (k / 100) * 14, 10, 14),
                    Rect::new((k % 100) * 10 + 20, (k / 100) * 16 + 30, 10, 14),
                )
            })
            .collect();
        for (mode, batched) in [("per-op", false), ("batched", true)] {
            let mut times = Vec::new();
            let mut words = 0;
            for _ in 0..15 {
                let mut c = CmdBuf::default();
                let (dd, sd) = (fb.desc(&mut c), page.desc(&mut c));
                if batched {
                    c.blit_with(&dd, &sd, regs, &pairs);
                } else {
                    for p in &pairs {
                        c.blit_with(&dd, &sd, regs, std::slice::from_ref(p));
                    }
                }
                words = c.words.len();
                let t0 = Instant::now();
                dev.submit_wait(&c).unwrap();
                times.push(t0.elapsed().as_secs_f64() * 1e6);
            }
            times.sort_by(f64::total_cmp);
            let med = times[times.len() / 2];
            println!(
                "COST n={n:4} {mode:8}: median {med:8.1} us total, {:6.2} us/glyph, {:5.1} words/glyph",
                med / n as f64,
                words as f64 / n as f64
            );
        }
    }
}
