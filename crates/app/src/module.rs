//! Units of functionality that extend the runtime by installing into the
//! [`App`](crate::App).

use crate::App;

/// A unit that extends the runtime by installing into the [`App`]: it
/// inserts resources, attaches systems, and may set the runner.
///
/// The app knows no resource or system of its own; the ring, D-Bus and
/// config are each a module written against `App`'s surface.
///
/// [`App::add_module`] calls `install` right away, so a module sees
/// everything the modules added before it put in place, and can build on
/// it: a module that needs another's resource is a module that must be
/// added after it. There is no dependency graph and no dedupe. Adding a
/// module twice installs it twice, and a duplicate `set_runner` panics.
///
/// A module is consumed by `install`: configuration travels in its
/// fields and is gone once installed.
///
/// ```
/// use app::prelude::*;
///
/// #[derive(Default, Resource)]
/// struct Frames { count: u32, step: u32 }
///
/// fn advance(app: &mut App, _: &Tick) {
///     let mut frames = app.resource_mut::<Frames>();
///     frames.count += frames.step;
/// }
///
/// struct FramesModule { step: u32 }
/// impl Module for FramesModule {
///     fn install(self, app: &mut App) {
///         app.insert_resource(Frames { count: 0, step: self.step });
///         app.system(advance);
///     }
/// }
///
/// let mut app = App::new();
/// app.add_module(FramesModule { step: 2 });
/// app.tick();
/// assert_eq!(app.resource::<Frames>().count, 2);
/// ```
pub trait Module {
    /// Install into `app`. Called once, by [`App::add_module`], at the
    /// moment the module is added.
    fn install(self, app: &mut App);
}
