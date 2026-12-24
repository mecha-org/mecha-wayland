//! Device test (Comet): a target is a linear dmabuf BO the 2D core writes and the CPU reads.
use etna2d::hw::{
    cmd::{CmdBuf, Rect},
    device::{Device, find_2d_device},
};
use etna2d::target::{ARGB8888, Target, XRGB8888};

fn device() -> Option<Device> {
    let core = find_2d_device().ok().flatten();
    if core.is_none() {
        eprintln!("skip: no 2D core");
    }
    core.map(|c| Device::new(c.fd).unwrap())
}

#[test]
fn target_roundtrip() {
    let Some(mut dev) = device() else { return };
    let t = Target::new(&dev, 64, 32, false).unwrap();
    assert_eq!(
        (t.width(), t.height(), t.fourcc(), t.modifier()),
        (64, 32, XRGB8888, 0)
    );
    let planes: Vec<_> = t.planes().collect();
    assert_eq!(planes.len(), 1);
    assert_eq!(planes[0].offset, 0);
    assert!(planes[0].stride >= 64 * 4 && planes[0].stride % 64 == 0);
    let mut c = CmdBuf::default();
    let d = t.desc(&mut c);
    c.clear(&d, 0x0033_6699, &[Rect::new(0, 0, 64, 32)]);
    dev.submit_wait(&c).unwrap();
    let rgba = t.read();
    assert_eq!(rgba.len(), 64 * 32 * 4);
    assert_eq!(
        &rgba[..4],
        &[0x33, 0x66, 0x99, 0xff],
        "XRGB reads back opaque"
    );
    assert_eq!(&rgba[rgba.len() - 4..], &[0x33, 0x66, 0x99, 0xff]);
    assert_eq!(
        &t.first_row()[..4],
        &[0x99, 0x66, 0x33, 0x00],
        "B G R X as stored"
    );

    let a = Target::new(&dev, 8, 8, true).unwrap();
    assert_eq!(a.fourcc(), ARGB8888);
    let mut c = CmdBuf::default();
    let d = a.desc(&mut c);
    c.clear(&d, 0x8040_2010, &[Rect::new(0, 0, 8, 8)]);
    dev.submit_wait(&c).unwrap();
    assert_eq!(&a.read()[..4], &[0x40, 0x20, 0x10, 0x80]);
}
