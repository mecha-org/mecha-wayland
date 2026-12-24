//! Device test (Comet): atlas pages land in BOs as the 2D core reads them.
use atlas::{Atlas, Bitmap, Class, Format};
use etna2d::hw::device::{Device, PREP_READ, find_2d_device};
use etna2d::pages::Pages;

#[test]
fn pages_upload_mono_and_swizzled_image() {
    let Some(core) = find_2d_device().ok().flatten() else {
        return eprintln!("skip: no 2D core");
    };
    let dev = Device::new(core.fd).unwrap();
    let mut atlas = Atlas::new();
    let icon = atlas
        .insert(
            Class::Icon,
            &Bitmap {
                width: 3,
                height: 2,
                format: Format::R8,
                pixels: vec![10, 20, 30, 40, 50, 60],
            },
        )
        .unwrap();
    let img = atlas
        .insert(
            Class::Image,
            &Bitmap {
                width: 1,
                height: 1,
                format: Format::Rgba8,
                pixels: vec![200, 100, 50, 255],
            },
        )
        .unwrap();
    let mut pages = Pages::new();
    let changed = pages.upload(&dev, &atlas).unwrap();
    assert!(pages.calls() > 0);
    let icon_page = atlas.sprite(icon).tile.atlas;
    let img_page = atlas.sprite(img).tile.atlas;
    assert!(
        changed.contains(&icon_page) && changed.contains(&img_page),
        "new pages are changed: {changed:?}"
    );
    assert_eq!(
        pages.upload(&dev, &atlas).unwrap(),
        Vec::new(),
        "nothing new, nothing changed"
    );

    fn read(pages: &Pages, id: atlas::AtlasId, x: u32, y: u32, n: usize) -> Vec<u8> {
        let p = pages.get(id).unwrap();
        p.bo.cpu_prep(PREP_READ).unwrap();
        let o = (y * p.stride + x * p.bpp) as usize;
        let v = unsafe { std::slice::from_raw_parts(p.bo.map().add(o), n) }.to_vec();
        p.bo.cpu_fini();
        v
    }
    let t = atlas.sprite(icon).tile;
    let (x, y) = (t.bounds.x() as u32, t.bounds.y() as u32);
    assert_eq!(read(&pages, t.atlas, x, y, 3), vec![10, 20, 30]);
    assert_eq!(read(&pages, t.atlas, x, y + 1, 3), vec![40, 50, 60]);
    let t = atlas.sprite(img).tile;
    assert_eq!(
        read(&pages, t.atlas, t.bounds.x() as u32, t.bounds.y() as u32, 4),
        vec![50, 100, 200, 255],
        "BGRA"
    );

    // A later insert reaches the BO through the dirty cells.
    let more = atlas
        .insert(
            Class::Icon,
            &Bitmap {
                width: 1,
                height: 1,
                format: Format::R8,
                pixels: vec![77],
            },
        )
        .unwrap();
    let changed = pages.upload(&dev, &atlas).unwrap();
    let t = atlas.sprite(more).tile;
    assert_eq!(changed, vec![t.atlas], "only the page with the dirty cell");
    assert_eq!(
        read(&pages, t.atlas, t.bounds.x() as u32, t.bounds.y() as u32, 1),
        vec![77]
    );
}
