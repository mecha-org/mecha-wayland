//! The two kinds of message in the runtime, and the built-in ones.
//!
//! - A [`Signal`] is app-wide: it goes to every *system* registered for
//!   its type, through [`App::signal`](crate::App::signal).
//! - An [`Event`] is node-level: it goes to the *handlers* of the nodes it
//!   is emitted at, through [`App::emit`](crate::App::emit).
//!
//! Both are markers. Any `'static` type can be one, or both. Nothing runs
//! when a message is sent; [`App::flush`](crate::App::flush) runs it.

use std::marker::PhantomData;

use crate::NodeId;
use crate::handler::Targets;
use crate::resource::__private;
use crate::{Component, Resource};
use app_derive::Signal;

/// An app-wide message consumed by systems.
///
/// Derive it: `#[derive(Signal)]` is the only supported way to implement
/// it. A plain type gets a typed slot; a generic type has none and is
/// found through a map, as with [`Resource`].
///
/// ```
/// # use app::Signal;
/// #[derive(Signal)]
/// struct Resized { width: u32, height: u32 }
/// ```
///
/// A hand-written impl does not compile:
///
/// ```compile_fail,E0046
/// struct X;
/// impl app::Signal for X {}
/// ```
pub trait Signal: 'static {
    /// The type's slot cell, written by `#[derive(Signal)]`: a static
    /// cell for a plain type, `None` for a generic type (the map path).
    /// No default, so only the derive implements the trait.
    ///
    /// A signal cell is numbered from the signal counter only, so its
    /// slot names one signal type. Nothing outside the crate numbers it
    /// from another counter:
    ///
    /// ```compile_fail,E0599
    /// use app::Signal;
    /// #[derive(Signal)]
    /// struct A;
    /// #[derive(Signal)]
    /// struct B;
    /// fn a_slot() -> u32 {
    ///     A::__slot().unwrap().get()
    /// }
    /// B::__slot().unwrap().get_or(a_slot);
    /// ```
    ///
    /// It is not a resource cell, which numbers from the resource
    /// counter:
    ///
    /// ```compile_fail,E0308
    /// use app::Signal;
    /// #[derive(Signal)]
    /// struct X;
    /// let _: &app::__private::SlotCell<X> = X::__slot().unwrap();
    /// ```
    ///
    /// And a resource cell can't stand in for one:
    ///
    /// ```compile_fail,E0053
    /// use app::__private::SlotCell;
    /// struct X;
    /// static S: SlotCell<X> = SlotCell::new();
    /// impl app::Signal for X {
    ///     fn __slot() -> Option<&'static SlotCell<Self>> {
    ///         Some(&S)
    ///     }
    /// }
    /// ```
    #[doc(hidden)]
    fn __slot() -> Option<&'static __private::SignalCell<Self>>
    where
        Self: Sized;
}

/// A node-level message consumed by handlers.
///
/// ```
/// # use app::Event;
/// struct Click;
/// impl Event for Click {}
/// ```
pub trait Event: 'static {}

/// The built-in signal [`App::tick`](crate::App::tick) sends first, once
/// per tick. Systems that do a frame's work sit here.
#[derive(Signal)]
pub struct Tick;

/// The built-in signal [`App::tick`](crate::App::tick) sends after
/// [`Tick`], once everything `Tick` caused has run. The
/// [`OnChanged`](crate::OnChanged) drains sit here, component and
/// resource alike, so a tick's writes fire in the same tick.
///
/// Deprecated: readers that run every frame or tick compare
/// [`Revision`](crate::Revision)s; state that changes rarely is announced
/// by its owner with a named signal sent where it writes.
#[deprecated(
    note = "per-frame readers compare `Revision`s; rarely changing state sends a named signal from its owner"
)]
// TODO(revisions): the PostTick signal itself -> delete PostTick and this derive in step
// remove OnChanged/PostTick, once the drains and every PostTick system are gone.
#[allow(deprecated)]
#[derive(Signal)]
pub struct PostTick;

/// A node was spawned. Queued by [`App::spawn`](crate::App::spawn) after
/// the node's `build` returned and its widget is stored, so a system
/// sees a finished node. A subtree's signals arrive children before
/// parent, since a child's spawn finishes inside its parent's build.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Signal)]
pub struct Spawned {
    pub id: NodeId,
    pub parent: NodeId,
}

/// A subtree was removed. Queued by [`App::remove`](crate::App::remove),
/// once per call, for the subtree's root only. By the time a system sees
/// it, `id` is stale; `parent` is the node it was removed from and is
/// usually still live, but is not guaranteed to be, since it may itself
/// be removed later in the same flush. Both fields are for bookkeeping,
/// not lookups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Signal)]
pub struct Removed {
    pub id: NodeId,
    pub parent: NodeId,
}

/// A subtree moved. Queued by [`App::move_to`](crate::App::move_to),
/// once per call, for the subtree's root only: `id` was a child of `from`
/// and is now the last child of `to`. Either node may be gone by the time
/// a system sees it, if it was removed later in the same flush.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Signal)]
pub struct Moved {
    pub id: NodeId,
    pub from: NodeId,
    pub to: NodeId,
}

/// The signal form of an emit: the event by value and the nodes it went
/// to, sent after those nodes' handlers ran. How a system observes an
/// event without owning a node. Dropped, like any signal, when no system
/// is registered for it.
#[derive(Signal)]
pub struct Emitted<E: Event> {
    pub event: E,
    pub targets: Targets,
}

/// A `T` was written since the last tick's drain, where `T` is a
/// component or a resource. A marker either way: the receiver reads the
/// data itself.
///
/// For a component, an *event*: emitted once per tick from a `PostTick`
/// system that `register_component::<C>` installs, to every node
/// `take_changed::<C>()` yields. A node written twice fires once; a node
/// removed after its write does not fire. A handler is
/// `s.on::<OnChanged<Rect>>(me, ..)`; a system that wants every changed
/// id at once registers for `Emitted<OnChanged<Rect>>` and reads
/// `targets`.
///
/// For a resource, a *signal*: sent once per tick from a `PostTick`
/// system that the first `insert_resource::<R>` or the inserting
/// `init_resource::<R>` installs, if `take_resource_changed::<R>()` was
/// set. An insert counts as a write; an init does not. A system is
/// `fn(&mut App, &OnChanged<Windows>)`.
///
/// Order within a tick: component drains emit events, resource drains
/// queue signals, and `flush` runs every queued event before the next
/// signal. So every `OnChanged<C>` handler of a tick runs before the
/// first `OnChanged<R>` system, and a resource written by an
/// `OnChanged<C>` handler fires on the next tick, since its drain
/// already ran. Drains run in registration order: components in
/// `register_component` order, resources in first-insert order.
///
/// Deprecated: readers that run every frame or tick compare
/// [`Revision`](crate::Revision)s; state that changes rarely is announced
/// by its owner with a named signal sent where it writes.
#[deprecated(
    note = "per-frame readers compare `Revision`s; rarely changing state sends a named signal from its owner"
)]
pub struct OnChanged<T: 'static>(PhantomData<fn() -> T>);

// TODO(revisions): OnChanged's constructor -> delete with the type in step remove
// OnChanged/PostTick.
#[allow(deprecated)]
impl<T: 'static> OnChanged<T> {
    pub fn new() -> Self {
        Self(PhantomData)
    }
}

// TODO(revisions): OnChanged's Default -> delete with the type in step remove
// OnChanged/PostTick.
#[allow(deprecated)]
impl<T: 'static> Default for OnChanged<T> {
    fn default() -> Self {
        Self::new()
    }
}

// TODO(revisions): OnChanged<C> as a per-node event -> per-frame readers compare component
// stamps (component revisions), ComputedLayout handlers move to Resized; delete in step
// remove OnChanged/PostTick.
#[allow(deprecated)]
impl<C: Component> Event for OnChanged<C> {}
// TODO(revisions): OnChanged<R> as a signal -> readers compare resource revisions or
// listen to owner signals; delete in step remove OnChanged/PostTick.
#[allow(deprecated)]
impl<R: Resource> Signal for OnChanged<R> {
    fn __slot() -> Option<&'static __private::SignalCell<Self>> {
        None
    }
}
