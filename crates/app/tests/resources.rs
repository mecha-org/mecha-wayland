//! Resources: insert and init, single access, the write guard, the
//! `OnChanged<R>` signal, queries, and revisions.

// TODO(revisions): the OnChanged<R> section, the drain-order test and the take_resource_changed
// asserts test the resource drain and the changed bit
// -> delete them in step remove OnChanged/PostTick (revision tests cover the stamps); then
// delete this allow and fix the //! doc.
#![allow(deprecated)]

use std::cell::RefCell;

use app::prelude::*;

// ── fixtures ────────────────────────────────────────────────────────────

// Systems cannot capture, so every test logs through a thread-local.
// Each test runs on its own thread, so logs never mix.
thread_local! {
    static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn log(s: impl Into<String>) {
    LOG.with(|l| l.borrow_mut().push(s.into()));
}

fn take_log() -> Vec<String> {
    LOG.with(|l| std::mem::take(&mut *l.borrow_mut()))
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Resource)]
struct Score(u32);

/// Not `Default`: must be inserted by value.
#[derive(Debug, Clone, PartialEq, Resource)]
struct Title(String);

/// Never inserted by any test.
#[derive(Default, Debug, Resource)]
struct Never;

// ── insert, init, single access ─────────────────────────────────────────

#[test]
fn insert_returns_none_then_the_old_value() {
    let mut app = App::new();
    assert_eq!(app.insert_resource(Score(1)), None);
    assert_eq!(&*app.resource::<Score>(), &Score(1));
    assert_eq!(app.insert_resource(Score(2)), Some(Score(1)));
    assert_eq!(&*app.resource::<Score>(), &Score(2));
}

#[test]
fn a_non_default_resource_is_inserted_by_value() {
    let mut app = App::new();
    app.insert_resource(Title("hi".into()));
    assert_eq!(app.resource::<Title>().0, "hi");
}

#[test]
fn init_inserts_default_once_and_keeps_an_existing_value() {
    let mut app = App::new();
    assert!(!app.has_resource::<Score>());
    app.init_resource::<Score>();
    assert!(app.has_resource::<Score>());
    assert_eq!(&*app.resource::<Score>(), &Score(0));
    app.resource_mut::<Score>().0 = 5;
    app.init_resource::<Score>();
    assert_eq!(
        &*app.resource::<Score>(),
        &Score(5),
        "init is a no-op when present"
    );
    app.insert_resource(Score(7));
    app.init_resource::<Score>();
    assert_eq!(&*app.resource::<Score>(), &Score(7));
}

#[test]
fn init_chains_with_system() {
    fn noop(_: &mut App, _: &Tick) {}
    let mut app = App::new();
    app.init_resource::<Score>()
        .init_resource::<Other>()
        .system(noop);
    assert!(app.has_resource::<Score>());
}

#[test]
#[should_panic(expected = "not inserted")]
fn reading_an_absent_resource_panics() {
    let app = App::new();
    let _ = app.resource::<Never>();
}

#[test]
#[should_panic(expected = "not inserted")]
fn writing_an_absent_resource_panics() {
    let mut app = App::new();
    let _ = app.resource_mut::<Never>();
}

#[test]
fn the_guard_flags_on_the_first_deref_mut_only() {
    let mut app = App::new();
    app.init_resource::<Score>();
    assert!(!app.take_resource_changed::<Score>(), "init does not flag");
    {
        let guard = app.resource_mut::<Score>();
        let _ = guard.0;
    }
    assert!(
        !app.take_resource_changed::<Score>(),
        "a read does not flag"
    );
    {
        let mut guard = app.resource_mut::<Score>();
        guard.0 = 1;
        guard.0 = 2;
    }
    assert!(app.take_resource_changed::<Score>());
    assert!(!app.take_resource_changed::<Score>(), "take clears");
}

#[test]
fn insert_flags_and_a_replace_flags_again() {
    let mut app = App::new();
    app.insert_resource(Score(1));
    assert!(app.take_resource_changed::<Score>());
    app.insert_resource(Score(2));
    assert!(app.take_resource_changed::<Score>());
}

#[test]
fn set_if_neq_flags_only_on_a_difference() {
    let mut app = App::new();
    app.insert_resource(Score(1));
    app.take_resource_changed::<Score>();
    assert!(!app.resource_mut::<Score>().set_if_neq(Score(1)));
    assert!(!app.take_resource_changed::<Score>());
    assert!(app.resource_mut::<Score>().set_if_neq(Score(2)));
    assert!(app.take_resource_changed::<Score>());
    assert_eq!(&*app.resource::<Score>(), &Score(2));
}

// ── OnChanged<R> ────────────────────────────────────────────────────────

fn on_score(app: &mut App, _: &OnChanged<Score>) {
    log(format!("score {}", app.resource::<Score>().0));
}

#[test]
fn an_insert_fires_on_the_next_tick_and_an_init_does_not() {
    let mut app = App::new();
    app.system(on_score);
    app.insert_resource(Score(3));
    app.tick();
    assert_eq!(take_log(), ["score 3"]);
    app.tick();
    assert!(take_log().is_empty());

    let mut app = App::new();
    app.system(on_score);
    app.init_resource::<Score>();
    app.tick();
    assert!(take_log().is_empty());
}

#[test]
fn a_write_fires_once_per_tick_and_a_read_does_not() {
    let mut app = App::new();
    app.init_resource::<Score>().system(on_score);
    app.resource_mut::<Score>().0 = 1;
    app.resource_mut::<Score>().0 = 2;
    app.tick();
    assert_eq!(take_log(), ["score 2"], "two writes, one signal");
    let _ = app.resource::<Score>();
    app.tick();
    assert!(take_log().is_empty());
}

#[test]
fn a_replace_fires_and_installs_no_second_drain() {
    let mut app = App::new();
    app.insert_resource(Score(1));
    app.system(on_score);
    app.tick();
    take_log();
    app.insert_resource(Score(2));
    app.tick();
    assert_eq!(take_log(), ["score 2"], "one drain, one signal");
}

#[test]
fn a_write_during_tick_fires_in_the_same_tick() {
    fn bump(app: &mut App, _: &Tick) {
        app.resource_mut::<Score>().0 += 1;
    }
    let mut app = App::new();
    app.init_resource::<Score>().system(bump).system(on_score);
    app.tick();
    assert_eq!(take_log(), ["score 1"]);
    app.tick();
    assert_eq!(take_log(), ["score 2"]);
}

#[test]
fn a_signal_with_no_system_is_dropped_and_the_drain_still_clears() {
    let mut app = App::new();
    app.insert_resource(Score(1));
    app.tick();
    assert!(!app.take_resource_changed::<Score>());
}

// ── queries ─────────────────────────────────────────────────────────────

#[test]
fn a_query_holds_shared_and_exclusive_guards_together() {
    let mut app = App::new();
    app.insert_resource(Score(1));
    app.insert_resource(Title("t".into()));
    app.init_resource::<Other>();
    // Inserts flag; start clean so the query's own effect is visible.
    app.take_resource_changed::<Score>();
    app.take_resource_changed::<Title>();
    {
        let (mut other, score, mut title) =
            app.query::<(ResMut<Other>, Res<Score>, ResMut<Title>)>();
        other.0 = score.0 + 1;
        title.0.push('!');
    }
    assert_eq!(&*app.resource::<Other>(), &Other(2));
    assert_eq!(app.resource::<Title>().0, "t!");
    assert!(app.take_resource_changed::<Title>());
    assert!(
        !app.take_resource_changed::<Score>(),
        "a read through Res does not flag"
    );
}

#[test]
fn a_single_resource_element_is_a_query() {
    let mut app = App::new();
    app.insert_resource(Score(4));
    assert_eq!(*app.query::<Res<Score>>(), Score(4));
    app.query::<ResMut<Score>>().0 = 5;
    assert_eq!(&*app.resource::<Score>(), &Score(5));
}

#[test]
fn a_resource_may_repeat_when_every_occurrence_is_shared() {
    let mut app = App::new();
    app.insert_resource(Score(4));
    let (first, second) = app.query::<(Res<Score>, Res<Score>)>();
    assert_eq!(*first, *second);
}

#[test]
#[should_panic(expected = "same resource twice")]
fn a_resource_shared_and_mutable_panics() {
    let mut app = App::new();
    app.insert_resource(Score(0));
    let _ = app.query::<(ResMut<Score>, Res<Score>)>();
}

#[test]
#[should_panic(expected = "same resource twice")]
fn a_resource_twice_mutably_panics() {
    let mut app = App::new();
    app.insert_resource(Score(0));
    let _ = app.query::<(ResMut<Score>, ResMut<Score>)>();
}

#[test]
#[should_panic(expected = "not inserted")]
fn a_query_naming_an_absent_resource_panics() {
    let mut app = App::new();
    app.insert_resource(Score(0));
    let _ = app.query::<(Res<Score>, ResMut<Never>)>();
}

// ── revisions ───────────────────────────────────────────────────────────

/// A second resource, for ordering two writes.
#[derive(Default, Debug, Clone, Copy, PartialEq, Resource)]
struct Other(u32);

#[test]
fn init_is_not_a_write_and_insert_is() {
    let mut app = App::new();
    app.init_resource::<Score>();
    assert_eq!(app.resource::<Score>().revision(), Revision::default());
    let before = app.revision();
    app.insert_resource(Other(1));
    assert!(app.resource::<Other>().revision().changed_since(before));
    assert_eq!(app.resource::<Other>().revision(), app.revision());
}

#[test]
fn a_guard_without_a_write_bumps_nothing() {
    let mut app = App::new();
    app.init_resource::<Score>();
    let before = app.revision();
    let _ = app.resource_mut::<Score>().0;
    assert_eq!(app.revision(), before);
    assert_eq!(app.resource::<Score>().revision(), Revision::default());
}

#[test]
fn replace_bumps_and_set_if_neq_equal_does_not() {
    let mut app = App::new();
    app.insert_resource(Score(1));
    let r1 = app.resource::<Score>().revision();
    app.insert_resource(Score(2));
    let r2 = app.resource::<Score>().revision();
    assert!(r2.changed_since(r1));
    assert!(!app.resource_mut::<Score>().set_if_neq(Score(2)));
    assert_eq!(app.resource::<Score>().revision(), r2);
    assert!(app.resource_mut::<Score>().set_if_neq(Score(3)));
    assert!(app.resource::<Score>().revision().changed_since(r2));
}

#[test]
fn two_mut_guards_in_one_query_get_distinct_increasing_revisions() {
    let mut app = App::new();
    app.init_resource::<Score>().init_resource::<Other>();
    let (mut a, mut b) = app.query::<(ResMut<Score>, ResMut<Other>)>();
    a.0 = 1;
    b.0 = 1;
    assert!(b.revision().changed_since(a.revision()));
}

#[test]
fn a_reader_sees_a_later_write_in_the_same_tick() {
    let mut app = App::new();
    app.init_resource::<Score>();
    let seen = app.revision();
    app.resource_mut::<Score>().0 = 5;
    assert!(app.resource::<Score>().revision().changed_since(seen));
    let seen = app.revision();
    assert!(!app.resource::<Score>().revision().changed_since(seen));
}

#[test]
fn res_carries_the_revision_of_the_last_write() {
    let mut app = App::new();
    app.insert_resource(Score(1));
    let written = app.resource::<Score>().revision();
    let s = app.query::<Res<Score>>();
    assert_eq!(s.0, 1);
    assert_eq!(s.revision(), written);
}

#[test]
fn resource_returns_a_handle_that_answers_changed_since() {
    let mut app = App::new();
    app.init_resource::<Score>();
    let seen = app.revision();
    assert!(!app.resource::<Score>().changed_since(seen));
    app.resource_mut::<Score>().0 = 1;
    assert!(app.resource::<Score>().changed_since(seen));
    assert_eq!(app.resource::<Score>().0, 1);
}

#[test]
fn a_write_guard_answers_changed_since_after_its_write() {
    let mut app = App::new();
    app.init_resource::<Score>();
    let seen = app.revision();
    let mut guard = app.resource_mut::<Score>();
    assert!(!guard.changed_since(seen));
    guard.0 = 2;
    assert!(guard.changed_since(seen));
}

#[test]
fn clone_on_a_handle_clones_the_value() {
    let mut app = App::new();
    app.insert_resource(Title("a".into()));
    let copy: Title = app.resource::<Title>().clone();
    app.resource_mut::<Title>().0.push('b');
    assert_eq!(copy, Title("a".into()));
}
