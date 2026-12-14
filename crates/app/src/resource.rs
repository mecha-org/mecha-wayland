//! Resources: app-wide data, one value per type, with a changed bit.

#![allow(unsafe_code)]

use std::any::{TypeId, type_name};
use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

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
/// Derive it: `#[derive(Resource)]` on a plain type gives it a typed
/// slot. A generic type, or a hand-written `impl Resource for X {}`,
/// works too and has no slot.
///
/// ```
/// # use app::Resource;
/// #[derive(Resource)]
/// struct Windows { open: Vec<u32> }
/// ```
pub trait Resource: 'static {
    /// The type's slot cell, written by `#[derive(Resource)]` on a plain
    /// type; `None` for a generic type or a hand impl.
    #[doc(hidden)]
    fn __slot() -> Option<&'static __private::SlotCell<Self>>
    where
        Self: Sized,
    {
        None
    }
}

/// What `#[derive(Resource)]` writes against. Not API.
#[doc(hidden)]
pub mod __private {
    use std::marker::PhantomData;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// One type's slot number, taken from [`next_slot`] on first use and
    /// fixed for the life of the process.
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

        pub fn get(&self) -> u32 {
            *self.0.get_or_init(next_slot)
        }
    }

    /// The next free slot number, process-wide.
    pub fn next_slot() -> u32 {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }
}

/// One resource behind its slot: a boxed value of the slot's type, its
/// drop, and whether it was written since the last drain.
///
/// The slot is the type proof. A slot number comes either from a
/// [`SlotCell<R>`](__private::SlotCell), typed by and invariant in `R`,
/// or from the store's map keyed by `TypeId::of::<R>()`; both draw from
/// the one process-wide counter, so a slot number ever names one type.
/// The typed accessors cast without a check; debug builds assert the
/// `TypeId`.
pub(crate) struct Entry {
    /// `Box::into_raw` of a `Box<R>`.
    ptr: NonNull<u8>,
    /// Frees `ptr` as the `Box<R>` it came from.
    drop: unsafe fn(NonNull<u8>),
    changed: bool,
    #[cfg(debug_assertions)]
    type_id: TypeId,
}

/// # Safety
///
/// `ptr` is `Box::into_raw` of a `Box<R>`, not freed yet.
unsafe fn drop_box<R>(ptr: NonNull<u8>) {
    // SAFETY: the caller's contract: a live `Box<R>`, freed once.
    drop(unsafe { Box::from_raw(ptr.cast::<R>().as_ptr()) });
}

impl Entry {
    fn new<R: Resource>(value: R, changed: bool) -> Self {
        Self {
            ptr: NonNull::from(Box::leak(Box::new(value))).cast(),
            drop: drop_box::<R>,
            changed,
            #[cfg(debug_assertions)]
            type_id: TypeId::of::<R>(),
        }
    }

    /// The value as an `R`. The caller found this entry at `R`'s slot.
    pub(crate) fn downcast_ref<R: Resource>(&self) -> &R {
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            self.type_id,
            TypeId::of::<R>(),
            "an entry holds its slot's type"
        );
        // SAFETY: this entry sits at `R`'s slot, and a slot number names
        // one type for the life of the process: it comes from a
        // `SlotCell<R>` (typed by and invariant in `R`) or from the map
        // keyed by `TypeId::of::<R>()`, both numbered from one global
        // counter. So `ptr` is a live `Box<R>`, borrowed shared with
        // `self`.
        unsafe { self.ptr.cast::<R>().as_ref() }
    }

    /// The write guard for the value as an `R`. The caller found this
    /// entry at `R`'s slot.
    pub(crate) fn downcast_mut<R: Resource>(&mut self) -> ResourceMut<'_, R> {
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            self.type_id,
            TypeId::of::<R>(),
            "an entry holds its slot's type"
        );
        // SAFETY: as in `downcast_ref`, `ptr` is a live `Box<R>`; the
        // box is owned by this entry, so `&mut self` makes the borrow
        // exclusive, and it does not overlap `self.changed`.
        let value = unsafe { self.ptr.cast::<R>().as_mut() };
        ResourceMut::new(value, &mut self.changed)
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        // SAFETY: `ptr` and `drop` were made together in `Entry::new`
        // from one `Box<R>`, and an entry is dropped once.
        unsafe { (self.drop)(self.ptr) }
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
    changed: &'a mut bool,
}

impl<'a, R: Resource> ResourceMut<'a, R> {
    pub(crate) fn new(value: &'a mut R, changed: &'a mut bool) -> Self {
        Self { value, changed }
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
        *self.changed = true;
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
        *self.changed = true;
        self.value
    }
}

/// Every inserted resource, by slot. A derived type knows its slot from
/// its own static; a generic type or a hand impl finds it through
/// `generic`, a map this store owns. Either way one index into `entries`.
pub(crate) struct Resources {
    /// Indexed by slot; `None` where this store holds nothing. Slots are
    /// process-wide, so the vec grows to the highest slot it holds.
    entries: Vec<Option<Entry>>,
    /// Slots of types with no slot cell. Filled by `insert` and `init`
    /// from the same counter as the cells; reads only look up.
    generic: HashMap<TypeId, u32>,
    /// Slots in first-insertion order, for drop.
    order: Vec<u32>,
}

impl Resources {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            generic: HashMap::new(),
            order: Vec::new(),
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

    /// Store a new entry at an empty `slot`.
    fn put(&mut self, slot: u32, entry: Entry) {
        let index = slot as usize;
        if self.entries.len() <= index {
            self.entries.resize_with(index + 1, || None);
        }
        debug_assert!(self.entries[index].is_none(), "put into an empty slot");
        self.entries[index] = Some(entry);
        self.order.push(slot);
    }

    fn try_entry<R: Resource>(&self) -> Option<&Entry> {
        let slot = self.find::<R>()?;
        self.entries.get(slot as usize)?.as_ref()
    }

    /// Store `value`, flagged as changed, and return what was there.
    pub fn insert<R: Resource>(&mut self, value: R) -> Option<R> {
        let slot = self.assign::<R>();
        match self.entries.get_mut(slot as usize).and_then(Option::as_mut) {
            Some(entry) => {
                let mut guard = entry.downcast_mut::<R>();
                Some(std::mem::replace(&mut *guard, value))
            }
            None => {
                self.put(slot, Entry::new(value, true));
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
        self.put(slot, Entry::new(R::default(), false));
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
            Some(slot) if self.entries.get(slot as usize).is_some_and(Option::is_some) => slot,
            _ => not_inserted::<R>(),
        }
    }

    /// Panics if `R` is not inserted.
    fn entry<R: Resource>(&self) -> &Entry {
        self.try_entry::<R>().unwrap_or_else(|| not_inserted::<R>())
    }

    /// Panics if `R` is not inserted.
    fn entry_mut<R: Resource>(&mut self) -> &mut Entry {
        let slot = self.slot_of::<R>();
        self.entries[slot as usize]
            .as_mut()
            .expect("slot_of checked the entry")
    }

    /// Panics if `R` is not inserted.
    pub fn get<R: Resource>(&self) -> &R {
        self.entry::<R>().downcast_ref()
    }

    /// Panics if `R` is not inserted.
    pub fn get_mut<R: Resource>(&mut self) -> ResourceMut<'_, R> {
        self.entry_mut::<R>().downcast_mut()
    }

    /// Whether `R` was written since its last drain. Panics if `R` is not
    /// inserted.
    pub fn is_changed<R: Resource>(&self) -> bool {
        self.entry::<R>().changed
    }

    /// Clear the bit and return what it was. Panics if `R` is not
    /// inserted.
    pub fn take_changed<R: Resource>(&mut self) -> bool {
        std::mem::take(&mut self.entry_mut::<R>().changed)
    }

    /// Every entry with its slot, in slot order, for a query that
    /// borrows several at once.
    pub fn entries_mut(&mut self) -> impl Iterator<Item = (u32, &mut Entry)> {
        self.entries
            .iter_mut()
            .enumerate()
            .filter_map(|(slot, entry)| Some((slot as u32, entry.as_mut()?)))
    }
}

/// Values drop in the reverse of first insertion, like locals going out
/// of scope. A replace keeps the first position.
impl Drop for Resources {
    fn drop(&mut self) {
        for &slot in self.order.iter().rev() {
            self.entries[slot as usize] = None;
        }
    }
}

#[cold]
fn not_inserted<R>() -> ! {
    panic!("resource {} is not inserted", type_name::<R>())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::Resource;

    /// Derived: a typed slot.
    #[derive(Resource, Default, Debug, PartialEq)]
    struct Count(u32);

    #[derive(Debug, PartialEq)]
    struct Name(&'static str);
    impl Resource for Name {}

    #[test]
    fn insert_returns_the_old_value_and_flags_both_times() {
        let mut rs = Resources::new();
        assert_eq!(rs.insert(Count(1)), None);
        assert!(rs.take_changed::<Count>());
        assert_eq!(rs.insert(Count(2)), Some(Count(1)));
        assert!(rs.take_changed::<Count>());
        assert_eq!(rs.get::<Count>(), &Count(2));
        assert!(!rs.take_changed::<Count>(), "take clears");
    }

    #[test]
    fn init_inserts_unflagged_once() {
        let mut rs = Resources::new();
        assert!(!rs.has::<Count>());
        assert!(rs.init::<Count>());
        assert!(rs.has::<Count>());
        assert!(!rs.take_changed::<Count>(), "init does not flag");
        rs.get_mut::<Count>().0 = 3;
        assert!(!rs.init::<Count>(), "present: a no-op");
        assert_eq!(rs.get::<Count>(), &Count(3));
    }

    #[test]
    fn types_are_separate_entries() {
        let mut rs = Resources::new();
        rs.insert(Count(1));
        rs.insert(Name("a"));
        assert_eq!(rs.get::<Count>(), &Count(1));
        assert_eq!(rs.get::<Name>(), &Name("a"));
        assert_ne!(rs.slot_of::<Count>(), rs.slot_of::<Name>());
        assert_eq!(rs.entries_mut().count(), 2);
    }

    #[test]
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
        assert_eq!(a.get::<Count>(), &Count(1));
        assert_eq!(b.get::<Count>(), &Count(2));
        assert_eq!(
            a.slot_of::<Count>(),
            b.slot_of::<Count>(),
            "slots are process-wide"
        );
    }

    #[derive(Resource, Debug, PartialEq)]
    struct G<T: 'static>(T);

    #[test]
    fn generic_instantiations_are_separate() {
        let mut rs = Resources::new();
        rs.insert(G(1u8));
        rs.insert(G(2u16));
        assert_eq!(rs.get::<G<u8>>(), &G(1));
        assert_eq!(rs.get::<G<u16>>(), &G(2));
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
    fn a_hand_impl_and_a_derived_type_coexist() {
        let mut rs = Resources::new();
        rs.insert(Name("hand"));
        rs.insert(Count(7));
        rs.get_mut::<Name>().0 = "written";
        rs.get_mut::<Count>().0 += 1;
        assert_eq!(rs.get::<Name>(), &Name("written"));
        assert_eq!(rs.get::<Count>(), &Count(8));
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

    /// A hand impl, so the order holds across both paths.
    struct DropB;
    impl Resource for DropB {}
    impl Drop for DropB {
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
        rs.insert(DropB);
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
        rs.insert(DropB);
        let old = rs.insert(DropB);
        assert!(old.is_some());
        assert_eq!(drops(), Vec::<&str>::new(), "the store dropped nothing");
        drop(old);
        assert_eq!(drops(), ["B"]);
        drop(rs);
        assert_eq!(drops(), ["B"]);
    }
}
