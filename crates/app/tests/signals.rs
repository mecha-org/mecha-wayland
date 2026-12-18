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

// ── one queue for every signal type ─────────────────────────────────────

#[derive(Signal)]
struct A(u32);

#[derive(Signal)]
struct B(u32);

fn on_a(_: &mut App, s: &A) {
    log(["A0", "A1", "A2", "A3"][s.0 as usize]);
}

fn on_b(_: &mut App, s: &B) {
    log(["B0", "B1", "B2", "B3"][s.0 as usize]);
}

#[test]
fn signals_of_different_types_run_in_send_order() {
    let mut app = App::new();
    app.system(on_a).system(on_b);
    app.signal(A(1));
    app.signal(B(2));
    app.signal(A(3));
    app.flush();
    assert_eq!(take_log(), ["A1", "B2", "A3"]);
}

#[derive(Signal)]
struct Count(u32);

thread_local! {
    static COUNTS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

fn count(app: &mut App, s: &Count) {
    COUNTS.with(|c| c.borrow_mut().push(s.0));
    if s.0 < 100 {
        app.signal(Count(s.0 + 1));
    }
}

#[test]
fn a_system_resending_its_own_type_runs_it_in_the_same_flush() {
    let mut app = App::new();
    app.system(count);
    app.signal(Count(0));
    app.flush();
    let runs = COUNTS.with(|c| std::mem::take(&mut *c.borrow_mut()));
    assert_eq!(runs, (0..=100).collect::<Vec<u32>>());
}

thread_local! {
    static DROPS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

#[derive(Signal)]
struct Tracked(u32);

impl Drop for Tracked {
    fn drop(&mut self) {
        DROPS.with(|d| d.borrow_mut().push(self.0));
    }
}

#[derive(Signal)]
struct Other(u32);

impl Drop for Other {
    fn drop(&mut self) {
        DROPS.with(|d| d.borrow_mut().push(self.0));
    }
}

fn on_tracked(_: &mut App, _: &Tracked) {}

fn on_other(_: &mut App, _: &Other) {}

#[test]
fn dropping_the_app_drops_queued_signals_in_send_order() {
    let mut app = App::new();
    app.system(on_tracked).system(on_other);
    app.signal(Tracked(1));
    app.signal(Other(2));
    app.signal(Tracked(3));
    assert!(DROPS.with(|d| d.borrow().is_empty()));
    drop(app);
    assert_eq!(DROPS.with(|d| d.borrow().clone()), [1, 2, 3]);
}

#[derive(Signal)]
struct NA;

#[derive(Signal)]
struct NB;

#[derive(Signal)]
struct NC;

fn na_sends_nb_and_flushes(app: &mut App, _: &NA) {
    log("A");
    app.signal(NB);
    app.flush();
}

fn nb(_: &mut App, _: &NB) {
    log("B");
}

fn nc(_: &mut App, _: &NC) {
    log("C");
}

/// `NB` is sent while `NA` runs, after `NC` was sent, so send order (rule
/// 1) runs `NC` before `NB`.
#[test]
fn a_nested_flush_inside_a_system_runs_the_rest_once() {
    let mut app = App::new();
    app.system(na_sends_nb_and_flushes).system(nb).system(nc);
    app.signal(NA);
    app.signal(NC);
    app.flush();
    assert_eq!(take_log(), ["A", "C", "B"]);
    app.flush();
    assert!(take_log().is_empty());
}

#[derive(Signal)]
struct Boom;

#[derive(Signal)]
struct Ok1;

fn boom(_: &mut App, _: &Boom) {
    panic!("boom");
}

fn ok1(_: &mut App, _: &Ok1) {
    log("ok1");
}

#[test]
fn a_panicking_system_leaves_the_app_usable() {
    let mut app = App::new();
    app.system(boom).system(ok1);
    app.signal(Boom);
    app.signal(Ok1);
    let flushed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| app.flush()));
    assert!(flushed.is_err());
    app.flush();
    assert_eq!(take_log(), ["ok1"]);
    app.flush();
    assert!(take_log().is_empty());
}
