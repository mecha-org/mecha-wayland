//! The signal queue: one byte buffer of entries, each a runner, a slot
//! and a value's bytes, run oldest first. No allocation per send; the
//! buffer is cleared, keeping its capacity, as its last entry is read
//! out, so an empty queue is one length check.
//!
//! An entry is written by one `push::<S>` call, which stores the runner
//! monomorphised for that same `S`, so a runner only ever sits in front
//! of a value of its own type. Bytes are unaligned: values are written
//! with `write_unaligned` and read with `read_unaligned`, so entries pack
//! back to back with no padding.
//!
//! # Invariants
//!
//! For a `Queue` `q`, at all times between calls into it:
//!
//! 1. `q.head < q.buf.len()`, or both are 0: an empty queue has an
//!    empty buffer.
//! 2. `q.buf[q.head..]` is a sequence of whole entries, each written by
//!    `push::<S>` for some `S` and not yet read: `[runner::<H, S>]`,
//!    then the slot as a `u32`, then `size_of::<S>()` bytes holding an
//!    owned `S`. Bytes before `head` belong to entries already read out
//!    (their values moved) and are never read again.
//!
//! A runner keeps them when it reads its value: it reads the `S` into a
//! local and moves `head` past the entry (clearing the buffer if that was
//! the last one) before anything else runs, so
//! `H::run` (which may push, reallocate, or run the queue itself) sees a
//! queue that satisfies both again and holds no pointer into it.

#![allow(unsafe_code)]

use std::marker::PhantomData;
use std::mem::{MaybeUninit, size_of};
use std::ptr;

/// What owns a queue and runs its values: `App` for signals, a test host
/// in the unit tests.
pub(crate) trait Host: Sized + 'static {
    fn queue(&mut self) -> &mut Queue<Self>;
    /// Run `value`, queued for signal slot `slot`.
    fn run<S: 'static>(&mut self, slot: u32, value: S);
}

/// What a runner is called for: run the value through its host, or drop
/// it unrun because the queue itself is being dropped.
enum Mode<'a, H> {
    Run(&'a mut H),
    Drop(&'a mut Queue<H>),
}

/// The first field of every entry: reads the entry's value at `at` (the
/// byte offset just past the slot), moves `head` past it, then runs it
/// for `slot` or drops it.
///
/// # Safety
///
/// `at` must be the value offset of the entry at the queue's `head`, and
/// that entry must have been written by `push::<S>` for the `S` this
/// runner was instantiated with.
type Runner<H> = unsafe fn(Mode<'_, H>, slot: u32, at: usize);

const RUNNER: usize = size_of::<usize>();
const SLOT: usize = size_of::<u32>();
const HEADER: usize = RUNNER + SLOT;

const _: () = assert!(size_of::<Runner<()>>() == RUNNER);

/// Entries back to back: `[runner][slot: u32][value bytes]`, unaligned.
/// See the module docs for the invariants every method keeps.
pub(crate) struct Queue<H> {
    buf: Vec<MaybeUninit<u8>>,
    /// Offset of the oldest entry not yet read out.
    head: usize,
    marker: PhantomData<Marker<H>>,
}

/// `fn(&mut H)`: the queue runs values into an `H`. `*const ()`: not
/// `Send` or `Sync`, since entries may hold any `'static` value, `Rc`
/// included, and nothing in the bytes says so to the compiler.
type Marker<H> = (fn(&mut H), *const ());

impl<H: Host> Queue<H> {
    pub fn new() -> Self {
        Queue {
            buf: Vec::new(),
            head: 0,
            marker: PhantomData,
        }
    }

    /// Queue `value` for slot `slot`, behind everything already queued.
    pub fn push<S: 'static>(&mut self, slot: u32, value: S) {
        let runner: Runner<H> = runner::<H, S>;
        let len = self.buf.len();
        let size = HEADER + size_of::<S>();
        self.buf.reserve(size);
        // SAFETY: `reserve` made room for `size` bytes past `len`, so all
        // three writes land inside the allocation; `write_unaligned`
        // needs no alignment. Nothing between the writes and `set_len`
        // can panic, so the length never covers bytes left unwritten,
        // and `value` is moved into the buffer exactly once. The entry
        // pairs `runner::<H, S>` with an `S`, which keeps invariant 2.
        unsafe {
            let dst = self.buf.as_mut_ptr().add(len).cast::<u8>();
            ptr::write_unaligned(dst.cast::<Runner<H>>(), runner);
            ptr::write_unaligned(dst.add(RUNNER).cast::<u32>(), slot);
            ptr::write_unaligned(dst.add(HEADER).cast::<S>(), value);
            self.buf.set_len(len + size);
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Run the oldest entry through `H::run`. When none is left, return
    /// false. The buffer was already cleared, keeping its capacity, when
    /// its last entry was read out (invariant 1), so this is one check.
    #[inline]
    pub fn run_next(host: &mut H) -> bool {
        let q = host.queue();
        if q.is_empty() {
            return false;
        }
        let (runner, slot, at) = q.header();
        // SAFETY: `header` read the runner of the entry at `head`, and
        // `at` is that entry's value offset; by invariant 2 the runner
        // matches the value's type.
        unsafe { runner(Mode::Run(host), slot, at) };
        true
    }
}

impl<H> Queue<H> {
    /// The runner and slot of the entry at `head`, and the offset of its
    /// value. The queue must not be empty.
    fn header(&self) -> (Runner<H>, u32, usize) {
        assert!(self.head + HEADER <= self.buf.len());
        // SAFETY: by invariant 2 a whole entry starts at `head`, and the
        // assert keeps both reads inside `buf`. Its first bytes are a
        // `Runner<H>` and a `u32` written by `push` with
        // `write_unaligned`, read back the same way.
        unsafe {
            let src = self.buf.as_ptr().add(self.head).cast::<u8>();
            let runner = ptr::read_unaligned(src.cast::<Runner<H>>());
            let slot = ptr::read_unaligned(src.add(RUNNER).cast::<u32>());
            (runner, slot, self.head + HEADER)
        }
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.buf.capacity()
    }
}

impl<H> Drop for Queue<H> {
    /// Drop what is still queued, in send order, without running it.
    fn drop(&mut self) {
        while !self.buf.is_empty() {
            let (runner, slot, at) = self.header();
            // SAFETY: as in `run_next`: `at` is the value offset of the
            // entry at `head`, whose runner matches its type.
            unsafe { runner(Mode::Drop(self), slot, at) };
        }
    }
}

/// The runner for `S`: read the `S` at `at` into a local, move `head` past
/// it, then hand it to `H::run` or drop it.
///
/// # Safety
///
/// As [`Runner`]: `at` is the value offset of the entry at `head`, and
/// that entry was written by `push::<S>`.
unsafe fn runner<H: Host, S: 'static>(mut mode: Mode<'_, H>, slot: u32, at: usize) {
    let q = match mode {
        Mode::Run(ref mut host) => host.queue(),
        Mode::Drop(ref mut q) => &mut **q,
    };
    debug_assert!(at + size_of::<S>() <= q.buf.len());
    // SAFETY: by the caller's contract the `size_of::<S>()` bytes at `at`
    // are inside `buf` and hold an owned `S` written by `push::<S>` with
    // `write_unaligned`. Moving `head` past them in the same step hands
    // ownership to `value`: the bytes are never read again (invariant 2).
    let value = unsafe { ptr::read_unaligned(q.buf.as_ptr().add(at).cast::<S>()) };
    q.head = at + size_of::<S>();
    if q.head == q.buf.len() {
        // The last entry: reset now, keeping the capacity, so an empty
        // queue is an empty buffer (invariant 1). Only bytes already read
        // out are discarded; `MaybeUninit<u8>` has no drop.
        q.buf.clear();
        q.head = 0;
    }
    // `q` is dead from here: `H::run` gets the host with nothing borrowed
    // from or pointing into `buf`.
    match mode {
        Mode::Run(host) => H::run(host, slot, value),
        Mode::Drop(_) => drop(value),
    }
}

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::cell::RefCell;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    use super::{Host, Queue};

    struct H {
        q: Queue<H>,
        log: Vec<String>,
    }

    impl H {
        fn new() -> Self {
            H {
                q: Queue::new(),
                log: Vec::new(),
            }
        }

        fn drain(&mut self) {
            while Queue::run_next(self) {}
        }
    }

    #[derive(Debug, PartialEq)]
    struct Z;

    #[derive(Debug, PartialEq, Clone, Copy)]
    #[repr(align(16))]
    struct A16(u128);

    /// Logs its id into `drops` when dropped.
    struct Tracked {
        id: u32,
        drops: Rc<RefCell<Vec<u32>>>,
    }

    impl Drop for Tracked {
        fn drop(&mut self) {
            self.drops.borrow_mut().push(self.id);
        }
    }

    /// Run `n` pushes `n + 1` while `n + 1 < 200`, with a 64-byte payload.
    struct Chain(u32, [u8; 64]);

    /// Run of id 0 drains the queue itself.
    struct Nest(u32);

    /// Run `0` pushes `Burst(1..=500)`, each with a 64-byte payload, while
    /// whatever was queued behind it is still live.
    struct Burst(u32, [u8; 64]);

    impl Host for H {
        fn queue(&mut self) -> &mut Queue<Self> {
            &mut self.q
        }

        fn run<S: 'static>(&mut self, slot: u32, value: S) {
            let v: &dyn Any = &value;
            let entry = if v.is::<Z>() {
                "Z".to_string()
            } else if let Some(x) = v.downcast_ref::<u8>() {
                format!("u8 {x}")
            } else if let Some(x) = v.downcast_ref::<[u64; 8]>() {
                format!("u64x8 {x:?}")
            } else if let Some(x) = v.downcast_ref::<A16>() {
                format!("A16 {}", x.0)
            } else if let Some(x) = v.downcast_ref::<[u8; 1024]>() {
                let sum: u32 = x.iter().map(|&b| u32::from(b)).sum();
                format!("u8x1024 {} {} {sum}", x[0], x[1023])
            } else if let Some(x) = v.downcast_ref::<Tracked>() {
                if x.id == 2 {
                    panic!("boom on 2");
                }
                format!("T {}", x.id)
            } else if let Some(x) = v.downcast_ref::<Chain>() {
                assert!(x.1.iter().all(|&b| b == x.0 as u8));
                if x.0 + 1 < 200 {
                    let n = x.0 + 1;
                    self.q.push(slot, Chain(n, [n as u8; 64]));
                }
                format!("C {}", x.0)
            } else if let Some(x) = v.downcast_ref::<Burst>() {
                assert!(x.1.iter().all(|&b| b == x.0 as u8));
                if x.0 == 0 {
                    for n in 1..=500u32 {
                        self.q.push(slot, Burst(n, [n as u8; 64]));
                    }
                }
                format!("B {}", x.0)
            } else if let Some(x) = v.downcast_ref::<Nest>() {
                let id = x.0;
                self.log.push(format!("N {id}"));
                if id == 0 {
                    self.drain();
                }
                return;
            } else {
                panic!("unknown type {}", std::any::type_name::<S>());
            };
            self.log.push(format!("{slot}: {entry}"));
        }
    }

    fn tracked(id: u32, drops: &Rc<RefCell<Vec<u32>>>) -> Tracked {
        Tracked {
            id,
            drops: drops.clone(),
        }
    }

    /// Whether `$t: Send` / `$t: Sync`, answered at compile time by
    /// autoref specialisation: the by-value impl applies only when the
    /// bound holds, else method lookup falls back to the `&` impl.
    macro_rules! is {
        ($bound:ident, $t:ty) => {{
            struct Probe<T>(std::marker::PhantomData<T>);
            #[allow(dead_code)]
            trait No {
                fn yes(&self) -> bool {
                    false
                }
            }
            impl<T> No for &Probe<T> {}
            #[allow(dead_code)]
            trait Yes {
                fn yes(&self) -> bool {
                    true
                }
            }
            impl<T: $bound> Yes for Probe<T> {}
            (&Probe::<$t>(std::marker::PhantomData)).yes()
        }};
    }

    #[test]
    fn the_queue_is_neither_send_nor_sync() {
        // The probe itself tells the two apart.
        assert!(is!(Send, u8));
        assert!(!is!(Send, Rc<u8>));
        // A queue can hold any `'static` value, `Rc` included, so it must
        // never cross or be shared between threads, whatever its host.
        assert!(!is!(Send, Queue<()>));
        assert!(!is!(Sync, Queue<()>));
    }

    #[test]
    fn zero_sized_values_run_in_order() {
        let mut h = H::new();
        for slot in 0..3 {
            h.q.push(slot, Z);
        }
        assert!(Queue::run_next(&mut h));
        assert!(Queue::run_next(&mut h));
        assert!(Queue::run_next(&mut h));
        assert!(!Queue::run_next(&mut h));
        assert_eq!(h.log, ["0: Z", "1: Z", "2: Z"]);
        assert!(h.q.is_empty());
    }

    #[test]
    fn values_of_mixed_size_and_alignment_round_trip() {
        let mut h = H::new();
        let big: [u8; 1024] = std::array::from_fn(|i| (i % 251) as u8);
        let sum: u32 = big.iter().map(|&b| u32::from(b)).sum();
        let wide: [u64; 8] = std::array::from_fn(|i| u64::MAX - i as u64);
        let mut want = Vec::new();
        for round in 0..2u32 {
            let base = round * 10;
            h.q.push(base, 1u8);
            want.push(format!("{base}: u8 1"));
            h.q.push(base + 1, wide);
            want.push(format!("{}: u64x8 {wide:?}", base + 1));
            h.q.push(base + 2, A16(u128::MAX - 7));
            want.push(format!("{}: A16 {}", base + 2, u128::MAX - 7));
            h.q.push(base + 3, big);
            want.push(format!("{}: u8x1024 0 {} {sum}", base + 3, big[1023]));
            h.q.push(base + 4, Z);
            want.push(format!("{}: Z", base + 4));
        }
        assert!(!h.q.is_empty());
        h.drain();
        assert_eq!(h.log, want);
    }

    #[test]
    fn queued_values_drop_once_in_send_order_when_the_queue_drops() {
        let drops = Rc::new(RefCell::new(Vec::new()));
        let mut h = H::new();
        for id in 1..=3 {
            h.q.push(0, tracked(id, &drops));
        }
        assert!(drops.borrow().is_empty());
        drop(h);
        assert_eq!(*drops.borrow(), [1, 2, 3]);
    }

    #[test]
    fn a_panic_while_running_drops_that_value_once_and_keeps_the_rest() {
        let drops = Rc::new(RefCell::new(Vec::new()));
        let mut h = H::new();
        for id in 1..=4 {
            h.q.push(7, tracked(id, &drops));
        }
        let mut panics = 0;
        loop {
            match catch_unwind(AssertUnwindSafe(|| Queue::run_next(&mut h))) {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => panics += 1,
            }
        }
        assert_eq!(panics, 1);
        assert_eq!(h.log, ["7: T 1", "7: T 3", "7: T 4"]);
        assert_eq!(*drops.borrow(), [1, 2, 3, 4]);
        drop(h);
        assert_eq!(*drops.borrow(), [1, 2, 3, 4]);
    }

    #[test]
    fn a_panic_mid_queue_leaves_the_rest_for_the_drop() {
        let drops = Rc::new(RefCell::new(Vec::new()));
        let mut h = H::new();
        for id in 1..=4 {
            h.q.push(0, tracked(id, &drops));
        }
        assert!(Queue::run_next(&mut h));
        assert!(catch_unwind(AssertUnwindSafe(|| Queue::run_next(&mut h))).is_err());
        assert_eq!(*drops.borrow(), [1, 2]);
        drop(h);
        assert_eq!(*drops.borrow(), [1, 2, 3, 4]);
    }

    /// Each run is the last entry, so the buffer is cleared before it
    /// pushes the next: this never reallocates (see the test below).
    #[test]
    fn running_may_push_behind_itself() {
        let mut h = H::new();
        h.q.push(5, Chain(0, [0; 64]));
        h.drain();
        let want: Vec<String> = (0..200).map(|n| format!("5: C {n}")).collect();
        assert_eq!(h.log, want);
    }

    /// A run pushes enough to reallocate the buffer several times while
    /// `head > 0` and an entry queued behind it is still live: that entry
    /// moves with the buffer and runs next, then the burst in order.
    #[test]
    fn running_may_reallocate_under_live_entries() {
        let mut h = H::new();
        h.q.push(5, Burst(0, [0; 64]));
        h.q.push(6, 7u8);
        let initial = h.q.capacity();
        h.drain();
        let grown = h.q.capacity();
        assert!(grown > 4 * initial, "grew: {initial} -> {grown}");
        let mut want = vec!["5: B 0".to_string(), "6: u8 7".to_string()];
        want.extend((1..=500).map(|n| format!("5: B {n}")));
        assert_eq!(h.log, want);
    }

    #[test]
    fn a_nested_drain_leaves_the_outer_loop_consistent() {
        let mut h = H::new();
        for id in 0..3 {
            h.q.push(0, Nest(id));
        }
        assert!(Queue::run_next(&mut h));
        assert!(!Queue::run_next(&mut h));
        assert_eq!(h.log, ["N 0", "N 1", "N 2"]);
    }

    #[test]
    fn the_buffer_is_reused() {
        let mut h = H::new();
        h.q.push(1, 9u8);
        h.q.push(2, A16(3));
        h.drain();
        let cap = h.q.capacity();
        assert!(cap > 0);
        h.q.push(3, 4u8);
        assert!(Queue::run_next(&mut h));
        assert!(!Queue::run_next(&mut h));
        assert!(h.q.capacity() >= cap);
        assert_eq!(h.log, ["1: u8 9", "2: A16 3", "3: u8 4"]);
    }
}
