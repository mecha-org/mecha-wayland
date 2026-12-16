#![deny(unsafe_code)]
//! The one place the runner waits.
//!
//! # Model
//!
//! - [`Ring`] is a resource over one io_uring. A module [`Ring::submit`]s
//!   an [`Op`] and names the signal its completion is delivered as:
//!   `submit::<S>` returns a [`Token<S>`] and, in a later [`Ring::turn`],
//!   raises one `S` built from the op's [`Completion`].
//! - Each completion goes only to the type that submitted it: `S`'s
//!   systems see it, nobody else's. Rust privacy is the gate. A private
//!   `S` means no other module can listen; make `S` pub to share it.
//! - A receive's or read's bytes are a [`View`], read through
//!   [`Ring::view`] until the runner waits again; so are a send's own, for
//!   the tail of a short write. A stale view reads empty, never another
//!   op's bytes: copy what must outlive the turn.
//!   The fds a receive got are the completion's: [`Completion::take_fds`]
//!   takes them, once; those nobody takes close when the signal drops. A
//!   send's own fds close when the send completes.
//! - An owner with several ops in flight under one signal type tells
//!   them apart with [`Completion::is`], a plain identity check on the
//!   token.
//! - [`Ring::abandon`] gives an op up: its completion is not delivered.
//!   [`Ring::cancel`] asks the kernel to stop one the owner must see out:
//!   the owner gets its completion, usually `-ECANCELED` (a target
//!   already completed but not yet delivered keeps its real result). The
//!   token `cancel` returns means something only for an old-API target. A
//!   completion already in the batch the current turn is delivering can
//!   still arrive after either: compare with `is`.
//! - [`Ring::turn`] is one pass: [`BeforeWait`] (the last chance to
//!   submit), then block for at least one completion, or, while work is
//!   left ([`App::has_pending_work`]), take only the completions already
//!   in; deliver each, in completion order, as its owner's signal; flush.
//!   The runner [`RingModule`] sets is tick, turn, repeat, until a
//!   [`Stop`] signal.
//! - `BeforeWait` submits and raises nothing. The work left is asked once
//!   its systems are done, so nothing may run after them: a module with
//!   something to raise keeps it, reports it as work left, and raises it
//!   in the next tick.
//! - A blocking turn with no op in flight blocks forever: the Wayland
//!   read is always armed, so an app with `WaylandModule` never waits on
//!   nothing.
//!
//! The broadcast path is deprecated: [`Ring::recvmsg`], [`Ring::sendmsg`],
//! [`Ring::read`], [`Ring::poll`], [`Ring::timeout`] and
//! [`Ring::timeout_boottime`] raise every completion as an [`IoEvent`]
//! that every module sees, and the owner takes its buffers back with
//! [`Ring::finish`]. It still works; migrate with `submit::<S>`.
//!
//! This is the one crate in the workspace that allows unsafe code, in
//! `op.rs` alone: the `msghdr`s the kernel reads and the submission push.
//!
//! # Quick start
//!
//! ```
//! use std::io::Write;
//! use std::os::fd::AsFd;
//! use std::os::unix::net::UnixStream;
//! use app::prelude::*;
//! use ring::prelude::*;
//!
//! // Private: only this module hears its receives.
//! #[derive(Signal)]
//! struct Got(Completion);
//! impl From<Completion> for Got {
//!     fn from(c: Completion) -> Self { Got(c) }
//! }
//!
//! #[derive(Default, Resource)]
//! struct Seen(Vec<u8>);
//! fn on_got(app: &mut App, g: &Got) {
//!     let bytes = app.resource::<Ring>().view(g.0.view()).to_vec();
//!     app.resource_mut::<Seen>().0 = bytes;
//! }
//!
//! let (a, mut b) = UnixStream::pair().unwrap();
//! b.write_all(b"hi").unwrap();
//! let mut app = App::new();
//! app.add_module(RingModule::default()).init_resource::<Seen>().system(on_got);
//! app.resource_mut::<Ring>().submit::<Got>(Op::Recv { fd: a.as_fd(), len: 64, max_fds: 0 });
//! Ring::turn(&mut app);
//! assert_eq!(app.resource::<Seen>().0, b"hi");
//! ```

use std::any::TypeId;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::io;
use std::marker::PhantomData;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::process::ExitCode;
use std::time::Duration;

use app::prelude::*;
use io_uring::IoUring;

mod op;

use op::InFlight;

pub mod prelude {
    #[allow(deprecated)]
    // The deprecated old API's own plumbing: goes with it.
    pub use crate::{
        BeforeWait, Clock, Completed, Completion, IoEvent, Op, Ring, RingModule, Stop, Token, View,
    };
}

/// The name of one submitted op, whose completion is delivered as an
/// `S`. Never reused within a run. The ops of [`Ring::recvmsg`] and its
/// kin are tokens whose completion is an [`IoEvent`].
#[allow(deprecated)]
// The deprecated old API's own plumbing: goes with it.
pub struct Token<S = IoEvent> {
    raw: u64,
    _s: PhantomData<fn() -> S>,
}

impl<S> Token<S> {
    fn new(raw: u64) -> Self {
        Token {
            raw,
            _s: PhantomData,
        }
    }
}

impl Token {
    /// Tests only: a token by number, for a test that wants one the ring
    /// never issued. Never construct one to pass to [`Ring::finish`] in
    /// real code; the ring is the only thing that names its ops.
    pub fn from_raw(raw: u64) -> Self {
        Token::new(raw)
    }
}

// By hand: derived impls would ask the same of `S`, which is only a name.
impl<S> Clone for Token<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for Token<S> {}

impl<S> PartialEq for Token<S> {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl<S> Eq for Token<S> {}

impl<S> Hash for Token<S> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.raw.hash(state);
    }
}

impl<S> fmt::Debug for Token<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Token").field(&self.raw).finish()
    }
}

/// One operation for [`Ring::submit`]. An op on an fd needs the fd open
/// until its completion is delivered.
#[non_exhaustive]
pub enum Op<'fd> {
    /// Receive at most `len` bytes from a socket, with room for `max_fds`
    /// passed fds.
    Recv {
        fd: BorrowedFd<'fd>,
        len: usize,
        max_fds: usize,
    },
    /// Read at most `len` bytes from an fd that is not a socket, such as
    /// a pipe or inotify.
    Read { fd: BorrowedFd<'fd>, len: usize },
    /// Send `bytes` with `fds` attached. The ring drops the fds once the
    /// send completes. The completion's [`View`] holds the bytes, as a
    /// receive's holds what it got. `result` is the bytes sent, and may be
    /// short: the rest is `ring.view(c.view())[c.result() as usize..]`, to
    /// send again (copy it before the runner waits).
    Send {
        fd: BorrowedFd<'fd>,
        bytes: Vec<u8>,
        fds: Vec<OwnedFd>,
    },
    /// Watch `fd` once for readiness matching the `poll(2)` mask
    /// `events`; the result is the readiness flags.
    Poll { fd: BorrowedFd<'fd>, events: u32 },
    /// Complete with `-ETIME` after `after`, on `clock`.
    Timeout { after: Duration, clock: Clock },
}

/// The clock a [`Op::Timeout`] runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    /// `CLOCK_MONOTONIC`, which stands still in suspend.
    Monotonic,
    /// `CLOCK_BOOTTIME`, which counts time asleep: for a wait that is
    /// about wall time passing, such as a lockout. Due while asleep, it
    /// completes as the system wakes.
    Boot,
}

/// Where a completion's bytes are, for [`Ring::view`]: valid until the
/// ring's next wait, empty after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    slot: u32,
    generation: u32,
}

impl View {
    /// A view of nothing: no slot has this number.
    const NONE: View = View {
        slot: u32::MAX,
        generation: 0,
    };
}

/// One completion of a [`Ring::submit`]ted op, as its owner's signal
/// carries it: the raw io_uring result (bytes moved, readiness flags, or
/// a negative errno), the bytes received, and the fds that came with
/// them.
pub struct Completion {
    result: i32,
    view: View,
    fds: Cell<Vec<OwnedFd>>,
    /// For [`IoEvent`]s: the op's raw token.
    token: u64,
}

impl Completion {
    /// The raw io_uring result.
    pub fn result(&self) -> i32 {
        self.result
    }

    /// The bytes a receive or read got, or a send's own bytes, for
    /// [`Ring::view`]. Empty for every other op.
    pub fn view(&self) -> View {
        self.view
    }

    /// The fds a receive got. The first call takes them; later calls get
    /// none. Those nobody takes close when the completion drops.
    pub fn take_fds(&self) -> Vec<OwnedFd> {
        self.fds.take()
    }

    /// Whether this completion answers `token`: for an owner with several
    /// ops under one signal type, and for one that re-armed, cancelled or
    /// abandoned an op whose completion was already on its way. A plain
    /// identity check on the raw token.
    pub fn is<S>(&self, token: Token<S>) -> bool {
        self.token == token.raw
    }
}

impl Completion {
    /// An old-API op's completion: the result alone, its buffers left for
    /// [`Ring::finish`].
    fn shell(token: u64, result: i32) -> Self {
        Completion {
            result,
            view: View::NONE,
            fds: Cell::new(Vec::new()),
            token,
        }
    }
}

impl fmt::Debug for Completion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fds = self.fds.take();
        let count = fds.len();
        self.fds.set(fds);
        f.debug_struct("Completion")
            .field("result", &self.result)
            .field("fds", &count)
            .finish()
    }
}

/// Whether `Token<S>` is an old-API token: [`IoEvent`] is no
/// `From<Completion>`, so no [`Ring::submit`]ted op is delivered as one.
#[allow(deprecated)]
// The deprecated old API's own plumbing: goes with it.
fn is_io_event<S: 'static>() -> bool {
    TypeId::of::<S>() == TypeId::of::<IoEvent>()
}

/// What a completion is handed to: raise it as its owner's signal.
type Deliver = fn(&mut App, Completion);

fn deliver_as<S: Signal + From<Completion>>(app: &mut App, c: Completion) {
    app.signal(S::from(c));
}

#[allow(deprecated)]
// The deprecated old API's own plumbing: goes with it.
fn deliver_io_event(app: &mut App, c: Completion) {
    app.signal(IoEvent {
        token: Token::new(c.token),
        result: c.result,
    });
}

/// One op in flight, or, for the old API, one completed and not yet
/// finished.
struct Entry {
    op: Box<InFlight>,
    deliver: Deliver,
    /// Kept after its completion for [`Ring::finish`]; otherwise it
    /// leaves `ops` as it completes.
    finishable: bool,
}

/// One completion on its way to its owner.
struct Ready {
    deliver: Deliver,
    completion: Completion,
    /// An old-API completion: [`Ring::wait`] and [`Ring::ready`] return
    /// it as an [`IoEvent`].
    io_event: bool,
}

/// One completion of a deprecated old-API op, broadcast to every module.
/// `result` is the raw io_uring result: bytes moved, readiness flags for
/// a poll, or a negative errno. Use [`Ring::submit`] and a signal of your
/// own instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Signal)]
#[deprecated(note = "use Ring::submit::<S>; see the ring crate docs")]
pub struct IoEvent {
    pub token: Token,
    pub result: i32,
}

/// The last chance to submit before the runner blocks. Its systems
/// submit and raise nothing: what they have to raise waits for the next
/// tick, as work left.
#[derive(Debug, Clone, Copy, Signal)]
pub struct BeforeWait;

/// End the loop after this turn, and how: [`App::run`] returns it as the
/// process's exit code. A failure stands over a success raised in the
/// same turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Signal)]
pub enum Stop {
    Success,
    Failure,
}

impl From<Stop> for ExitCode {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Success => ExitCode::SUCCESS,
            Stop::Failure => ExitCode::FAILURE,
        }
    }
}

/// What a deprecated old-API op gives back when it is [`Ring::finish`]ed.
#[derive(Debug)]
#[deprecated(note = "use Ring::submit::<S>; see the ring crate docs")]
pub struct Completed {
    pub buf: Vec<u8>,
    pub fds: Vec<OwnedFd>,
}

/// The most buffers [`Ring`]'s pool keeps for the next receives and
/// reads; one more is dropped.
const POOL_MAX: usize = 32;

/// The largest buffer the pool keeps, in bytes: a bigger one is dropped
/// rather than held for a rare large op.
const POOL_BUF_MAX: usize = 64 * 1024;

/// Keep `buf`, emptied, for a later receive or read, unless the pool is
/// full or `buf` is too big (or has no room at all) to be worth keeping.
fn pool_keep(pool: &mut Vec<Vec<u8>>, mut buf: Vec<u8>) {
    let capacity = buf.capacity();
    if capacity == 0 || capacity > POOL_BUF_MAX || pool.len() >= POOL_MAX {
        return;
    }
    buf.clear();
    pool.push(buf);
}

/// The io_uring, every op in flight, and the bytes of the completions
/// delivered since the last wait. An op on an fd goes to the kernel as
/// it is made, which takes its own hold on the file; the submitter keeps
/// the fd open until the op's completion is delivered. A
/// [`Ring::submit`]ted op leaves the ring as it completes: its bytes stay
/// behind a [`View`] until the next wait. A deprecated old-API op holds
/// its buffers until [`Ring::finish`].
///
/// Dropping the ring cancels every op still in flight and drains its
/// completions before the ring, and the boxed ops the kernel may still be
/// writing into, are freed.
#[derive(Resource)]
pub struct Ring {
    uring: IoUring,
    ops: HashMap<u64, Entry>,
    next: u64,
    /// Completions not yet delivered, in completion order.
    ready: Vec<Ready>,
    /// The bytes of delivered completions, by [`View`] slot, each with
    /// its generation: until the next wait.
    slab: Vec<(u32, Vec<u8>)>,
    /// Slab slots free for reuse.
    free: Vec<u32>,
    /// Slab slots in use.
    taken: Vec<u32>,
    /// Empty buffers for the next receives and reads: at most
    /// `POOL_MAX`, none bigger than `POOL_BUF_MAX`.
    pool: Vec<Vec<u8>>,
    /// Ops in flight that nobody owns any more, the abandoned ones and the
    /// cancels sent for them: finished here as they complete, unsignalled.
    abandoned: HashSet<u64>,
    /// Scratch for [`Ring::completions`]: empty between calls.
    cqes: Vec<(u64, i32)>,
    stopped: Option<Stop>,
}

impl Ring {
    /// An io_uring with `entries` submission slots.
    ///
    /// # Panics
    ///
    /// If the kernel refuses the ring.
    pub fn new(entries: u32) -> Self {
        Ring {
            uring: IoUring::new(entries).expect("io_uring setup"),
            ops: HashMap::new(),
            next: 1,
            ready: Vec::new(),
            slab: Vec::new(),
            free: Vec::new(),
            taken: Vec::new(),
            pool: Vec::new(),
            abandoned: HashSet::new(),
            cqes: Vec::new(),
            stopped: None,
        }
    }

    /// Receive into `buf`'s whole capacity (give it `Vec::with_capacity`),
    /// with room for `max_fds` passed fds. On finish, `buf` holds the
    /// bytes received and `fds` the fds that came with them.
    #[deprecated(note = "use Ring::submit::<S>; see the ring crate docs")]
    pub fn recvmsg(&mut self, fd: BorrowedFd<'_>, buf: Vec<u8>, max_fds: usize) -> Token {
        let len = buf.capacity();
        Token::new(self.submit_with(Op::Recv { fd, len, max_fds }, buf, deliver_io_event, true))
    }

    /// Read into `buf`'s capacity from a non-socket fd, such as inotify.
    #[deprecated(note = "use Ring::submit::<S>; see the ring crate docs")]
    pub fn read(&mut self, fd: BorrowedFd<'_>, buf: Vec<u8>) -> Token {
        let len = buf.capacity();
        Token::new(self.submit_with(Op::Read { fd, len }, buf, deliver_io_event, true))
    }

    /// Send `buf` with `fds` attached. On finish, both come back so the
    /// caller can reuse the buffer and drop the fds.
    #[deprecated(note = "use Ring::submit::<S>; see the ring crate docs")]
    pub fn sendmsg(&mut self, fd: BorrowedFd<'_>, buf: Vec<u8>, fds: Vec<OwnedFd>) -> Token {
        let op = Op::Send {
            fd,
            bytes: buf,
            fds,
        };
        Token::new(self.submit_with(op, Vec::new(), deliver_io_event, true))
    }

    /// A completion after `after`, with result `-ETIME`. Finish it like
    /// any other op; its `Completed` is empty. Dropping the ring cancels
    /// it.
    #[deprecated(note = "use Ring::submit::<S>; see the ring crate docs")]
    pub fn timeout(&mut self, after: Duration) -> Token {
        let op = Op::Timeout {
            after,
            clock: Clock::Monotonic,
        };
        Token::new(self.submit_with(op, Vec::new(), deliver_io_event, true))
    }

    /// [`Ring::timeout`], counting time the system spends asleep: on
    /// `CLOCK_BOOTTIME`, where `timeout` is on `CLOCK_MONOTONIC`, which
    /// stands still in suspend. For a wait that is about wall time passing,
    /// such as a lockout: due while asleep, it completes as the system
    /// wakes.
    #[deprecated(note = "use Ring::submit::<S>; see the ring crate docs")]
    pub fn timeout_boottime(&mut self, after: Duration) -> Token {
        let op = Op::Timeout {
            after,
            clock: Clock::Boot,
        };
        Token::new(self.submit_with(op, Vec::new(), deliver_io_event, true))
    }

    /// Watch `fd` once for readiness matching the `poll(2)` mask `events`.
    ///
    /// The matching [`IoEvent`]'s `result` contains readiness flags on success
    /// or a negative errno on failure. [`Ring::finish`] returns empty buffers.
    ///
    /// No bytes are read or written. Keep `fd` open until the operation is
    /// finished; submit another poll to watch for readiness again.
    #[deprecated(note = "use Ring::submit::<S>; see the ring crate docs")]
    pub fn poll(&mut self, fd: BorrowedFd<'_>, events: u32) -> Token {
        Token::new(self.submit_with(Op::Poll { fd, events }, Vec::new(), deliver_io_event, true))
    }

    /// Ask the kernel to cancel `target`. The target completes to its
    /// owner as any op does, usually with `-ECANCELED`; one already
    /// completed but not yet delivered keeps its real result. For an
    /// owner that must see the target out (it holds what the op uses),
    /// not one that just stops caring: that is [`Ring::abandon`].
    ///
    /// The token returned means something only for an old-API target (a
    /// `Token<IoEvent>`): the cancel completes as an [`IoEvent`] under it,
    /// and the caller finishes both. A [`Ring::submit`]ted target's
    /// cancel completes silently: its owner hears only the target.
    ///
    /// A completion already in the batch a turn is delivering (cancelled
    /// by a system of that turn) arrives as it is, with its real result:
    /// an owner that re-arms compares with [`Completion::is`].
    pub fn cancel<S: 'static>(&mut self, target: Token<S>) -> Token {
        let cancel = self.push_op(-1, InFlight::cancel(target.raw), deliver_io_event, true);
        if !is_io_event::<S>() {
            self.abandoned.insert(cancel);
        }
        Token::new(cancel)
    }

    /// Give `token`'s op up: the ring finishes it, and its owner forgets
    /// the token. One still in flight is cancelled, and neither its
    /// completion nor the cancel's is signalled; its buffers and fds are
    /// dropped once the kernel is done with them. One completed already is
    /// finished now: an [`IoEvent`] for it still on its way finds no owner.
    /// A [`Ring::submit`]ted op completed and not yet delivered is never
    /// delivered: its signal is not raised, its fds close. A completion
    /// already in the batch a turn is delivering (abandoned by a system of
    /// that turn) can still arrive after `abandon`: an owner that re-arms
    /// or abandons compares with [`Completion::is`], as an old-API owner
    /// compares an [`IoEvent`]'s token. A token finished or unknown does
    /// nothing.
    pub fn abandon<S: 'static>(&mut self, token: Token<S>) {
        match self.ops.get(&token.raw).map(|e| e.op.result.is_some()) {
            None if !is_io_event::<S>() => {
                // Completed, and maybe still on its way in `ready`.
                self.ready
                    .retain(|r| r.io_event || r.completion.token != token.raw);
            }
            None => {}
            Some(true) => {
                self.ops.remove(&token.raw);
            }
            Some(false) => {
                self.abandoned.insert(token.raw);
                let cancel = self.push_op(-1, InFlight::cancel(token.raw), deliver_io_event, true);
                self.abandoned.insert(cancel);
            }
        }
    }

    /// Submit `op`; its completion is delivered to its owner as an `S`,
    /// once, in a [`Ring::turn`]. A receive's or read's bytes, or a send's
    /// own, are behind the completion's [`View`] until the next wait; the
    /// fds a receive got are the completion's to take.
    pub fn submit<S>(&mut self, op: Op<'_>) -> Token<S>
    where
        S: Signal + From<Completion>,
    {
        let buf = match op {
            Op::Recv { len, .. } | Op::Read { len, .. } => self.buffer(len),
            _ => Vec::new(),
        };
        Token::new(self.submit_with(op, buf, deliver_as::<S>, false))
    }

    /// The bytes behind `view`: empty once the ring has waited again, and
    /// for a view of no bytes.
    pub fn view(&self, view: View) -> &[u8] {
        match self.slab.get(view.slot as usize) {
            Some((generation, buf)) if *generation == view.generation => buf,
            _ => &[],
        }
    }

    /// An empty buffer with room for `len` bytes: the smallest recycled
    /// one big enough, if any.
    fn buffer(&mut self, len: usize) -> Vec<u8> {
        let best = self
            .pool
            .iter()
            .enumerate()
            .filter(|(_, b)| b.capacity() >= len)
            .min_by_key(|(_, b)| b.capacity())
            .map(|(i, _)| i);
        match best {
            Some(i) => self.pool.swap_remove(i),
            None => Vec::with_capacity(len),
        }
    }

    /// `op` into the kernel, receiving or reading into `buf`; its
    /// completion goes to `deliver`, and stays for [`Ring::finish`] when
    /// `finishable`.
    ///
    /// An op on an fd goes into the kernel now, while the fd is the
    /// submitter's: the kernel takes the file then, so a close later (an
    /// owner dropped before the ring) can't send the op to whatever reuses
    /// the number. If this fails, the op goes with the next submit. Ops on
    /// no fd wait for the next submit anyway.
    fn submit_with(&mut self, op: Op<'_>, buf: Vec<u8>, deliver: Deliver, finishable: bool) -> u64 {
        let fd = match &op {
            Op::Recv { fd, .. }
            | Op::Read { fd, .. }
            | Op::Send { fd, .. }
            | Op::Poll { fd, .. } => Some(fd.as_raw_fd()),
            Op::Timeout { .. } => None,
        };
        let token = self.push_op(
            fd.unwrap_or(-1),
            InFlight::from_op(op, buf),
            deliver,
            finishable,
        );
        if fd.is_some() {
            let _ = self.uring.submit();
        }
        token
    }

    fn push_op(
        &mut self,
        fd: RawFd,
        mut op: Box<InFlight>,
        deliver: Deliver,
        finishable: bool,
    ) -> u64 {
        let token = self.next;
        self.next += 1;
        let entry = op.entry(fd).user_data(token);
        self.ops.insert(
            token,
            Entry {
                op,
                deliver,
                finishable,
            },
        );
        op::push(&mut self.uring, entry);
        token
    }

    /// Take the op's buffers after its `IoEvent`. `None` if the token is
    /// not an op of this ring or was finished already.
    #[deprecated(note = "use Ring::submit::<S>; see the ring crate docs")]
    #[allow(deprecated)]
    // The deprecated old API's own plumbing: goes with it.
    pub fn finish(&mut self, token: Token) -> Option<Completed> {
        let entry = self.ops.get(&token.raw)?;
        if !entry.finishable {
            return None;
        }
        entry.op.result?;
        Some(self.ops.remove(&token.raw).unwrap().op.complete())
    }

    /// Whether a [`Stop`] signal has been seen; the runner ends the loop
    /// at the next check.
    pub fn is_stopped(&self) -> bool {
        self.stopped.is_some()
    }

    /// How the loop is to end, once a [`Stop`] was seen: a failure, if any
    /// said so.
    pub fn stopped(&self) -> Option<Stop> {
        self.stopped
    }

    /// Submit and block for at least one completion; return every
    /// completion of the old API's ops, in completion order. `EINTR` is
    /// retried. A [`Ring::submit`]ted op's completion is no [`IoEvent`]:
    /// it waits for the next [`Ring::turn`] to be delivered.
    ///
    /// Called from a system in the middle of a turn, it may recycle the
    /// views of completions that turn has not delivered yet: they then
    /// read empty.
    ///
    /// # Panics
    ///
    /// If the kernel refuses `submit_and_wait` with anything other than
    /// `EINTR`: the ring is then in a state no caller can recover from,
    /// and a wait that returned no completion would spin the runner.
    #[allow(deprecated)]
    // The deprecated old API's own plumbing: goes with it.
    pub fn wait(&mut self) -> Vec<IoEvent> {
        self.wait_in();
        self.io_events()
    }

    /// Submit, and return the old API's completions already in without
    /// waiting for any, in completion order. `EINTR` is retried. As in
    /// [`Ring::wait`], a [`Ring::submit`]ted op's completion waits for the
    /// next turn.
    ///
    /// Called from a system in the middle of a turn, it may recycle the
    /// views of completions that turn has not delivered yet: they then
    /// read empty.
    ///
    /// # Panics
    ///
    /// If the kernel refuses `submit` with anything other than `EINTR`,
    /// as [`Ring::wait`] does.
    #[allow(deprecated)]
    // The deprecated old API's own plumbing: goes with it.
    pub fn ready(&mut self) -> Vec<IoEvent> {
        self.ready_in();
        self.io_events()
    }

    /// The old API's completions out of `ready`, as `IoEvent`s; the rest
    /// stay.
    #[allow(deprecated)]
    // The deprecated old API's own plumbing: goes with it.
    fn io_events(&mut self) -> Vec<IoEvent> {
        let mut out = Vec::new();
        self.ready.retain(|r| {
            if r.io_event {
                out.push(IoEvent {
                    token: Token::new(r.completion.token),
                    result: r.completion.result,
                });
            }
            !r.io_event
        });
        out
    }

    /// [`Ring::wait`], into `ready`.
    fn wait_in(&mut self) {
        self.recycle();
        loop {
            match self.uring.submit_and_wait(1) {
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => panic!("io_uring submit_and_wait: {e}"),
            }
        }
        self.completions();
    }

    /// [`Ring::ready`], into `ready`.
    fn ready_in(&mut self) {
        self.recycle();
        loop {
            match self.uring.submit() {
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => panic!("io_uring submit: {e}"),
            }
        }
        self.completions();
    }

    /// Free every slab slot in use, but those of completions still to be
    /// delivered: their views go stale, their buffers to the pool.
    fn recycle(&mut self) {
        let Ring {
            slab,
            free,
            taken,
            pool,
            ready,
            ..
        } = self;
        taken.retain(|&slot| {
            if ready.iter().any(|r| r.completion.view.slot == slot) {
                return true;
            }
            let (generation, buf) = &mut slab[slot as usize];
            *generation = generation.wrapping_add(1);
            pool_keep(pool, std::mem::take(buf));
            free.push(slot);
            false
        });
    }

    /// `buf` in a slab slot, behind the returned view.
    fn store(&mut self, buf: Vec<u8>) -> View {
        let slot = match self.free.pop() {
            Some(slot) => {
                self.slab[slot as usize].1 = buf;
                slot
            }
            None => {
                self.slab.push((0, buf));
                (self.slab.len() - 1) as u32
            }
        };
        self.taken.push(slot);
        View {
            slot,
            generation: self.slab[slot as usize].0,
        }
    }

    /// Every completion in the queue, onto `ready`. An old-API op stays
    /// for [`Ring::finish`] and its completion is an empty shell; any
    /// other op leaves `ops` now, its bytes into the slab and its fds into
    /// the completion.
    #[allow(deprecated)]
    // The deprecated old API's own plumbing: goes with it.
    fn completions(&mut self) {
        // Collected first: storing needs `self` while the queue borrows it.
        // Into a scratch list kept on the ring, so a turn allocates nothing.
        let mut cqes = std::mem::take(&mut self.cqes);
        cqes.extend(
            self.uring
                .completion()
                .map(|cqe| (cqe.user_data(), cqe.result())),
        );
        for (token, result) in cqes.drain(..) {
            if self.abandoned.remove(&token) {
                // The result marks the op completed, so dropping it closes
                // the fds a receive got.
                if let Some(mut e) = self.ops.remove(&token) {
                    e.op.result = Some(result);
                }
                continue;
            }
            let Some(entry) = self.ops.get_mut(&token) else {
                // No op of ours (any more): an `IoEvent`, as it always was.
                self.ready.push(Ready {
                    deliver: deliver_io_event,
                    completion: Completion::shell(token, result),
                    io_event: true,
                });
                continue;
            };
            entry.op.result = Some(result);
            let deliver = entry.deliver;
            if entry.finishable {
                self.ready.push(Ready {
                    deliver,
                    completion: Completion::shell(token, result),
                    io_event: true,
                });
                continue;
            }
            let op = self.ops.remove(&token).unwrap().op;
            let receives = op.receives();
            let sends = op.sends();
            let Completed { buf, fds } = op.complete();
            // A send's bytes are its view too: the owner of a short write
            // finds the tail there.
            let view = if receives || sends {
                self.store(buf)
            } else {
                pool_keep(&mut self.pool, buf);
                View::NONE
            };
            self.ready.push(Ready {
                deliver,
                completion: Completion {
                    result,
                    view,
                    // A send's fds are the sender's own: they drop here,
                    // as the send completes.
                    fds: Cell::new(if receives { fds } else { Vec::new() }),
                    token,
                },
                io_event: false,
            });
        }
        self.cqes = cqes;
    }
}

impl Ring {
    /// Every token still in flight, in no particular order.
    fn pending(&self) -> Vec<u64> {
        self.ops
            .iter()
            .filter(|(_, e)| e.op.result.is_none())
            .map(|(&token, _)| token)
            .collect()
    }

    /// Give up on the drain: hand every op still in flight to the
    /// allocator's void rather than freeing memory the kernel may still
    /// write into. Closing the ring fd does not synchronously stop an
    /// op in flight, so freeing its buffers, iovec and msghdr would be a
    /// use-after-free. Finished ops stay in `ops` and drop normally, so
    /// the fds they hold still close. A leak on a path that should never
    /// run is sound; a write into freed memory is not.
    fn leak_pending(&mut self) {
        for token in self.pending() {
            if let Some(e) = self.ops.remove(&token) {
                let _ = Box::leak(e.op);
            }
        }
    }
}

impl Drop for Ring {
    /// Cancels every op still in flight and drains its completion before
    /// the boxed ops (the receive buffers, iovecs and msghdrs the kernel
    /// may still be writing into) are freed. Never panics: a submission
    /// or a `submit_and_wait` failing for any reason other than `EINTR`
    /// ends the drain, and every op still in flight is leaked rather
    /// than freed under the kernel.
    fn drop(&mut self) {
        if self.ops.is_empty() {
            return;
        }
        for token in self.pending() {
            if op::try_push(&mut self.uring, op::cancel_entry(token)).is_err() {
                self.leak_pending();
                return;
            }
        }
        while self.ops.values().any(|e| e.op.result.is_none()) {
            match self.uring.submit_and_wait(1) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.leak_pending();
                    return;
                }
            }
            for cqe in self.uring.completion() {
                let token = cqe.user_data();
                let result = cqe.result();
                if let Some(e) = self.ops.get_mut(&token) {
                    e.op.result = Some(result);
                }
            }
        }
    }
}

impl Ring {
    /// One turn: signal [`BeforeWait`] and flush; submit, then block for
    /// at least one completion, or, while work is left
    /// ([`App::has_pending_work`]) or a completion is still to be
    /// delivered, take only the completions already in; deliver each
    /// completion, in completion order, as its owner's signal (an
    /// [`IoEvent`] for the old API's ops); flush. A blocking turn with no
    /// op in flight blocks forever.
    pub fn turn(app: &mut App) {
        app.signal(BeforeWait);
        app.flush();
        let busy = app.has_pending_work();
        let mut ready = {
            let mut ring = app.resource_mut::<Ring>();
            if busy || !ring.ready.is_empty() {
                ring.ready_in();
            } else {
                ring.wait_in();
            }
            std::mem::take(&mut ring.ready)
        };
        for r in ready.drain(..) {
            (r.deliver)(app, r.completion);
        }
        app.flush();
        let mut ring = app.resource_mut::<Ring>();
        if ring.ready.is_empty() {
            ring.ready = ready;
        }
    }
}

fn on_stop(app: &mut App, stop: &Stop) {
    let mut ring = app.resource_mut::<Ring>();
    ring.stopped = ring.stopped.max(Some(*stop));
}

/// Tick, turn, and stop when told. The runner every presentation module
/// relies on: a tick per turn, and a turn blocks only when no work is left
/// ([`App::has_pending_work`]), so what a tick leaves after its drains or
/// its flushes gets the next tick at once, with whatever I/O is ready.
/// Stops after a turn or after a tick that raised [`Stop`] — a tick-time
/// stop must not fall into the turn's block, which waits for a completion
/// that an app on its way out may never get. Returns the stop's exit
/// code.
fn run(mut app: App) -> ExitCode {
    loop {
        app.tick();
        if let Some(stop) = app.resource::<Ring>().stopped() {
            return stop.into();
        }
        Ring::turn(&mut app);
        if let Some(stop) = app.resource::<Ring>().stopped() {
            return stop.into();
        }
    }
}

/// Inserts [`Ring`] and sets the runner. Installs first among the
/// platform modules; a second runner-setting module panics.
pub struct RingModule {
    /// Submission slots. 64 by default.
    pub entries: u32,
}

impl Default for RingModule {
    fn default() -> Self {
        RingModule { entries: 64 }
    }
}

impl Module for RingModule {
    fn install(self, app: &mut App) {
        app.insert_resource(Ring::new(self.entries));
        app.system(on_stop).set_runner(run);
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    use super::*;

    /// Heard by nobody: the test reads the ring, not the completions.
    #[derive(Signal)]
    struct Sent;

    impl From<Completion> for Sent {
        fn from(_: Completion) -> Self {
            Sent
        }
    }

    #[test]
    fn the_pool_stays_bounded_after_many_sends() {
        let (a, b) = UnixStream::pair().unwrap();
        b.set_nonblocking(true).unwrap();
        let mut app = App::new();
        app.add_module(RingModule::default());
        for round in 0..4 {
            {
                let mut ring = app.resource_mut::<Ring>();
                for i in 0..40 {
                    ring.submit::<Sent>(Op::Send {
                        fd: a.as_fd(),
                        bytes: vec![0; 1 + round * 40 + i],
                        fds: Vec::new(),
                    });
                }
            }
            while !app.resource::<Ring>().ops.is_empty() {
                Ring::turn(&mut app);
            }
            // Keep the peer's queue from filling.
            let mut sink = [0u8; 8192];
            while std::io::Read::read(&mut &b, &mut sink).is_ok_and(|n| n > 0) {}
        }
        // A wait recycles the last round's views.
        app.resource_mut::<Ring>().submit::<Sent>(Op::Timeout {
            after: Duration::from_millis(1),
            clock: Clock::Monotonic,
        });
        Ring::turn(&mut app);
        let ring = app.resource::<Ring>();
        assert!(!ring.pool.is_empty(), "the sends' buffers were recycled");
        // The ruling's number, not `POOL_MAX`: the test holds the bound.
        assert!(ring.pool.len() <= 32, "{} pooled", ring.pool.len());
    }

    #[test]
    fn the_pool_drops_a_buffer_too_big_to_keep() {
        let mut pool = Vec::new();
        pool_keep(&mut pool, Vec::with_capacity(POOL_BUF_MAX + 1));
        pool_keep(&mut pool, Vec::new());
        assert!(pool.is_empty());
        pool_keep(&mut pool, Vec::with_capacity(POOL_BUF_MAX));
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn a_buffer_is_the_smallest_pooled_one_big_enough() {
        let mut ring = Ring::new(8);
        for capacity in [4096, 128, 1024, 64] {
            pool_keep(&mut ring.pool, Vec::with_capacity(capacity));
        }
        let buf = ring.buffer(100);
        assert!((128..1024).contains(&buf.capacity()), "{}", buf.capacity());
        assert_eq!(ring.pool.len(), 3);
        // None big enough: a new one, the pool untouched.
        assert!(ring.buffer(8192).capacity() >= 8192);
        assert_eq!(ring.pool.len(), 3);
    }
}
