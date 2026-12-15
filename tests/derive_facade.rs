//! `#[derive(Resource)]` named through the facade's prelude compiles and
//! gives a plain type a slot. This package also depends on `app`
//! directly, so the derive expands to `::app` here, not to the facade's
//! hidden `__app` re-export; that path is for crates that depend on the
//! facade alone.

use mecha_wayland::prelude::*;

#[derive(mecha_wayland::prelude::Resource)]
struct Frame;

#[test]
fn the_facade_derive_has_a_slot() {
    assert!(Frame::__slot().is_some());
}
