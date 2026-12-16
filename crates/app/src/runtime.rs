use std::process::ExitCode;

// TODO(revisions): imports OnChanged/PostTick for the drains and tick() -> drop both from
// this import in step remove OnChanged/PostTick, then delete this allow.
#[allow(deprecated)]
use crate::message::{OnChanged, PostTick, Tick};
use crate::query::{Query, Store};
use crate::queue::{Host, Queue};
use crate::resource::{ResourceMut, ResourceRef, Resources};
use crate::system::{System, Systems};
use crate::{Module, Resource, Revision, Signal};

/// The runtime: app-wide resources, the systems registered for each
/// signal type, the signal queue that drives them, and the runner that
/// owns the loop.
///
/// Signals are queued, never run inline: [`App::signal`] pushes onto the
/// queue, [`App::flush`] runs it.
pub struct App {
    /// One value per inserted type.
    resources: Resources,
    systems: Systems,
    /// Signals wait here, in one buffer for every type. One runs per
    /// round of `flush`.
    signals: Queue<App>,
    /// What [`App::has_pending_work`] asks: one check per resource
    /// (counting only while a system listens for it), and the ones
    /// modules add with [`App::pending_check`].
    pending: Vec<fn(&App) -> bool>,
    /// Set by a module that owns the loop. `None` means the default
    /// runner, which ticks forever.
    runner: Option<fn(App) -> ExitCode>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        App {
            resources: Resources::new(),
            systems: Systems::new(),
            signals: Queue::new(),
            pending: Vec::new(),
            runner: None,
        }
    }

    /// Fetch one or more resources as guards: [`Res<R>`](crate::Res) for
    /// a [`ResourceRef`], [`ResMut<R>`](crate::ResMut) for a
    /// [`ResourceMut`], or a tuple of up to six of those. The way to hold
    /// several guards at once, which `resource_mut` cannot offer since each
    /// call borrows the whole app.
    ///
    /// ```
    /// # use app::prelude::*;
    /// # #[derive(Default, Resource)]
    /// # struct Windows;
    /// # #[derive(Default, Resource)]
    /// # struct Outputs;
    /// # let mut app = App::new();
    /// # app.init_resource::<Windows>().init_resource::<Outputs>();
    /// let (mut windows, outputs) = app.query::<(ResMut<Windows>, Res<Outputs>)>();
    /// # let _ = (&mut windows, outputs);
    /// ```
    ///
    /// Takes `&mut self` even for a read-only query, since one signature
    /// covers both, so the guards hold the app exclusively while they live.
    /// Cost per element: one pass over the resource map, a `TypeId`
    /// compare per inserted resource.
    ///
    /// # Panics
    ///
    /// If a named type is not inserted, or one resource appears twice with
    /// at least one `ResMut`. `(Res<A>, Res<A>)` is fine.
    pub fn query<Q: Query>(&mut self) -> Q::Out<'_> {
        Q::fetch(Store(&mut self.resources))
    }

    // ── resources ────────────────────────────────────────────────────────

    /// Store `value` as the app's `R`, replacing and returning what was
    /// there. Every insert counts as a write for
    /// [`OnChanged<R>`](crate::OnChanged). The first insert of `R` also
    /// installs the [`PostTick`] system that turns the changed record into
    /// an [`OnChanged<R>`](crate::OnChanged) signal each tick; a replace
    /// does not install it again, since systems are never removed.
    // TODO(revisions): first insert installs resource_pending::<R> and drain_resource_changed::<R>
    // -> delete the `if old.is_none()` block in step remove OnChanged/PostTick (the write stamp
    // already records the change); fix the doc comment too.
    #[allow(deprecated)]
    pub fn insert_resource<R: Resource>(&mut self, value: R) -> Option<R> {
        let old = self.resources.insert(value);
        if old.is_none() {
            self.pending.push(resource_pending::<R>);
            self.system::<PostTick>(drain_resource_changed::<R>);
        }
        old
    }

    /// Store `R::default()` if no `R` is present, without counting it as a
    /// write. A no-op if `R` is
    /// present, so a module can call it for a resource an earlier module
    /// may already have provided. Installs the same drain as
    /// [`App::insert_resource`] when it inserts.
    // TODO(revisions): installs the same resource drain as insert_resource -> delete the two
    // pushes in step remove OnChanged/PostTick, leaving `self.resources.init::<R>()`.
    #[allow(deprecated)]
    pub fn init_resource<R: Resource + Default>(&mut self) -> &mut Self {
        if self.resources.init::<R>() {
            self.pending.push(resource_pending::<R>);
            self.system::<PostTick>(drain_resource_changed::<R>);
        }
        self
    }

    /// Whether an `R` is present: one slot index, through a map lookup
    /// only for a generic type. The getters panic instead.
    pub fn has_resource<R: Resource>(&self) -> bool {
        self.resources.has::<R>()
    }

    /// The app's `R`.
    ///
    /// # Panics
    ///
    /// If no `R` was inserted or initialised: a setup bug.
    pub fn resource<R: Resource>(&self) -> ResourceRef<'_, R> {
        self.resources.get::<R>()
    }

    /// A write guard for the app's `R`. The guard's first `DerefMut`
    /// records the resource for [`App::take_resource_changed`].
    ///
    /// # Panics
    ///
    /// If no `R` was inserted or initialised.
    pub fn resource_mut<R: Resource>(&mut self) -> ResourceMut<'_, R> {
        self.resources.get_mut::<R>()
    }

    /// The last [`Revision`] handed out: what a reader remembers, to ask
    /// [`Revision::changed_since`] later.
    pub fn revision(&self) -> Revision {
        self.resources.revision()
    }

    /// Whether `R` was written since the last call, clearing the record.
    /// The [`OnChanged<R>`](crate::OnChanged) drain is written in terms of
    /// it, and a custom runner may drain by hand.
    ///
    /// # Panics
    ///
    /// If no `R` was inserted or initialised.
    #[deprecated(note = "compare `Revision`s: `app.resource::<R>().changed_since(seen)`")]
    // TODO(revisions): deprecated itself; reads the changed bit -> delete it with the bit in step remove OnChanged/PostTick
    #[allow(deprecated)]
    pub fn take_resource_changed<R: Resource>(&mut self) -> bool {
        self.resources.take_changed::<R>()
    }

    // ── systems and signals ──────────────────────────────────────────────

    /// Run `system` for every `S` that is flushed from now on, after the
    /// systems registered for `S` before it. Never removed.
    pub fn system<S: Signal>(&mut self, system: System<S>) -> &mut Self {
        self.systems.add(system);
        self
    }

    /// Queue `signal` for the systems registered for `S`. Nothing runs
    /// until [`App::flush`]. If no system is registered for `S` right
    /// now the signal is dropped here, so unlistened traffic costs one
    /// slot lookup; a system registered between the send and the flush
    /// still runs, because the run reads the systems by slot when it runs.
    pub fn signal<S: Signal>(&mut self, signal: S) {
        let Some(slot) = self.systems.slot::<S>() else {
            return;
        };
        if !self.systems.heard(slot) {
            return;
        }
        self.signals.push(slot, signal);
    }

    /// Run everything queued, one signal at a time, until the queue is
    /// empty. Work a system queues runs in the same call. A no-op on an
    /// empty queue.
    pub fn flush(&mut self) {
        while Queue::run_next(self) {}
    }

    // ── tick and runner ──────────────────────────────────────────────────

    /// Whether work is left for another tick: a resource written since
    /// its drain that a system listens for, or anything a [`App::pending_check`] reports. A
    /// runner ticks again rather than wait while this holds, so work that
    /// comes after its drain or its flush in one tick is not left until
    /// the next wake.
    pub fn has_pending_work(&self) -> bool {
        self.pending.iter().any(|pending| pending(self))
    }

    /// Have [`App::has_pending_work`] also ask `pending`: for a module
    /// whose deferred work is outside the resource records, such as requests buffered but not yet sent.
    pub fn pending_check(&mut self, pending: fn(&App) -> bool) -> &mut Self {
        self.pending.push(pending);
        self
    }

    /// One step of the loop: queue [`Tick`], queue [`PostTick`], flush.
    /// `Tick`'s systems run, then everything they caused, then `PostTick`'s
    /// systems, then everything those caused.
    // TODO(revisions): tick() queues PostTick for the drains -> delete `self.signal(PostTick)` in
    // step remove OnChanged/PostTick; tick() then sends only Tick and flushes (fix the docs).
    #[allow(deprecated)]
    pub fn tick(&mut self) {
        self.signal(Tick);
        self.signal(PostTick);
        self.flush();
    }

    /// The function [`App::run`] hands the app to. Set by the module that
    /// owns the loop, typically one that blocks on a compositor. It returns
    /// how the app ended, for the process to exit with.
    ///
    /// # Panics
    ///
    /// If a runner is already set: two modules both think they own the
    /// loop.
    pub fn set_runner(&mut self, runner: fn(App) -> ExitCode) -> &mut Self {
        assert!(self.runner.is_none(), "runner already set");
        self.runner = Some(runner);
        self
    }

    /// Hand the app to the runner. Returns when the runner does, with how
    /// the app ended (`main` returns it); the default runner never does.
    pub fn run(self) -> ExitCode {
        let runner = self.runner.unwrap_or(default_runner);
        runner(self)
    }

    // ── modules ──────────────────────────────────────────────────────────

    /// Install `module` now. See [`Module`].
    pub fn add_module(&mut self, module: impl Module) -> &mut Self {
        module.install(self);
        self
    }
}

/// The runner when no module set one: tick forever. A busy loop, right
/// for a headless app until a presentation module sets a runner that
/// blocks.
fn default_runner(mut app: App) -> ExitCode {
    loop {
        app.tick();
    }
}

impl Host for App {
    fn queue(&mut self) -> &mut Queue<Self> {
        &mut self.signals
    }

    fn run<S: 'static>(&mut self, slot: u32, value: S) {
        run_signal(self, slot, &value);
    }
}

/// Run `signal` through every system in `slot`, `S`'s slot, by index, so
/// a system registered during the pass runs in it.
fn run_signal<S: 'static>(app: &mut App, slot: u32, signal: &S) {
    let mut i = 0;
    while let Some(system) = app.systems.get::<S>(slot, i) {
        system(app, signal);
        i += 1;
    }
}

/// Whether `R` was written since its drain and a system listens for it.
/// Unheard, its drain delivers nothing, so the write leaves no work.
// TODO(revisions): has_pending_work's check for an unheard OnChanged<R> -> delete in step
// remove OnChanged/PostTick; how the runner then sees a write after its check ("flush until
// quiet") is open, decide in step frame pipeline on revisions.
#[allow(deprecated)]
fn resource_pending<R: Resource>(app: &App) -> bool {
    app.systems.has::<OnChanged<R>>() && app.resources.is_changed::<R>()
}

/// The `PostTick` system behind `OnChanged<R>`: clear the record and, if
/// it was set, signal once. On `PostTick` rather than `Tick` so that
/// writes by every `Tick` system, whenever it was registered, fire in
/// this tick.
// TODO(revisions): the PostTick drain behind OnChanged<R> -> delete in step remove
// OnChanged/PostTick, with take_resource_changed once unused.
#[allow(deprecated)]
fn drain_resource_changed<R: Resource>(app: &mut App, _: &PostTick) {
    if app.take_resource_changed::<R>() {
        app.signal(OnChanged::<R>::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::cell::RefCell;

    use crate::Signal;

    thread_local! {
        static RUNS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    /// `Burst(0)` sends `Burst(1..=500)`, each with a 64-byte payload.
    #[derive(Signal)]
    struct Burst(u32, [u8; 64]);

    #[derive(Signal)]
    struct After(u8);

    fn burst(app: &mut App, s: &Burst) {
        assert!(s.1.iter().all(|&b| b == s.0 as u8), "payload intact");
        RUNS.with(|r| r.borrow_mut().push(format!("B {}", s.0)));
        if s.0 == 0 {
            for n in 1..=500u32 {
                app.signal(Burst(n, [n as u8; 64]));
            }
        }
    }

    fn after(_: &mut App, s: &After) {
        RUNS.with(|r| r.borrow_mut().push(format!("A {}", s.0)));
    }

    #[test]
    fn a_system_sending_many_of_its_own_type_grows_the_queue_under_live_signals() {
        let mut app = App::new();
        app.system(burst);
        app.system(after);
        app.signal(Burst(0, [0; 64]));
        app.signal(After(7));
        let initial = app.signals.capacity();
        app.flush();
        let grown = app.signals.capacity();
        assert!(grown > 4 * initial, "grew: {initial} -> {grown}");
        assert!(app.signals.is_empty());
        let mut want = vec!["B 0".to_string(), "A 7".to_string()];
        want.extend((1..=500).map(|n| format!("B {n}")));
        assert_eq!(RUNS.with(|r| std::mem::take(&mut *r.borrow_mut())), want);
    }
}
