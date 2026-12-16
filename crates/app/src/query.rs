//! `Res` and `ResMut`, and the `Query` that fetches several resource
//! guards at once.

use std::cell::Cell;
use std::marker::PhantomData;

use crate::Resource;
use crate::resource::{Entry, ResourceMut, ResourceRef, Resources};

mod sealed {
    pub trait Sealed {}
}

/// Names a resource inside a query, shared: yields a [`ResourceRef`]. A
/// lifetime-free marker so it fits a turbofish.
pub struct Res<R: Resource>(PhantomData<fn() -> R>);

/// Names a resource inside a query, exclusive: yields a [`ResourceMut`].
pub struct ResMut<R: Resource>(PhantomData<fn() -> R>);

/// What [`App::query`](crate::App::query) fetches: [`Res<R>`] for a
/// [`ResourceRef`], [`ResMut<R>`] for a [`ResourceMut`], or a tuple of
/// one to six of those for a tuple of guards. Sealed; the impls here are
/// the whole set.
///
/// Aliasing follows Rust's rule per resource: one resource may appear
/// twice only if every occurrence is shared. Anything else panics, since
/// the type system cannot see that `A` is `A`.
pub trait Query: sealed::Sealed {
    /// The guards [`App::query`](crate::App::query) returns.
    type Out<'a>;

    #[doc(hidden)]
    fn fetch<'a>(from: Store<'a>) -> Self::Out<'a>;
}

/// What a [`Query`] fetches from: the app's resources. Public only so
/// [`Query::fetch`] can name it; the field is private.
#[doc(hidden)]
pub struct Store<'a>(pub(crate) &'a mut Resources);

/// One element of a query. Only the tuple impls of [`Query`] use it.
#[doc(hidden)]
pub trait Element: sealed::Sealed {
    const MUTABLE: bool;
    type Out<'a>;
    /// The element's resource slot. Panics if the type is not inserted.
    fn place(from: &Store<'_>) -> u32;
    fn view<'a>(fetched: Fetched<'a>) -> Self::Out<'a>;
}

/// A shared or exclusive borrow of one erased entry.
enum Borrowed<'a, T: ?Sized> {
    Shared(&'a T),
    Exclusive(&'a mut T),
}

impl<'a, T: ?Sized> Borrowed<'a, T> {
    fn shared(self) -> &'a T {
        match self {
            Borrowed::Shared(shared) => shared,
            Borrowed::Exclusive(exclusive) => exclusive,
        }
    }
}

/// One element's entry, fetched. The hand-off from `fetch_places` to
/// [`Element::view`]. A struct with private fields, so the crate's
/// private types stay out of the public interface.
#[doc(hidden)]
pub struct Fetched<'a> {
    entry: Borrowed<'a, Entry>,
    /// The app's write counter, for a write guard to take from.
    counter: &'a Cell<u64>,
}

impl<R: Resource> sealed::Sealed for Res<R> {}
impl<R: Resource> Element for Res<R> {
    const MUTABLE: bool = false;
    type Out<'a> = ResourceRef<'a, R>;

    fn place(from: &Store<'_>) -> u32 {
        from.0.slot_of::<R>()
    }

    fn view<'a>(fetched: Fetched<'a>) -> ResourceRef<'a, R> {
        // `fetch_places` hands this element the entry at its own slot,
        // `slot_of::<R>()`.
        fetched
            .entry
            .shared()
            .downcast_ref_with_revision_unchecked::<R>()
    }
}

impl<R: Resource> sealed::Sealed for ResMut<R> {}
impl<R: Resource> Element for ResMut<R> {
    const MUTABLE: bool = true;
    type Out<'a> = ResourceMut<'a, R>;

    fn place(from: &Store<'_>) -> u32 {
        from.0.slot_of::<R>()
    }

    fn view<'a>(fetched: Fetched<'a>) -> ResourceMut<'a, R> {
        let Fetched {
            entry: Borrowed::Exclusive(erased),
            counter,
        } = fetched
        else {
            unreachable!("a `ResMut` element is always fetched exclusively")
        };
        // `fetch_places` hands this element the entry at its own slot,
        // `slot_of::<R>()`.
        erased.downcast_mut_unchecked::<R>(counter)
    }
}

impl<R: Resource> Query for Res<R> {
    type Out<'a> = ResourceRef<'a, R>;

    fn fetch<'a>(from: Store<'a>) -> ResourceRef<'a, R> {
        <(Self,) as Query>::fetch(from).0
    }
}

impl<R: Resource> Query for ResMut<R> {
    type Out<'a> = ResourceMut<'a, R>;

    fn fetch<'a>(from: Store<'a>) -> ResourceMut<'a, R> {
        <(Self,) as Query>::fetch(from).0
    }
}

/// Borrow `N` resources at once, shared or exclusive as `want` says, with
/// no aliasing: a slot wanted exclusively appears once; a slot wanted
/// shared may appear any number of times.
///
/// One pass over the entries in slot order, handing each entry to the one
/// exclusive element that wants it, or sharing it among the elements that
/// do. A few slot compares per resource. Each view relies on
/// `downcast_*_unchecked`'s precondition, met because an element gets the
/// entry at its own slot.
///
/// # Panics
///
/// If one slot appears twice and at least one of them is exclusive.
fn fetch_places<'a, const N: usize>(
    resources: &'a mut Resources,
    want: [(u32, bool); N],
) -> [Fetched<'a>; N] {
    for i in 0..N {
        for j in (i + 1)..N {
            assert!(
                want[i].0 != want[j].0 || !(want[i].1 || want[j].1),
                "a query names the same resource twice, at least once mutably"
            );
        }
    }

    let mut out: [Option<Fetched<'a>>; N] = [const { None }; N];
    let (counter, entries) = resources.entries_mut();
    for (slot, erased) in entries {
        match (0..N).find(|&i| want[i].0 == slot && want[i].1) {
            Some(i) => {
                out[i] = Some(Fetched {
                    entry: Borrowed::Exclusive(erased),
                    counter,
                });
            }
            None => {
                let shared: &'a Entry = erased;
                for i in (0..N).filter(|&i| want[i].0 == slot) {
                    out[i] = Some(Fetched {
                        entry: Borrowed::Shared(shared),
                        counter,
                    });
                }
            }
        }
    }

    out.map(|fetched| fetched.expect("every element was fetched"))
}

/// `Query` for a tuple of `Element`s: fetch every entry in one go, then
/// build each guard.
macro_rules! tuple_query {
    ($($T:ident),+) => {
        impl<$($T: Element),+> sealed::Sealed for ($($T,)+) {}

        impl<$($T: Element),+> Query for ($($T,)+) {
            type Out<'a> = ($($T::Out<'a>,)+);

            #[allow(non_snake_case)]
            fn fetch<'a>(from: Store<'a>) -> Self::Out<'a> {
                let want = [$(($T::place(&from), $T::MUTABLE)),+];
                let [$($T,)+] = fetch_places(from.0, want);
                ($($T::view($T),)+)
            }
        }
    };
}

tuple_query!(A);
tuple_query!(A, B);
tuple_query!(A, B, C);
tuple_query!(A, B, C, D);
tuple_query!(A, B, C, D, E);
tuple_query!(A, B, C, D, E, F);
