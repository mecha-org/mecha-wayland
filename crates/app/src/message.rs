//! Signals, and the built-in ones.
//!
//! A [`Signal`] is app-wide: it goes to every *system* registered for its
//! type, through [`App::signal`](crate::App::signal). Nothing runs when a
//! signal is sent; [`App::flush`](crate::App::flush) runs it.

use std::marker::PhantomData;

use crate::Resource;
use crate::resource::__private;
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

/// The built-in signal [`App::tick`](crate::App::tick) sends first, once
/// per tick. Systems that do a frame's work sit here.
#[derive(Signal)]
pub struct Tick;

/// The built-in signal [`App::tick`](crate::App::tick) sends after
/// [`Tick`], once everything `Tick` caused has run. The
/// [`OnChanged`](crate::OnChanged) drains sit here, so a tick's writes
/// fire in the same tick.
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

/// A resource `T` was written since the last tick's drain. A marker:
/// the receiver reads the data itself.
///
/// A *signal*, sent once per tick from a `PostTick` system that the
/// first `insert_resource::<R>` or the inserting `init_resource::<R>`
/// installs, if `take_resource_changed::<R>()` was set. An insert counts
/// as a write; an init does not. A system is
/// `fn(&mut App, &OnChanged<Windows>)`. Drains run in first-insert order.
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

// TODO(revisions): OnChanged<R> as a signal -> readers compare resource revisions or
// listen to owner signals; delete in step remove OnChanged/PostTick.
#[allow(deprecated)]
impl<R: Resource> Signal for OnChanged<R> {
    fn __slot() -> Option<&'static __private::SignalCell<Self>> {
        None
    }
}
