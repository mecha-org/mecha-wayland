//! `#[derive(Resource)]` through the facade reaches `app` by its hidden
//! re-export.

use mecha_wayland::prelude::*;

#[derive(mecha_wayland::prelude::Resource)]
struct Frame;

#[test]
fn the_facade_derive_has_a_slot() {
    assert!(Frame::__slot().is_some());
}
