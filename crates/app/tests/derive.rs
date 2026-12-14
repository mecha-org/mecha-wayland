//! `#[derive(Resource)]`: a typed slot for a plain type, the map path for
//! a generic one or a hand impl.

use app::prelude::*;

#[derive(Resource)]
struct A;

#[derive(Resource)]
struct B(#[allow(dead_code)] u32);

#[derive(Resource)]
struct G<T: 'static>(#[allow(dead_code)] T);

struct H;
impl Resource for H {}

#[test]
fn derived_types_get_distinct_stable_slots() {
    let a = A::__slot().unwrap().get();
    let b = B::__slot().unwrap().get();
    assert_ne!(a, b);
    assert_eq!(A::__slot().unwrap().get(), a);
    assert_eq!(B::__slot().unwrap().get(), b);
}

#[test]
fn a_generic_derive_takes_the_map_path() {
    assert!(G::<u8>::__slot().is_none());
}

#[test]
fn a_hand_impl_takes_the_map_path() {
    assert!(H::__slot().is_none());
}
