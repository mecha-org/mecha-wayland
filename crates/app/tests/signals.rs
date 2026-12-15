//! Systems and signals at the `App` level: when a registration takes
//! effect relative to sends and flushes, and duplicates.

use std::cell::RefCell;
use std::marker::PhantomData;

use app::prelude::*;

// Systems cannot capture, so every test logs through a thread-local.
// Each test runs on its own thread, so logs never mix.
thread_local! {
    static LOG: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
}

fn log(s: &'static str) {
    LOG.with(|l| l.borrow_mut().push(s));
}

fn take_log() -> Vec<&'static str> {
    LOG.with(|l| std::mem::take(&mut *l.borrow_mut()))
}

#[derive(Signal)]
struct Ping;

#[derive(Signal)]
struct Gen<T>(PhantomData<T>);

fn a(_: &mut App, _: &Ping) {
    log("a");
}

fn b(_: &mut App, _: &Ping) {
    log("b");
}

fn a_registers_b(app: &mut App, _: &Ping) {
    log("a");
    app.system(b);
}

fn gen_u8(_: &mut App, _: &Gen<u8>) {
    log("gen");
}

#[test]
fn late_registration_runs_for_a_queued_signal() {
    let mut app = App::new();
    app.system(a);
    app.signal(Ping);
    app.system(b);
    app.flush();
    assert_eq!(take_log(), ["a", "b"]);
}

#[test]
fn a_system_registered_mid_pass_runs_in_that_pass() {
    let mut app = App::new();
    app.system(a_registers_b);
    app.signal(Ping);
    app.flush();
    assert_eq!(take_log(), ["a", "b"]);
}

#[test]
fn the_same_fn_twice_runs_twice() {
    let mut app = App::new();
    app.system(a).system(a);
    app.signal(Ping);
    app.flush();
    assert_eq!(take_log(), ["a", "a"]);
}

#[test]
fn a_generic_signal_unheard_at_send_is_dropped() {
    let mut app = App::new();
    app.signal(Gen::<u8>(PhantomData));
    app.system(gen_u8);
    app.flush();
    assert!(take_log().is_empty());
}
