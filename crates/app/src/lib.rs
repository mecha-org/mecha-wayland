#![deny(unsafe_code)]
//! The runtime core: app-wide resources, signals and the systems they
//! run, modules, and the runner.
//!
//! # Model
//!
//! - A [`Resource`] is app-wide data, one value per type, inserted by
//!   value and written through a guard that records it as changed.
//!   [`App::query`] fetches several at once, naming them as [`Res`] and
//!   [`ResMut`].
//! - A [`Signal`] is an app-wide message; a [`System`] is a plain function
//!   run for every signal of its type.
//! - Nothing runs when a signal is sent. [`App::flush`] runs the queued
//!   signals one at a time until none is left. [`App::tick`] sends
//!   [`Tick`] and [`PostTick`] and flushes; [`App::run`] hands the app to
//!   the runner.
//! - A [`Module`] installs resources, systems and the runner.
//!   [`OnChanged`] comes from the `PostTick` drain the first insert of a
//!   resource installs.
//!
//! # Failure
//!
//! Panics are setup bugs: a second runner, a resource read before it is
//! inserted, a query that names one resource twice with a `ResMut`.
//! Everything at run time skips and continues: a signal with no systems
//! is dropped.
//!
//! # Resources
//!
//! App-wide data: one value per [`Resource`] type,
//! inserted with [`App::insert_resource`] or, for a `Default` type,
//! [`App::init_resource`]. Reads hand out a [`ResourceRef`] (derefs to
//! `R`); writes go through
//! a [`ResourceMut`] guard whose first `DerefMut` records the resource as
//! changed, and each tick's `PostTick` drain turns that record into one
//! [`OnChanged<R>`](OnChanged) signal. [`App::query`] holds several
//! guards at once, naming each resource as [`Res`] or [`ResMut`].
//!
//! Every write also stamps the resource with the next [`Revision`] of
//! the app's write counter, and every read hands out a [`ResourceRef`]
//! that carries it. A reader remembers [`App::revision`] and later asks
//! the handle whether the resource changed since: one comparison, for
//! readers that run every frame or tick anyway. State that changes
//! rarely is announced by its owner with a named signal instead.
//!
//! ```
//! use app::prelude::*;
//!
//! #[derive(Default, Resource)]
//! struct Theme(u32);
//!
//! /// The reader keeps the revision it last saw in its own state.
//! #[derive(Default)]
//! struct Reader { seen: Revision, redone: u32 }
//!
//! impl Reader {
//!     fn on_frame(&mut self, app: &App) {
//!         let now = app.revision();
//!         if app.resource::<Theme>().changed_since(self.seen) {
//!             self.redone += 1; // redo the work that depends on Theme
//!         }
//!         self.seen = now;
//!     }
//! }
//!
//! let mut app = App::new();
//! app.init_resource::<Theme>();
//! let mut reader = Reader::default();
//! reader.on_frame(&app);
//! assert_eq!(reader.redone, 0, "init is not a write");
//! app.resource_mut::<Theme>().0 = 1;
//! reader.on_frame(&app);
//! reader.on_frame(&app);
//! assert_eq!(reader.redone, 1, "once per write");
//! ```
//!
//! A reader starts at `Revision::default()`, so its first check fires on
//! the first real write. Work that must run once at startup runs when the
//! reader is installed. To keep the value past one statement, bind the
//! handle: `let theme = app.resource::<Theme>();`.
//!
//! ```
//! use app::prelude::*;
//!
//! #[derive(Default, PartialEq, Debug, Resource)]
//! struct Frame(u64);
//!
//! fn advance(app: &mut App, _: &Tick) {
//!     app.resource_mut::<Frame>().0 += 1;
//! }
//! fn report(app: &mut App, _: &OnChanged<Frame>) {
//!     assert_eq!(&*app.resource::<Frame>(), &Frame(1));
//! }
//!
//! let mut app = App::new();
//! app.init_resource::<Frame>().system(advance).system(report);
//! app.tick();
//! assert_eq!(*app.query::<Res<Frame>>(), Frame(1));
//! ```
//!
//! # Signals
//!
//! ```
//! use app::prelude::*;
//!
//! #[derive(Default, Resource)]
//! struct Clicks(u32);
//!
//! #[derive(Signal)]
//! struct Click;
//!
//! fn count(app: &mut App, _: &Click) {
//!     app.resource_mut::<Clicks>().0 += 1;
//! }
//!
//! let mut app = App::new();
//! app.init_resource::<Clicks>().system(count);
//! app.signal(Click);
//! assert_eq!(app.resource::<Clicks>().0, 0, "queued, not run");
//! app.flush();
//! assert_eq!(app.resource::<Clicks>().0, 1);
//! ```

// `#[derive(Resource)]` and `#[derive(Signal)]` write `::app`; this makes it resolve here, in
// unit tests and in doc tests.
extern crate self as app;

mod message;
mod module;
mod query;
mod queue;
mod resource;
mod revision;
mod runtime;
mod system;

pub use app_derive::{Resource, Signal};
// TODO(revisions): re-exports the deprecated OnChanged/PostTick -> drop both names from this
// list in step remove OnChanged/PostTick, then delete this allow.
#[allow(deprecated)]
pub use message::{OnChanged, PostTick, Signal, Tick};
pub use module::Module;
#[doc(hidden)]
pub use query::Store as __QueryStore;
pub use query::{Query, Res, ResMut};
#[doc(hidden)]
pub use resource::__private;
pub use resource::{Resource, ResourceMut, ResourceRef};
pub use revision::Revision;
pub use runtime::App;
pub use system::System;

pub mod prelude {
    // TODO(revisions): prelude re-exports OnChanged/PostTick -> drop both from the prelude in
    // step remove OnChanged/PostTick, then delete this allow.
    #[allow(deprecated)]
    pub use crate::{
        App, Module, OnChanged, PostTick, Query, Res, ResMut, Resource, ResourceMut, ResourceRef,
        Revision, Signal, System, Tick,
    };
}
