//! `#[derive(Resource)]`: a typed slot for a plain type, the map path for
//! a generic one. A hand impl does not compile: see the `compile_fail`
//! doc test on `Resource`.

use app::prelude::*;

#[derive(Resource)]
struct A;

#[derive(Resource)]
struct B(#[allow(dead_code)] u32);

#[derive(Resource)]
struct G<T>(#[allow(dead_code)] T);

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
