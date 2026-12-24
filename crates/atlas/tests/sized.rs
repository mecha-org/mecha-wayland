//! Images inserted at the size they are drawn at: packed at exactly that many device pixels,
//! so every backend draws them 1:1, and resampled again from the source on a rescale.

use atlas::prelude::*;
use geometry::Size;

fn rgba(width: u32, height: u32) -> Bitmap {
    Bitmap {
        width,
        height,
        format: Format::Rgba8,
        pixels: vec![128; (width * height * 4) as usize],
    }
}

#[test]
fn an_image_is_packed_at_the_size_it_is_drawn() {
    let mut atlas = Atlas::new();
    atlas.set_scale(3.0);
    let id = atlas
        .insert_image(&rgba(400, 300), Size::new(48.0, 48.0))
        .unwrap();
    let s = atlas.sprite(id);
    assert_eq!((s.physical_width, s.physical_height), (144, 144));
    assert_eq!(s.size, Size::new(48.0, 48.0));
    assert_eq!(
        (s.tile.bounds.width(), s.tile.bounds.height()),
        (144.0, 144.0)
    );
    assert_eq!(atlas.class(s.tile.atlas), Class::Image);
}

#[test]
fn a_small_image_is_scaled_up_to_its_size() {
    let mut atlas = Atlas::new();
    atlas.set_scale(3.0);
    let id = atlas
        .insert_image(&rgba(16, 16), Size::new(48.0, 48.0))
        .unwrap();
    assert_eq!(atlas.sprite(id).physical_width, 144);
}

#[test]
fn an_image_follows_the_scale_from_its_source() {
    let mut atlas = Atlas::new();
    let id = atlas
        .insert_image(&rgba(512, 512), Size::new(48.0, 40.0))
        .unwrap();
    assert_eq!(
        (
            atlas.sprite(id).physical_width,
            atlas.sprite(id).physical_height
        ),
        (48, 40)
    );
    assert!(atlas.set_scale(3.0));
    let s = atlas.sprite(id);
    assert_eq!(
        (s.physical_width, s.physical_height),
        (144, 120),
        "resampled, not re-packed"
    );
    assert_eq!(s.size, Size::new(48.0, 40.0));
}

#[test]
fn a_giant_image_is_bounded_by_its_drawn_size() {
    // A 3000 px square would not fit a page; drawn at 48 it is 144 device pixels.
    let mut atlas = Atlas::new();
    atlas.set_scale(3.0);
    let id = atlas
        .insert_image(&rgba(3000, 3000), Size::new(48.0, 48.0))
        .unwrap();
    assert_eq!(atlas.sprite(id).physical_width, 144);
}
