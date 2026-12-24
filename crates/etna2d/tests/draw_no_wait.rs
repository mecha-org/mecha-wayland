//! Device test (Comet): `draw` hands the frame to the 2D core and returns, as GLES does;
//! whoever touches the target next (`read`, the compositor) waits on its implicit fence.
use std::time::Instant;

use geometry::{Color, Corners, Insets, Rect, Size};
use render::{Command, Pass, Queue};

#[test]
fn draw_returns_before_the_2d_core_finishes() {
    let mut dev = match etna2d::Device::try_open() {
        Ok(d) => d,
        Err(e) => return eprintln!("skip: {e:?}"),
    };
    let (w, h) = (1080u32, 1240u32);
    let whole = Rect::new(0.0, 0.0, w as f32, h as f32);
    // 300 full-screen translucent fills of different colours: 300 blend ops over 1.3 Mpx,
    // hundreds of ms on the 2D core, a few ms to plan.
    let cmds: Vec<Command> = (0..300)
        .map(|i| Command {
            rect: whole,
            z: 2.0 + i as f32,
            color: Color::rgba(
                (i % 7) as f32 / 7.0,
                (i % 5) as f32 / 5.0,
                (i % 3) as f32 / 3.0,
                0.1,
            ),
            border_color: Color::TRANSPARENT,
            background: Color::TRANSPARENT,
            radii: Corners::all(0.0),
            border: Insets::all(0.0),
            tile: atlas::AtlasTile {
                atlas: atlas::AtlasId(0),
                bounds: Rect::ZERO,
            },
            flags: Command::pack(Command::QUAD, false, false, 1.0),
            clip: whole,
        })
        .collect();
    let q = Queue {
        size: Size::new(w as f32, h as f32),
        scale: 1.0,
        clear: Color::rgb(0.0, 0.0, 0.0),
        depth: 1000.0,
        scissor: vec![whole],
        copy: Vec::new(),
        opaque: Pass {
            scissor: vec![],
            commands: vec![],
        },
        translucent: Pass {
            scissor: vec![whole],
            commands: cmds,
        },
    };
    let t = dev.target(w, h, &[]);
    let t0 = Instant::now();
    dev.draw(&t, &q);
    let drawn = t0.elapsed();
    let px = dev.read(&t);
    let read = t0.elapsed() - drawn;
    println!("NOWAIT draw {drawn:?} read {read:?}");
    assert!(
        px[3] == 255 && px[..3] != [0, 0, 0],
        "the frame landed: {:?}",
        &px[..4]
    );
    assert!(
        drawn < read,
        "draw waited for the 2D core: draw {drawn:?}, read {read:?}"
    );
    dev.destroy(t);
}
