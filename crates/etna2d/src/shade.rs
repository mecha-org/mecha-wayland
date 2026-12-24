//! The GLES fragment shader of `crates/gles/src/program.rs` (upstream/dev 354886c), on the
//! CPU: what GLES writes for one pixel of one command. Baked tiles are filled from this, so a
//! pixel the 2D core cannot draw still comes out as GLES draws it.

use render::Command;

/// One texel of the command's atlas page at `(u, v)` in page pixels, RGBA in `0..=1`
/// (premultiplied for image pages, coverage in `.0[0]` for mono pages).
pub type Sample<'a> = &'a dyn Fn(f32, f32) -> [f32; 4];

/// Which branch of the fragment shader a command takes (`gles::program::Shader`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Fill,
    Sprite,
    Image,
    Box,
}

impl Kind {
    pub fn of(c: &Command) -> Kind {
        match c.kind() {
            Command::SPRITE => Kind::Sprite,
            Command::IMAGE => Kind::Image,
            _ => {
                let r = c.radii;
                let b = c.border;
                let square = r.top_left == 0.0
                    && r.top_right == 0.0
                    && r.bottom_right == 0.0
                    && r.bottom_left == 0.0;
                let borderless = b.top == 0.0 && b.right == 0.0 && b.bottom == 0.0 && b.left == 0.0;
                if square && borderless {
                    Kind::Fill
                } else {
                    Kind::Box
                }
            }
        }
    }
}

/// The premultiplied RGBA8 GLES writes at pixel `(px, py)` (its top-left corner; the
/// shader samples the centre) for `c`, in `c`'s own pass: opaque if `c.is_opaque()`.
/// Unorm conversion rounds to nearest. Clipping is not applied here.
pub fn shade(c: &Command, px: i32, py: i32, sample: Sample<'_>) -> [u8; 4] {
    let (rx, ry, rw, rh) = (c.rect.x(), c.rect.y(), c.rect.width(), c.rect.height());
    // v_rel: integer subtraction, then the pixel centre.
    let rel = [(px - rx as i32) as f32 + 0.5, (py - ry as i32) as f32 + 0.5];
    let half = [rw * 0.5, rh * 0.5];
    let local = [rel[0] - half[0], rel[1] - half[1]];
    let t = c.tile.bounds;
    let uv = [
        t.x() + rel[0] / rw * t.width(),
        t.y() + rel[1] / rh * t.height(),
    ];
    let color = [c.color.r, c.color.g, c.color.b, c.color.a];
    let (rgba, coverage) = match Kind::of(c) {
        Kind::Fill => (color, square_coverage(local, half)),
        Kind::Box => {
            let r = corner_radius(c, local);
            let coverage = 1.0 - smoothstep(-0.5, 0.5, sd_box(local, half, r));
            let b = c.border;
            let inner_half = [
                half[0] - (b.right + b.left) * 0.5,
                half[1] - (b.top + b.bottom) * 0.5,
            ];
            let inner_center = [(b.left - b.right) * 0.5, (b.top - b.bottom) * 0.5];
            let pi = [local[0] - inner_center[0], local[1] - inner_center[1]];
            let sides = [
                if pi[0] < 0.0 { b.left } else { b.right },
                if pi[1] < 0.0 { b.top } else { b.bottom },
            ];
            let ri = (r - sides[0].max(sides[1])).max(0.0);
            let in_border = smoothstep(-0.5, 0.5, sd_box(pi, inner_half, ri));
            let bc = [
                c.border_color.r,
                c.border_color.g,
                c.border_color.b,
                c.border_color.a,
            ];
            (
                std::array::from_fn(|i| mix(color[i], bc[i], in_border)),
                coverage,
            )
        }
        Kind::Sprite => {
            let m = sample(uv[0], uv[1])[0];
            (
                [color[0], color[1], color[2], color[3] * m],
                square_coverage(local, half),
            )
        }
        Kind::Image => {
            let r = corner_radius(c, local);
            let coverage = 1.0 - smoothstep(-0.5, 0.5, sd_box(local, half, r));
            let tx = sample(uv[0], uv[1]);
            let mut rgb = if tx[3] > 0.0 {
                [tx[0] / tx[3], tx[1] / tx[3], tx[2] / tx[3]]
            } else {
                [0.0; 3]
            };
            if c.is_grayscale() {
                let g = rgb[0] * 0.2126 + rgb[1] * 0.7152 + rgb[2] * 0.0722;
                rgb = [g; 3];
            }
            let opacity = c.opacity();
            (
                [
                    rgb[0] * color[0],
                    rgb[1] * color[1],
                    rgb[2] * color[2],
                    tx[3] * color[3] * opacity,
                ],
                coverage,
            )
        }
    };
    let a = rgba[3] * coverage;
    let out = if c.is_opaque() {
        let bg = c.background;
        let bgp = [bg.r * bg.a, bg.g * bg.a, bg.b * bg.a];
        [
            mix(bgp[0], rgba[0], a),
            mix(bgp[1], rgba[1], a),
            mix(bgp[2], rgba[2], a),
            mix(bg.a, 1.0, a),
        ]
    } else {
        [rgba[0] * a, rgba[1] * a, rgba[2] * a, a]
    };
    out.map(unorm8)
}

/// Float to unorm8, round to nearest, as the GPU's framebuffer conversion.
pub fn unorm8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn mix(x: f32, y: f32, a: f32) -> f32 {
    x * (1.0 - a) + y * a
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn sd_box(p: [f32; 2], half: [f32; 2], r: f32) -> f32 {
    let q = [p[0].abs() - half[0] + r, p[1].abs() - half[1] + r];
    let outside = (q[0].max(0.0).powi(2) + q[1].max(0.0).powi(2)).sqrt();
    outside + q[0].max(q[1]).min(0.0) - r
}

fn corner_radius(c: &Command, p: [f32; 2]) -> f32 {
    let r = c.radii;
    if p[0] < 0.0 {
        if p[1] < 0.0 {
            r.top_left
        } else {
            r.bottom_left
        }
    } else if p[1] < 0.0 {
        r.top_right
    } else {
        r.bottom_right
    }
}

fn square_coverage(local: [f32; 2], half: [f32; 2]) -> f32 {
    1.0 - smoothstep(-0.5, 0.5, sd_box(local, half, 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas::{AtlasId, AtlasTile};
    use geometry::{Color, Corners, Insets, Rect};

    fn cmd(kind: u32, rect: Rect, color: Color) -> Command {
        Command {
            rect,
            z: 0.0,
            color,
            border_color: color,
            background: Color::TRANSPARENT,
            radii: Corners::all(0.0),
            border: Insets::all(0.0),
            tile: AtlasTile {
                atlas: AtlasId(0),
                bounds: Rect::ZERO,
            },
            flags: Command::pack(kind, false, false, 1.0),
            clip: Rect::new(-1e4, -1e4, 2e4, 2e4),
        }
    }
    fn none(_: f32, _: f32) -> [f32; 4] {
        [0.0; 4]
    }

    #[test]
    fn fill_interior_is_color() {
        let c = cmd(
            Command::QUAD,
            Rect::new(10.0, 10.0, 20.0, 20.0),
            Color::rgba(0.2, 0.4, 0.6, 1.0),
        );
        assert_eq!(shade(&c, 15, 15, &none), [51, 102, 153, 255]);
    }

    #[test]
    fn fill_fractional_edge_is_half_covered() {
        let c = cmd(
            Command::QUAD,
            Rect::new(0.0, 0.0, 20.5, 10.0),
            Color::rgba(1.0, 1.0, 1.0, 1.0),
        );
        // centre 20.5 lies exactly on the edge: sd 0, coverage 0.5
        assert_eq!(shade(&c, 20, 5, &none), [128, 128, 128, 128]);
        assert_eq!(shade(&c, 19, 5, &none), [255, 255, 255, 255]);
    }

    #[test]
    fn box_corner_pixel_matches_hand_value() {
        let mut c = cmd(
            Command::QUAD,
            Rect::new(0.0, 0.0, 20.0, 20.0),
            Color::rgba(1.0, 1.0, 1.0, 1.0),
        );
        c.radii = Corners::all(8.0);
        assert_eq!(shade(&c, 0, 0, &none), [0, 0, 0, 0]);
        // local (-7.5,-7.5): q 5.5, sd 7.778-8 = -0.222, smoothstep 0.18888 -> coverage 0.81112
        assert_eq!(shade(&c, 2, 2, &none), [207, 207, 207, 207]);
        assert_eq!(shade(&c, 10, 10, &none), [255, 255, 255, 255]);
    }

    #[test]
    fn border_mixes_colors() {
        let mut c = cmd(
            Command::QUAD,
            Rect::new(0.0, 0.0, 20.0, 20.0),
            Color::rgba(1.0, 0.0, 0.0, 1.0),
        );
        c.border = Insets::all(2.0);
        c.border_color = Color::rgba(0.0, 0.0, 1.0, 1.0);
        assert_eq!(shade(&c, 0, 10, &none), [0, 0, 255, 255]);
        assert_eq!(shade(&c, 1, 10, &none), [0, 0, 255, 255]);
        assert_eq!(shade(&c, 2, 10, &none), [255, 0, 0, 255]);
        assert_eq!(shade(&c, 10, 10, &none), [255, 0, 0, 255]);
    }

    #[test]
    fn opaque_composites_on_background() {
        let mut c = cmd(
            Command::QUAD,
            Rect::new(0.0, 0.0, 20.5, 10.0),
            Color::rgba(1.0, 1.0, 1.0, 1.0),
        );
        c.flags = Command::pack(Command::QUAD, true, false, 1.0);
        c.background = Color::rgba(0.0, 0.0, 0.0, 1.0);
        assert_eq!(shade(&c, 20, 5, &none), [128, 128, 128, 255]);
        c.background = Color::TRANSPARENT;
        assert_eq!(shade(&c, 20, 5, &none), [128, 128, 128, 128]);
    }

    #[test]
    fn sprite_tints_coverage() {
        let mut c = cmd(
            Command::SPRITE,
            Rect::new(0.0, 0.0, 4.0, 4.0),
            Color::rgba(1.0, 0.0, 0.0, 1.0),
        );
        c.tile.bounds = Rect::new(100.0, 200.0, 4.0, 4.0);
        let seen = std::cell::Cell::new((0.0, 0.0));
        let s = |u: f32, v: f32| {
            seen.set((u, v));
            [0.5, 0.0, 0.0, 0.0]
        };
        assert_eq!(shade(&c, 1, 2, &s), [128, 0, 0, 128]);
        assert_eq!(seen.get(), (101.5, 202.5), "samples the texel centre 1:1");
    }

    #[test]
    fn image_unpremultiplies_and_grays() {
        let mut c = cmd(
            Command::IMAGE,
            Rect::new(0.0, 0.0, 4.0, 4.0),
            Color::rgba(1.0, 1.0, 1.0, 1.0),
        );
        c.flags = Command::pack(Command::IMAGE, false, true, 1.0);
        let s = |_: f32, _: f32| [0.25, 0.25, 0.25, 0.5];
        assert_eq!(shade(&c, 1, 1, &s), [64, 64, 64, 128]);
        c.flags = Command::pack(Command::IMAGE, false, false, 0.5);
        // opacity 0.5 -> 128/255; a = 0.5 * 128/255
        let a = 0.5f32 * (128.0 / 255.0);
        let v = (0.5 * a * 255.0f32).round() as u8;
        let w = (a * 255.0f32).round() as u8;
        assert_eq!(shade(&c, 1, 1, &s), [v, v, v, w]);
    }
}
