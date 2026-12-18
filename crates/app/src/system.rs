//! Systems: plain fns run for each signal, in a table by signal slot.
//! The unsafe here is the cast of an erased fn pointer back to its
//! signal type.

#![allow(unsafe_code)]

use std::any::TypeId;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use crate::resource::{__private, TypeIdHasher};
use crate::{App, Signal};

/// A system: a plain function run for every signal of type `S`, in the
/// order systems were registered. No captures, never removed.
pub type System<S> = fn(&mut App, &S);

/// A [`System<S>`] with its signal type erased: pointer-sized, cast back
/// only by [`Systems::get`] for the slot it was stored under.
type ErasedFn = fn();

/// Every system, by signal slot: one row of erased fn pointers per slot,
/// in registration order. A plain signal type reads its slot from its own
/// cell; a generic one finds it through `generic`. Either way one index,
/// then a contiguous run of fn pointers: no hash or downcast per system.
pub(crate) struct Systems {
    /// Indexed by signal slot; an empty row where nothing listens.
    /// Signal slots are process-wide, handed out in order of first use
    /// across every app, so the table grows to the highest slot
    /// registered here and may hold empty rows for types only another
    /// app (or a `SignalCell::get`) numbered.
    table: Vec<Vec<ErasedFn>>,
    /// Slots of signal types with no slot cell. Filled by `add` from the
    /// signal counter; `slot` only looks up.
    generic: HashMap<TypeId, u32, BuildHasherDefault<TypeIdHasher>>,
    /// The type each row was registered for, checked on every cast.
    #[cfg(debug_assertions)]
    types: Vec<Option<TypeId>>,
}

impl Systems {
    pub fn new() -> Self {
        Self {
            table: Vec::new(),
            generic: HashMap::default(),
            #[cfg(debug_assertions)]
            types: Vec::new(),
        }
    }

    /// Append `system` to the run for `S`, giving `S` its slot on first
    /// sight. The same fn twice runs twice.
    pub fn add<S: Signal>(&mut self, system: System<S>) {
        let slot = match S::__slot() {
            Some(cell) => cell.get(),
            None => *self
                .generic
                .entry(TypeId::of::<S>())
                .or_insert_with(__private::next_signal_slot),
        };
        let index = slot as usize;
        if self.table.len() <= index {
            self.table.resize_with(index + 1, Vec::new);
        }
        #[cfg(debug_assertions)]
        {
            if self.types.len() <= index {
                self.types.resize(index + 1, None);
            }
            let recorded = self.types[index].get_or_insert(TypeId::of::<S>());
            debug_assert_eq!(*recorded, TypeId::of::<S>(), "a slot names one signal type");
        }
        // SAFETY: fn pointers all have the same size and representation;
        // `get` casts this back to `System<S>` only for this slot, which
        // names `S` alone.
        let erased = unsafe { std::mem::transmute::<System<S>, ErasedFn>(system) };
        self.table[index].push(erased);
    }

    /// `S`'s slot if this table has a row for it. Only looks up: a plain
    /// type's cell is read, never numbered (a type with no number has no
    /// row anywhere, as `add` numbers it), a generic type is never
    /// entered in the map, and no row grows.
    pub fn slot<S: Signal>(&self) -> Option<u32> {
        let slot = match S::__slot() {
            Some(cell) => cell.numbered()?,
            None => *self.generic.get(&TypeId::of::<S>())?,
        };
        ((slot as usize) < self.table.len()).then_some(slot)
    }

    /// Whether any system is registered for the type of `slot`.
    pub fn heard(&self, slot: u32) -> bool {
        self.table
            .get(slot as usize)
            .is_some_and(|row| !row.is_empty())
    }

    /// Whether any system is registered for `S`.
    pub fn has<S: Signal>(&self) -> bool {
        self.slot::<S>().is_some_and(|slot| self.heard(slot))
    }

    /// The `i`th system for the type of `slot`, which must be `S`; `None`
    /// past the end. By index rather than by iterator so a run can grow
    /// while it is being walked: a system that registers another for the
    /// same signal sees it run in the same pass.
    pub fn get<S: 'static>(&self, slot: u32, i: usize) -> Option<System<S>> {
        let erased = *self.table.get(slot as usize)?.get(i)?;
        #[cfg(debug_assertions)]
        assert_eq!(
            self.types[slot as usize],
            Some(TypeId::of::<S>()),
            "slot {slot} read as the wrong signal type"
        );
        // SAFETY: `erased` was stored by `add::<S>` under this slot, and a
        // slot names one signal type (checked above in debug builds).
        Some(unsafe { std::mem::transmute::<ErasedFn, System<S>>(erased) })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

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
    struct Pong;
    #[derive(Signal)]
    struct Never;

    fn a(_: &mut App, _: &Ping) {
        log("a");
    }
    fn b(_: &mut App, _: &Ping) {
        log("b");
    }
    fn pong(_: &mut App, _: &Pong) {
        log("pong");
    }

    #[derive(Signal)]
    struct Gen<T>(std::marker::PhantomData<T>);
    #[derive(Signal)]
    struct GenericNever<T>(std::marker::PhantomData<T>);

    fn gen_u8(_: &mut App, _: &Gen<u8>) {}
    fn gen_u16(_: &mut App, _: &Gen<u16>) {}

    #[test]
    fn runs_are_per_slot_in_registration_order() {
        let mut app = App::new();
        let mut s = Systems::new();
        assert!(!s.has::<Ping>());
        s.add(b);
        s.add(a);
        s.add(pong);
        assert!(s.has::<Ping>());
        assert!(s.has::<Pong>());
        assert!(!s.has::<Never>());

        let ping = s.slot::<Ping>().unwrap();
        let pong_slot = s.slot::<Pong>().unwrap();
        assert_ne!(ping, pong_slot);
        assert!(s.heard(ping) && s.heard(pong_slot));

        let mut i = 0;
        while let Some(system) = s.get::<Ping>(ping, i) {
            system(&mut app, &Ping);
            i += 1;
        }
        assert_eq!(take_log(), ["b", "a"]);

        s.get::<Pong>(pong_slot, 0).unwrap()(&mut app, &Pong);
        assert_eq!(take_log(), ["pong"]);
        assert!(s.get::<Pong>(pong_slot, 1).is_none(), "past the end");
    }

    #[test]
    fn a_generic_signal_type_gets_a_slot_from_the_map() {
        let mut s = Systems::new();
        s.add(gen_u8);
        s.add(gen_u16);
        let (a, b) = (s.slot::<Gen<u8>>().unwrap(), s.slot::<Gen<u16>>().unwrap());
        assert_ne!(a, b);
        assert!(s.get::<Gen<u8>>(a, 0).is_some() && s.get::<Gen<u8>>(a, 1).is_none());
        assert!(s.get::<Gen<u16>>(b, 0).is_some());
    }

    #[test]
    fn lookup_never_numbers() {
        let s = Systems::new();
        assert_eq!(s.slot::<Never>(), None);
        assert_eq!(Never::__slot().unwrap().numbered(), None, "cell unnumbered");
        assert_eq!(s.slot::<GenericNever<u8>>(), None);
        assert!(s.generic.is_empty(), "map untouched");
        assert!(s.table.is_empty(), "no row");
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "wrong signal type")]
    fn reading_a_slot_as_another_type_panics_in_debug() {
        let mut s = Systems::new();
        s.add(a);
        let ping = s.slot::<Ping>().unwrap();
        let _ = s.get::<Pong>(ping, 0);
    }
}
