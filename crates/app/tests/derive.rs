//! `#[derive(Resource)]` and `#[derive(Signal)]`: a typed slot for a
//! plain type, the map path for a generic one. A hand impl does not
//! compile: see the `compile_fail` doc tests on `Resource` and `Signal`.

use std::marker::PhantomData;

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

#[derive(Signal)]
struct SigA;

#[derive(Signal)]
struct SigB(#[allow(dead_code)] u64);

#[derive(Signal)]
struct SigG<T>(PhantomData<T>);

#[derive(Resource, Signal)]
struct Both;

#[test]
fn derived_signals_get_distinct_stable_slots() {
    let a = SigA::__slot()
        .unwrap()
        .get_or(app::__private::next_signal_slot);
    let b = SigB::__slot()
        .unwrap()
        .get_or(app::__private::next_signal_slot);
    assert_ne!(a, b);
    assert_eq!(
        a,
        SigA::__slot()
            .unwrap()
            .get_or(app::__private::next_signal_slot)
    );
}

#[test]
fn a_generic_signal_derive_takes_the_map_path() {
    assert!(<SigG<u8> as Signal>::__slot().is_none());
}

#[test]
fn a_type_both_resource_and_signal_has_two_cells() {
    let r = <Both as Resource>::__slot().unwrap() as *const _ as usize;
    let s = <Both as Signal>::__slot().unwrap() as *const _ as usize;
    assert_ne!(r, s);
}
