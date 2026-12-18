//! Resources: app-wide data, one value per type, with a changed bit and
//! the revision of its last write.

#![allow(unsafe_code)]

use std::any::{TypeId, type_name};
use std::cell::Cell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

use crate::Revision;
use crate::revision::next;

/// App-wide data outside the tree: one value per type for the whole app,
/// where a [`Component`](crate::Component) is one value per node. A
/// marker; the runtime never calls into a resource. No `Default` bound:
/// a resource is inserted by value through
/// [`App::insert_resource`](crate::App::insert_resource), and
/// [`App::init_resource`](crate::App::init_resource) adds the bound at
/// its own call site.
///
/// A type may be a `Component` and a `Resource` at once; the two are
/// separate values with separate change tracking.
///
/// Derive it: `#[derive(Resource)]` is the only supported way to implement
/// it.
///
/// ```
/// # use app::Resource;
/// #[derive(Resource)]
/// struct Windows { open: Vec<u32> }
/// ```
///
/// A plain type gets a typed slot, found in ≈11 ns on the Comet. A
/// generic type has no static slot, as a static can't be per
/// instantiation: it is found through a map, in ≈30 ns. For a hot path,
/// wrap the instantiation in a non-generic newtype to get the static
/// slot:
///
/// ```
/// # use app::Resource;
/// # use std::marker::PhantomData;
/// #[derive(Resource)]
/// struct Client<T>(PhantomData<T>);
/// struct BrightnessNs;
///
/// #[derive(Resource)]
/// struct Brightness(Client<BrightnessNs>);
/// ```
///
/// A hand-written impl does not compile:
///
/// ```compile_fail,E0046
/// struct X;
/// impl app::Resource for X {}
/// ```
pub trait Resource: 'static {
    /// The type's slot cell, written by `#[derive(Resource)]`: a static
    /// cell for a plain type, `None` for a generic type (the map path).
    /// No default, so only the derive implements the trait.
    #[doc(hidden)]
    fn __slot() -> Option<&'static __private::SlotCell<Self>>
    where
        Self: Sized;
}

/// What `#[derive(Resource)]` writes against. Not API.
#[doc(hidden)]
pub mod __private {
    use std::marker::PhantomData;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// One resource type's slot number, taken from the resource counter
    /// on first use and fixed for the life of the process. A signal's
    /// cell is a [`SignalCell`], a separate type numbered from the signal
    /// counter, so each cell type has one counter and no caller picks
    /// it. A type that is both has a cell per trait.
    ///
    /// Invariant in `T`, so a cell for one type never coerces to a cell
    /// for another. Two distinct `'static` types can be subtypes, such as
    /// `W<for<'a> fn(&'a u8)>` and `W<fn(&'static u8)>`; with a covariant
    /// marker one static could serve both and they would share a slot.
    ///
    /// Each type with its own cell compiles:
    ///
    /// ```
    /// # #![allow(coherence_leak_check)]
    /// use app::Resource;
    /// use app::__private::SlotCell;
    ///
    /// struct W<T>(T);
    /// static A: SlotCell<W<for<'a> fn(&'a u8)>> = SlotCell::new();
    /// static B: SlotCell<W<fn(&'static u8)>> = SlotCell::new();
    /// impl Resource for W<for<'a> fn(&'a u8)> {
    ///     fn __slot() -> Option<&'static SlotCell<Self>> { Some(&A) }
    /// }
    /// impl Resource for W<fn(&'static u8)> {
    ///     fn __slot() -> Option<&'static SlotCell<Self>> { Some(&B) }
    /// }
    /// ```
    ///
    /// The same with one shared cell does not:
    ///
    /// ```compile_fail,E0308
    /// # #![allow(coherence_leak_check)]
    /// use app::Resource;
    /// use app::__private::SlotCell;
    ///
    /// struct W<T>(T);
    /// static A: SlotCell<W<for<'a> fn(&'a u8)>> = SlotCell::new();
    /// impl Resource for W<for<'a> fn(&'a u8)> {
    ///     fn __slot() -> Option<&'static SlotCell<Self>> { Some(&A) }
    /// }
    /// impl Resource for W<fn(&'static u8)> {
    ///     fn __slot() -> Option<&'static SlotCell<Self>> { Some(&A) }
    /// }
    /// ```
    pub struct SlotCell<T>(OnceLock<u32>, PhantomData<fn(T) -> T>);

    impl<T> SlotCell<T> {
        #[allow(clippy::new_without_default)]
        pub const fn new() -> Self {
            Self(OnceLock::new(), PhantomData)
        }

        /// The resource slot number, from the resource counter on first
        /// use.
        pub fn get(&self) -> u32 {
            *self.0.get_or_init(next_slot)
        }
    }

    /// One signal type's slot number, taken from the signal counter on
    /// first use and fixed for the life of the process: what
    /// `#[derive(Signal)]` hands out. Its own type, apart from
    /// [`SlotCell`], so a signal cell is never numbered from the resource
    /// counter nor a resource cell from the signal one: the systems table
    /// casts an erased fn back by this number, so it must name one signal
    /// type. Invariant in `T`, as `SlotCell`.
    pub struct SignalCell<T>(OnceLock<u32>, PhantomData<fn(T) -> T>);

    impl<T> SignalCell<T> {
        #[allow(clippy::new_without_default)]
        pub const fn new() -> Self {
            Self(OnceLock::new(), PhantomData)
        }

        /// The signal slot number, from the signal counter on first use.
        pub fn get(&self) -> u32 {
            *self.0.get_or_init(next_signal_slot)
        }

        /// The slot number if the cell has one yet; never numbers it.
        pub(crate) fn numbered(&self) -> Option<u32> {
            self.0.get().copied()
        }
    }

    /// The next free slot number, process-wide.
    ///
    /// # Panics
    ///
    /// When the numbers run out, after `u32::MAX` slots: a wrapped number
    /// would name a second type, so it never wraps.
    pub(crate) fn next_slot() -> u32 {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        take(&NEXT, "resource")
    }

    /// The next free signal slot number, process-wide. Its own counter,
    /// apart from the resource one.
    ///
    /// # Panics
    ///
    /// When the numbers run out, after `u32::MAX` slots: a wrapped number
    /// would name a second type, so it never wraps.
    pub(crate) fn next_signal_slot() -> u32 {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        take(&NEXT, "signal")
    }

    /// The counter's value, bumped; panics instead of wrapping.
    fn take(counter: &AtomicU32, kind: &str) -> u32 {
        counter
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .unwrap_or_else(|_| panic!("{kind} slot numbers exhausted"))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_counter_panics_instead_of_wrapping() {
            let counter = AtomicU32::new(u32::MAX - 1);
            assert_eq!(take(&counter, "test"), u32::MAX - 1);
            let wrapped = std::panic::catch_unwind(|| take(&counter, "test"));
            assert!(wrapped.is_err(), "no number past the last");
            assert_eq!(counter.load(Ordering::Relaxed), u32::MAX, "unchanged");
            assert!(std::panic::catch_unwind(|| take(&counter, "test")).is_err());
        }
    }
}

/// One slot of a store: empty, or a boxed value of the slot's type and
/// whether it was written since the last drain. Two words, and empty is
/// a null pointer, so a lookup checks presence on the load it derefs.
///
/// The slot is the type proof. A slot number comes either from a
/// [`SlotCell<R>`](__private::SlotCell), typed by and invariant in `R`,
/// or from the store's map keyed by `TypeId::of::<R>()`; both draw from
/// the one process-wide counter, so a slot number ever names one type.
/// The typed accessors cast without a check; debug builds assert the
/// `TypeId`. The store frees the value: its drop sits in
/// [`Resources::order`], beside the slot.
pub(crate) struct Entry {
    /// `Box::leak` of a `Box<R>` for the slot's `R`; `None` while the
    /// store holds nothing here.
    ptr: Option<NonNull<u8>>,
    #[deprecated(note = "the revision replaces the changed bit")]
    changed: bool,
    /// The revision of the last write; default for never written.
    revision: Revision,
    #[cfg(debug_assertions)]
    type_id: Option<TypeId>,
}

/// Frees a value pointer as the `Box<R>` it came from: `drop_box::<R>`.
type DropFn = unsafe fn(NonNull<u8>);

/// # Safety
///
/// `ptr` is `Box::leak` of a `Box<R>`, not freed yet.
unsafe fn drop_box<R>(ptr: NonNull<u8>) {
    // SAFETY: the caller's contract: a live `Box<R>`, freed once.
    drop(unsafe { Box::from_raw(ptr.cast::<R>().as_ptr()) });
}

impl Entry {
    // TODO(revisions): the changed bit only feeds take_resource_changed and the OnChanged drain -> delete the bit, this code and this allow in step remove OnChanged/PostTick
    #[allow(deprecated)]
    const EMPTY: Self = Self {
        ptr: None,
        changed: false,
        revision: Revision(0),
        #[cfg(debug_assertions)]
        type_id: None,
    };

    /// The value as an `R`.
    ///
    /// Precondition, which the type system does not check: the caller
    /// found this entry at `R`'s slot (`slot_of::<R>()`) in a store. An
    /// entry from any other slot is read as the wrong type; debug builds
    /// catch it with a `TypeId` assert, release builds do not. Panics if
    /// the entry is empty.
    pub(crate) fn downcast_ref_unchecked<R: Resource>(&self) -> &R {
        let ptr = self.occupied::<R>();
        // SAFETY: this entry sits at `R`'s slot (the caller's
        // precondition), and a slot number names one type for the life
        // of the process: it comes from a `SlotCell<R>` (typed by and
        // invariant in `R`) or from the map keyed by `TypeId::of::<R>()`,
        // both numbered from one global counter. So `ptr` is a live
        // `Box<R>`, borrowed shared with `self`.
        unsafe { ptr.cast::<R>().as_ref() }
    }

    /// The value as an `R` with the revision of its last write.
    ///
    /// Precondition as for [`Entry::downcast_ref_unchecked`], which this
    /// reads through.
    pub(crate) fn downcast_ref_with_revision_unchecked<R: Resource>(&self) -> ResourceRef<'_, R> {
        ResourceRef {
            value: self.downcast_ref_unchecked::<R>(),
            revision: self.revision,
        }
    }

    /// The write guard for the value as an `R`.
    ///
    /// Precondition, as for [`Entry::downcast_ref_unchecked`]: the caller
    /// found this entry at `R`'s slot. Panics if the entry is empty.
    // TODO(revisions): the changed bit only feeds take_resource_changed and the OnChanged drain -> delete the bit, this code and this allow in step remove OnChanged/PostTick
    #[allow(deprecated)]
    pub(crate) fn downcast_mut_unchecked<'a, R: Resource>(
        &'a mut self,
        counter: &'a Cell<u64>,
    ) -> ResourceMut<'a, R> {
        let ptr = self.occupied::<R>();
        // SAFETY: as in `downcast_ref_unchecked`, `ptr` is a live
        // `Box<R>`; the box is owned by this entry's store and reached
        // only through this entry, so `&mut self` makes the borrow
        // exclusive, and it does not overlap `self.changed` or
        // `self.revision`.
        let value = unsafe { ptr.cast::<R>().as_mut() };
        ResourceMut::new(value, &mut self.changed, &mut self.revision, counter)
    }

    /// The value pointer, after the debug check that it is an `R`.
    #[inline(always)]
    fn occupied<R: Resource>(&self) -> NonNull<u8> {
        let Some(ptr) = self.ptr else {
            not_inserted::<R>()
        };
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            self.type_id,
            Some(TypeId::of::<R>()),
            "an entry holds its slot's type"
        );
        ptr
    }
}

// TODO(revisions): an escape hatch is possible -> `into_ref(self) -> &'a R` (the handle
// already holds the `&'a R`); undecided whether to include it: whoever uses it drops the
// revision and can no longer ask `changed_since`. Until then, bind the handle:
// `let theme = app.resource::<Theme>(); theme.name()`.

/// Shared access to a resource: derefs to `R` and carries the
/// [`Revision`] of its last write. Every read path hands one out:
/// [`App::resource`](crate::App::resource), a query's `Res`, and the
/// `resource` of a handler's or build's context.
///
/// It is the revision the resource had when it was read: nothing can
/// write the resource while the handle borrows the app.
///
/// Deliberately not `Clone`: `.clone()` on a handle clones the value,
/// through `Deref`, as it did on `&R`. Call `resource()` again for a
/// second handle.
///
/// Only writes through a [`ResourceMut`] (and inserts) take a revision.
/// A change made through interior mutability (`Cell`, `RefCell`) behind
/// a shared reference takes none, so `changed_since` does not see it.
pub struct ResourceRef<'a, R> {
    value: &'a R,
    revision: Revision,
}

impl<R> ResourceRef<'_, R> {
    /// The revision of the resource's last write.
    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// Whether the resource was written after `seen`.
    pub fn changed_since(&self, seen: Revision) -> bool {
        self.revision.changed_since(seen)
    }
}

impl<R: std::fmt::Debug> std::fmt::Debug for ResourceRef<'_, R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.value.fmt(f)
    }
}

impl<R> Deref for ResourceRef<'_, R> {
    type Target = R;

    fn deref(&self) -> &R {
        self.value
    }
}

/// Exclusive access to a resource, and the only way to a `&mut R`.
///
/// Derefs both ways. The first `DerefMut` sets the changed bit; every
/// later `DerefMut` on the same guard repeats the same unconditional
/// store. Assigning an equal value through `DerefMut` still counts as a
/// change. Use [`ResourceMut::set_if_neq`] when that matters.
pub struct ResourceMut<'a, R> {
    value: &'a mut R,
    #[deprecated(note = "the revision replaces the changed bit")]
    changed: &'a mut bool,
    revision: &'a mut Revision,
    /// The app's write counter, shared by every guard of one query.
    counter: &'a Cell<u64>,
    /// Whether this guard has taken its revision yet.
    stamped: bool,
}

impl<'a, R: Resource> ResourceMut<'a, R> {
    // TODO(revisions): the changed bit only feeds take_resource_changed and the OnChanged drain -> delete the bit, this code and this allow in step remove OnChanged/PostTick
    #[allow(deprecated)]
    pub(crate) fn new(
        value: &'a mut R,
        changed: &'a mut bool,
        revision: &'a mut Revision,
        counter: &'a Cell<u64>,
    ) -> Self {
        Self {
            value,
            changed,
            revision,
            counter,
            stamped: false,
        }
    }

    /// The revision of the resource's last write: this guard's own, once
    /// it has written.
    pub fn revision(&self) -> Revision {
        *self.revision
    }

    /// Whether the resource was written after `seen`, this guard's own
    /// write included.
    pub fn changed_since(&self, seen: Revision) -> bool {
        self.revision.changed_since(seen)
    }

    /// Record a write: set the changed bit, and take the next revision
    /// the first time only.
    // TODO(revisions): the changed bit only feeds take_resource_changed and the OnChanged drain -> delete the bit, this code and this allow in step remove OnChanged/PostTick
    #[allow(deprecated)]
    fn mark(&mut self) {
        *self.changed = true;
        if !self.stamped {
            *self.revision = next(self.counter);
            self.stamped = true;
        }
    }

    /// Write `value` only if it differs from what is there, flagging the
    /// resource only then. Returns whether it wrote.
    pub fn set_if_neq(&mut self, value: R) -> bool
    where
        R: PartialEq,
    {
        if *self.value == value {
            return false;
        }
        *self.value = value;
        self.mark();
        true
    }
}

impl<R: Resource> Deref for ResourceMut<'_, R> {
    type Target = R;

    fn deref(&self) -> &R {
        self.value
    }
}

impl<R: Resource> DerefMut for ResourceMut<'_, R> {
    fn deref_mut(&mut self) -> &mut R {
        self.mark();
        self.value
    }
}

/// Hashes a `TypeId` by passing its bits through: a `TypeId` is already
/// a hash of the type, and the map's keys are types, not input.
#[derive(Default)]
pub(crate) struct TypeIdHasher(u64);

impl Hasher for TypeIdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    /// `TypeId` hashes through `write_u64`; any other write folds bytes
    /// in so the hasher stays correct if that changes.
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(b);
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 ^= n;
    }
}

/// Every inserted resource, by slot. A derived type knows its slot from
/// its own static; a generic type finds it through
/// `generic`, a map this store owns. Either way one index into `entries`.
pub(crate) struct Resources {
    /// Indexed by slot; empty where this store holds nothing. Slots are
    /// process-wide, so the vec grows to the highest slot it holds.
    entries: Vec<Entry>,
    /// Slots of types with no slot cell. Filled by `insert` and `init`
    /// from the same counter as the cells; reads only look up.
    generic: HashMap<TypeId, u32, BuildHasherDefault<TypeIdHasher>>,
    /// Occupied slots in first-insertion order, each with the drop that
    /// frees its value as the `Box<R>` it came from.
    order: Vec<(u32, DropFn)>,
    /// The last [`Revision`] handed out. A `Cell` so every write guard
    /// of one query can take from it.
    counter: Cell<u64>,
}

impl Resources {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            generic: HashMap::default(),
            order: Vec::new(),
            counter: Cell::new(0),
        }
    }

    /// `R`'s slot if it has one: from its cell, else from the map.
    fn find<R: Resource>(&self) -> Option<u32> {
        match R::__slot() {
            Some(cell) => Some(cell.get()),
            None => self.generic.get(&TypeId::of::<R>()).copied(),
        }
    }

    /// `R`'s slot, numbering it in the map if it has no cell.
    fn assign<R: Resource>(&mut self) -> u32 {
        match R::__slot() {
            Some(cell) => cell.get(),
            None => *self
                .generic
                .entry(TypeId::of::<R>())
                .or_insert_with(__private::next_slot),
        }
    }

    /// Box `value` into the empty `slot`.
    // TODO(revisions): the changed bit only feeds take_resource_changed and the OnChanged drain -> delete the bit, this code and this allow in step remove OnChanged/PostTick
    #[allow(deprecated)]
    fn put<R: Resource>(&mut self, slot: u32, value: R, changed: bool, revision: Revision) {
        let index = slot as usize;
        if self.entries.len() <= index {
            self.entries.resize_with(index + 1, || Entry::EMPTY);
        }
        let entry = &mut self.entries[index];
        debug_assert!(entry.ptr.is_none(), "put into an empty slot");
        *entry = Entry {
            ptr: Some(NonNull::from(Box::leak(Box::new(value))).cast()),
            changed,
            revision,
            #[cfg(debug_assertions)]
            type_id: Some(TypeId::of::<R>()),
        };
        self.order.push((slot, drop_box::<R>));
    }

    fn try_entry<R: Resource>(&self) -> Option<&Entry> {
        let slot = self.find::<R>()?;
        self.entries
            .get(slot as usize)
            .filter(|entry| entry.ptr.is_some())
    }

    /// Store `value`, flagged as changed, and return what was there.
    pub fn insert<R: Resource>(&mut self, value: R) -> Option<R> {
        let slot = self.assign::<R>();
        match self
            .entries
            .get_mut(slot as usize)
            .filter(|entry| entry.ptr.is_some())
        {
            Some(entry) => {
                let mut guard = entry.downcast_mut_unchecked::<R>(&self.counter);
                Some(std::mem::replace(&mut *guard, value))
            }
            None => {
                let revision = next(&self.counter);
                self.put(slot, value, true, revision);
                None
            }
        }
    }

    /// Store `R::default()`, unflagged, if `R` is absent. Returns whether
    /// it inserted.
    pub fn init<R: Resource + Default>(&mut self) -> bool {
        if self.has::<R>() {
            return false;
        }
        let slot = self.assign::<R>();
        self.put(slot, R::default(), false, Revision::default());
        true
    }

    pub fn has<R: Resource>(&self) -> bool {
        self.try_entry::<R>().is_some()
    }

    /// The slot of `R`, for a query that borrows entries by slot.
    ///
    /// # Panics
    ///
    /// If `R` was never inserted: a setup bug, not a state.
    pub fn slot_of<R: Resource>(&self) -> u32 {
        match self.find::<R>() {
            Some(slot)
                if self
                    .entries
                    .get(slot as usize)
                    .is_some_and(|entry| entry.ptr.is_some()) =>
            {
                slot
            }
            _ => not_inserted::<R>(),
        }
    }

    /// `R`'s entry, empty or not. Panics if `R` has no slot in this store.
    fn entry<R: Resource>(&self) -> &Entry {
        self.find::<R>()
            .and_then(|slot| self.entries.get(slot as usize))
            .unwrap_or_else(|| not_inserted::<R>())
    }

    /// Panics if `R` is not inserted.
    pub fn get<R: Resource>(&self) -> ResourceRef<'_, R> {
        self.entry::<R>().downcast_ref_with_revision_unchecked()
    }

    /// Panics if `R` is not inserted.
    pub fn get_mut<R: Resource>(&mut self) -> ResourceMut<'_, R> {
        let counter = &self.counter;
        let entry = match self.find::<R>() {
            Some(slot) if (slot as usize) < self.entries.len() => &mut self.entries[slot as usize],
            _ => not_inserted::<R>(),
        };
        entry.downcast_mut_unchecked(counter)
    }

    /// Whether `R` was written since its last drain. Panics if `R` is not
    /// inserted.
    #[deprecated(note = "compare `Revision`s: `app.resource::<R>().changed_since(seen)`")]
    // TODO(revisions): the changed bit only feeds take_resource_changed and the OnChanged drain -> delete the bit, this code and this allow in step remove OnChanged/PostTick
    #[allow(deprecated)]
    pub fn is_changed<R: Resource>(&self) -> bool {
        self.occupied_entry::<R>().changed
    }

    /// Clear the bit and return what it was. Panics if `R` is not
    /// inserted.
    #[deprecated(note = "compare `Revision`s: `app.resource::<R>().changed_since(seen)`")]
    // TODO(revisions): the changed bit only feeds take_resource_changed and the OnChanged drain -> delete the bit, this code and this allow in step remove OnChanged/PostTick
    #[allow(deprecated)]
    pub fn take_changed<R: Resource>(&mut self) -> bool {
        let slot = self.slot_of::<R>();
        std::mem::take(&mut self.entries[slot as usize].changed)
    }

    /// Panics if `R` is not inserted.
    fn occupied_entry<R: Resource>(&self) -> &Entry {
        self.try_entry::<R>().unwrap_or_else(|| not_inserted::<R>())
    }

    /// Every occupied entry with its slot, in slot order, for a query
    /// that borrows several at once.
    pub fn entries_mut(&mut self) -> (&Cell<u64>, impl Iterator<Item = (u32, &mut Entry)>) {
        let entries = self
            .entries
            .iter_mut()
            .enumerate()
            .filter(|(_, entry)| entry.ptr.is_some())
            .map(|(slot, entry)| (slot as u32, entry));
        (&self.counter, entries)
    }

    /// The last revision handed out.
    pub fn revision(&self) -> Revision {
        Revision(self.counter.get())
    }

    /// Free every value, last inserted first. If a drop panics, the rest
    /// are still freed while unwinding.
    fn drop_values(&mut self) {
        /// Frees the rest if the drop in flight unwinds.
        struct Rest<'a>(&'a mut Resources);
        impl Drop for Rest<'_> {
            fn drop(&mut self) {
                self.0.drop_values();
            }
        }

        while let Some((slot, drop)) = self.order.pop() {
            let entry = std::mem::replace(&mut self.entries[slot as usize], Entry::EMPTY);
            let ptr = entry.ptr.expect("an ordered slot is occupied");
            let rest = Rest(self);
            // SAFETY: `ptr` and `drop` were made together in `put` from
            // one `Box<R>`; the slot is emptied above and popped from
            // `order`, so the box is freed once.
            unsafe { drop(ptr) };
            std::mem::forget(rest);
        }
    }
}

/// Values drop in the reverse of first insertion, like locals going out
/// of scope. A replace keeps the first position.
impl Drop for Resources {
    fn drop(&mut self) {
        self.drop_values();
    }
}

#[cold]
fn not_inserted<R>() -> ! {
    panic!("resource {} is not inserted", type_name::<R>())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::marker::PhantomData;

    use super::*;
    use crate::Resource;

    /// Derived: a typed slot.
    #[derive(Resource, Default, Debug, PartialEq)]
    struct Count(u32);

    /// Generic, so it takes the map path.
    #[derive(Resource, Debug, PartialEq)]
    struct Name<T = ()>(&'static str, PhantomData<T>);

    fn name(name: &'static str) -> Name {
        Name(name, PhantomData)
    }

    #[test]
    fn a_guard_bumps_once_on_its_first_deref_mut() {
        let mut app = crate::App::new();
        app.init_resource::<Count>();
        {
            let mut c = app.resource_mut::<Count>();
            c.0 += 1;
            c.0 += 1;
        }
        assert_eq!(app.revision(), crate::Revision(1));
        assert_eq!(app.resource::<Count>().revision(), crate::Revision(1));
    }

    #[test]
    // TODO(revisions): tests the changed bit -> delete these asserts with the bit in step remove OnChanged/PostTick; the revision tests cover writes
    #[allow(deprecated)]
    fn insert_returns_the_old_value_and_flags_both_times() {
        let mut rs = Resources::new();
        assert_eq!(rs.insert(Count(1)), None);
        assert!(rs.take_changed::<Count>());
        assert_eq!(rs.insert(Count(2)), Some(Count(1)));
        assert!(rs.take_changed::<Count>());
        assert_eq!(&*rs.get::<Count>(), &Count(2));
        assert!(!rs.take_changed::<Count>(), "take clears");
    }

    #[test]
    // TODO(revisions): tests the changed bit -> delete these asserts with the bit in step remove OnChanged/PostTick; the revision tests cover writes
    #[allow(deprecated)]
    fn init_inserts_unflagged_once() {
        let mut rs = Resources::new();
        assert!(!rs.has::<Count>());
        assert!(rs.init::<Count>());
        assert!(rs.has::<Count>());
        assert!(!rs.take_changed::<Count>(), "init does not flag");
        rs.get_mut::<Count>().0 = 3;
        assert!(!rs.init::<Count>(), "present: a no-op");
        assert_eq!(&*rs.get::<Count>(), &Count(3));
    }

    #[test]
    fn types_are_separate_entries() {
        let mut rs = Resources::new();
        rs.insert(Count(1));
        rs.insert(name("a"));
        assert_eq!(&*rs.get::<Count>(), &Count(1));
        assert_eq!(&*rs.get::<Name>(), &name("a"));
        assert_ne!(rs.slot_of::<Count>(), rs.slot_of::<Name>());
        assert_eq!(rs.entries_mut().1.count(), 2);
    }

    #[test]
    // TODO(revisions): tests the changed bit -> delete these asserts with the bit in step remove OnChanged/PostTick; the revision tests cover writes
    #[allow(deprecated)]
    fn the_guard_flags_on_deref_mut_and_set_if_neq_on_difference() {
        let mut rs = Resources::new();
        rs.init::<Count>();
        let guard = rs.get_mut::<Count>();
        assert_eq!(guard.0, 0);
        assert!(!rs.take_changed::<Count>(), "a read does not flag");
        rs.get_mut::<Count>().0 = 1;
        assert!(rs.take_changed::<Count>());
        assert!(!rs.get_mut::<Count>().set_if_neq(Count(1)));
        assert!(!rs.take_changed::<Count>());
        assert!(rs.get_mut::<Count>().set_if_neq(Count(2)));
        assert!(rs.take_changed::<Count>());
    }

    #[test]
    #[should_panic(expected = "not inserted")]
    fn get_of_an_absent_resource_panics() {
        let rs = Resources::new();
        rs.get::<Count>();
    }

    #[test]
    #[should_panic(expected = "not inserted")]
    fn get_mut_of_an_absent_resource_panics() {
        let mut rs = Resources::new();
        rs.get_mut::<Count>();
    }

    #[test]
    #[should_panic(expected = "not inserted")]
    fn slot_of_an_absent_resource_panics() {
        let rs = Resources::new();
        rs.slot_of::<Count>();
    }

    #[test]
    #[should_panic(expected = "not inserted")]
    fn slot_of_an_absent_generic_panics() {
        let rs = Resources::new();
        rs.slot_of::<G<u8>>();
    }

    #[test]
    fn two_stores_in_one_process_are_independent() {
        let mut a = Resources::new();
        let mut b = Resources::new();
        a.insert(Count(1));
        assert!(!b.has::<Count>());
        b.insert(Count(2));
        assert_eq!(&*a.get::<Count>(), &Count(1));
        assert_eq!(&*b.get::<Count>(), &Count(2));
        assert_eq!(
            a.slot_of::<Count>(),
            b.slot_of::<Count>(),
            "slots are process-wide"
        );
    }

    #[derive(Resource, Debug, PartialEq)]
    struct G<T>(T);

    #[test]
    fn generic_instantiations_are_separate() {
        let mut rs = Resources::new();
        rs.insert(G(1u8));
        rs.insert(G(2u16));
        assert_eq!(&*rs.get::<G<u8>>(), &G(1));
        assert_eq!(&*rs.get::<G<u16>>(), &G(2));
        assert!(!rs.has::<G<u32>>());
        assert_ne!(rs.slot_of::<G<u8>>(), rs.slot_of::<G<u16>>());
    }

    #[test]
    fn reads_of_an_absent_generic_assign_no_slot() {
        let mut rs = Resources::new();
        assert!(!rs.has::<G<u64>>());
        assert_eq!(rs.generic.len(), 0, "a read only looks up the map");
        assert!(rs.init::<Count>());
        assert_eq!(rs.generic.len(), 0, "a derived type never enters the map");
        rs.insert(G(0u64));
        assert_eq!(rs.generic.len(), 1);
    }

    #[test]
    // TODO(revisions): tests the changed bit -> delete these asserts with the bit in step remove OnChanged/PostTick; the revision tests cover writes
    #[allow(deprecated)]
    fn a_generic_and_a_derived_type_coexist() {
        let mut rs = Resources::new();
        rs.insert(name("generic"));
        rs.insert(Count(7));
        rs.get_mut::<Name>().0 = "written";
        rs.get_mut::<Count>().0 += 1;
        assert_eq!(&*rs.get::<Name>(), &name("written"));
        assert_eq!(&*rs.get::<Count>(), &Count(8));
        assert!(rs.take_changed::<Name>());
        assert!(!rs.is_changed::<Name>());
        assert!(rs.is_changed::<Count>(), "separate bits");
    }

    thread_local! {
        static DROPS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    }

    fn drops() -> Vec<&'static str> {
        DROPS.with_borrow_mut(std::mem::take)
    }

    #[derive(Resource)]
    struct DropA;
    impl Drop for DropA {
        fn drop(&mut self) {
            DROPS.with_borrow_mut(|log| log.push("A"));
        }
    }

    /// Generic, so the order holds across both paths.
    #[derive(Resource)]
    struct DropB<T = ()>(PhantomData<T>);
    fn drop_b() -> DropB {
        DropB(PhantomData)
    }
    impl<T> Drop for DropB<T> {
        fn drop(&mut self) {
            DROPS.with_borrow_mut(|log| log.push("B"));
        }
    }

    #[derive(Resource)]
    struct DropC(#[allow(dead_code)] Box<u32>);
    impl Drop for DropC {
        fn drop(&mut self) {
            DROPS.with_borrow_mut(|log| log.push("C"));
        }
    }

    #[test]
    fn drop_runs_in_reverse_first_insertion_order() {
        drops();
        let mut rs = Resources::new();
        rs.insert(DropA);
        rs.insert(drop_b());
        rs.insert(DropC(Box::new(3)));
        let old = rs.insert(DropA);
        assert_eq!(drops(), Vec::<&str>::new());
        drop(old);
        assert_eq!(drops(), ["A"]);
        drop(rs);
        assert_eq!(
            drops(),
            ["C", "B", "A"],
            "a replace keeps the first position"
        );
    }

    #[test]
    fn a_replaced_value_is_returned_not_dropped_by_the_store() {
        drops();
        let mut rs = Resources::new();
        rs.insert(drop_b());
        let old = rs.insert(drop_b());
        assert!(old.is_some());
        assert_eq!(drops(), Vec::<&str>::new(), "the store dropped nothing");
        drop(old);
        assert_eq!(drops(), ["B"]);
        drop(rs);
        assert_eq!(drops(), ["B"]);
    }

    #[derive(Resource)]
    struct Panics;
    impl Drop for Panics {
        fn drop(&mut self) {
            DROPS.with_borrow_mut(|log| log.push("P"));
            panic!("drop panics");
        }
    }

    #[test]
    fn a_panicking_drop_still_frees_the_rest() {
        drops();
        let mut rs = Resources::new();
        rs.insert(DropA);
        rs.insert(Panics);
        rs.insert(DropC(Box::new(3)));
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(rs)));
        assert!(caught.is_err());
        assert_eq!(drops(), ["C", "P", "A"]);
    }
}
