#![deny(unsafe_code)]
//! The one place the runner waits.
//!
//! # Model
//!
//! - [`Ring`] is a resource over one io_uring. A module submits a typed
//!   op, [`Ring::recvmsg`], [`Ring::sendmsg`], [`Ring::read`],
//!   [`Ring::timeout`] or [`Ring::poll`], and gets a [`Token`].
//!   The ring owns the op's buffers until [`Ring::finish`] gives them
//!   back as a [`Completed`]; the submitter keeps the fd open until then.
//! - Every completion is one [`IoEvent`] signal. The module that owns
//!   the token finishes it; every other module ignores it. An op its owner
//!   no longer wants (a timeout made moot) is [`Ring::abandon`]ed: the
//!   ring finishes it, and its owner forgets the token.
//! - [`Ring::turn`] is one pass: [`BeforeWait`] (the last chance to
//!   submit), then block for at least one completion, or, while work is
//!   left ([`App::has_pending_work`]), take only the completions already
//!   in; one `IoEvent` each, flush. The runner [`RingModule`] sets is
//!   tick, turn, repeat, until a [`Stop`] signal.
//! - `BeforeWait` submits and raises nothing. The work left is asked once
//!   its systems are done, so nothing may run after them: a module with
//!   something to raise keeps it, reports it as work left, and raises it
//!   in the next tick.
//! - A blocking turn with no op in flight blocks forever: the Wayland
//!   read is always armed, so an app with `WaylandModule` never waits on
//!   nothing.
//!
//! This is the one crate in the workspace that allows unsafe code, in
//! `op.rs` alone: the `msghdr`s the kernel reads and the submission push.
//!
//! # Quick start
//!
//! ```
//! use std::os::fd::AsFd;
//! use std::os::unix::net::UnixStream;
//! use app::prelude::*;
//! use ring::prelude::*;
//!
//! #[derive(Default)]
//! struct Seen(Vec<IoEvent>);
//! impl Resource for Seen {}
//! fn note(app: &mut App, e: &IoEvent) { app.resource_mut::<Seen>().0.push(*e); }
//!
//! let (a, _b) = UnixStream::pair().unwrap();
//! let mut app = App::new();
//! app.add_module(RingModule::default()).init_resource::<Seen>().system(note);
//! let token = app.resource_mut::<Ring>().sendmsg(a.as_fd(), b"hi".to_vec(), vec![]);
//! Ring::turn(&mut app);
//! assert_eq!(app.resource::<Seen>().0[0].token, token);
//! let done = app.resource_mut::<Ring>().finish(token).unwrap();
//! assert_eq!(done.buf, b"hi");
//! ```

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::process::ExitCode;
use std::time::Duration;

use app::prelude::*;
use io_uring::IoUring;

mod op;

use op::Op;

pub mod prelude {
    pub use crate::{BeforeWait, Completed, IoEvent, Ring, RingModule, Stop, Token};
}

/// The name of one submitted op. Never reused within a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Token(u64);

impl Token {
    /// Tests only: a token by number, for a test that wants one the ring
    /// never issued. Never construct one to pass to [`Ring::finish`] in
    /// real code; the ring is the only thing that names its ops.
    pub fn from_raw(raw: u64) -> Self {
        Token(raw)
    }
}

/// One completion. `result` is the raw io_uring result: bytes moved,
/// readiness flags for a poll, or a negative errno.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoEvent {
    pub token: Token,
    pub result: i32,
}
impl Signal for IoEvent {}

/// The last chance to submit before the runner blocks. Its systems
/// submit and raise nothing: what they have to raise waits for the next
/// tick, as work left.
#[derive(Debug, Clone, Copy)]
pub struct BeforeWait;
impl Signal for BeforeWait {}

/// End the loop after this turn, and how: [`App::run`] returns it as the
/// process's exit code. A failure stands over a success raised in the
/// same turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stop {
    Success,
    Failure,
}
impl Signal for Stop {}

impl From<Stop> for ExitCode {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Success => ExitCode::SUCCESS,
            Stop::Failure => ExitCode::FAILURE,
        }
    }
}

/// What an op gives back when it is finished.
#[derive(Debug)]
pub struct Completed {
    pub buf: Vec<u8>,
    pub fds: Vec<OwnedFd>,
}

/// The io_uring and every op in flight. Ops hold their buffers until
/// [`Ring::finish`]; the submitter keeps the fd open until then. An op on
/// an fd goes to the kernel as it is made, which takes its own hold on
/// the file.
///
/// Dropping the ring cancels every op still in flight and drains its
/// completions before the ring, and the boxed ops the kernel may still be
/// writing into, are freed.
pub struct Ring {
    uring: IoUring,
    ops: HashMap<u64, Box<Op>>,
    next: u64,
    done: Vec<IoEvent>,
    /// Ops in flight that nobody owns any more, the abandoned ones and the
    /// cancels sent for them: finished here as they complete, unsignalled.
    abandoned: HashSet<u64>,
    stopped: Option<Stop>,
}
impl Resource for Ring {}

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
            done: Vec::new(),
            abandoned: HashSet::new(),
            stopped: None,
        }
    }

    /// Receive into `buf`'s whole capacity (give it `Vec::with_capacity`),
    /// with room for `max_fds` passed fds. On finish, `buf` holds the
    /// bytes received and `fds` the fds that came with them.
    pub fn recvmsg(&mut self, fd: BorrowedFd<'_>, buf: Vec<u8>, max_fds: usize) -> Token {
        self.submit(fd, Op::recv(buf, max_fds))
    }

    /// Read into `buf`'s capacity from a non-socket fd, such as inotify.
    pub fn read(&mut self, fd: BorrowedFd<'_>, buf: Vec<u8>) -> Token {
        self.submit(fd, Op::read(buf))
    }

    /// Send `buf` with `fds` attached. On finish, both come back so the
    /// caller can reuse the buffer and drop the fds.
    pub fn sendmsg(&mut self, fd: BorrowedFd<'_>, buf: Vec<u8>, fds: Vec<OwnedFd>) -> Token {
        self.submit(fd, Op::send(buf, fds))
    }

    /// A completion after `after`, with result `-ETIME`. Finish it like
    /// any other op; its `Completed` is empty. Dropping the ring cancels
    /// it.
    pub fn timeout(&mut self, after: Duration) -> Token {
        self.submit_raw(-1, Op::timeout(after, false))
    }

    /// [`Ring::timeout`], counting time the system spends asleep: on
    /// `CLOCK_BOOTTIME`, where `timeout` is on `CLOCK_MONOTONIC`, which
    /// stands still in suspend. For a wait that is about wall time passing,
    /// such as a lockout: due while asleep, it completes as the system
    /// wakes.
    pub fn timeout_boottime(&mut self, after: Duration) -> Token {
        self.submit_raw(-1, Op::timeout(after, true))
    }

    /// Watch `fd` once for readiness matching the `poll(2)` mask `events`.
    ///
    /// The matching [`IoEvent`]'s `result` contains readiness flags on success
    /// or a negative errno on failure. [`Ring::finish`] returns empty buffers.
    ///
    /// No bytes are read or written. Keep `fd` open until the operation is
    /// finished; submit another poll to watch for readiness again.
    pub fn poll(&mut self, fd: BorrowedFd<'_>, events: u32) -> Token {
        self.submit(fd, Op::poll(events))
    }

    /// Ask the kernel to cancel `target`. Both complete as any op does:
    /// the target, usually with `-ECANCELED`, and the cancel itself, under
    /// the token returned; the caller finishes both. For an owner that
    /// must see the target out (it holds what the op uses), not one that
    /// just stops caring: that is [`Ring::abandon`].
    pub fn cancel(&mut self, target: Token) -> Token {
        self.submit_raw(-1, Op::cancel(target.0))
    }

    /// Give `token`'s op up: the ring finishes it, and its owner forgets
    /// the token. One still in flight is cancelled, and neither its
    /// completion nor the cancel's is signalled; its buffers and fds are
    /// dropped once the kernel is done with them. One completed already is
    /// finished now: an [`IoEvent`] for it still on its way finds no owner.
    /// A token finished or unknown does nothing.
    pub fn abandon(&mut self, token: Token) {
        match self.ops.get(&token.0).map(|op| op.result.is_some()) {
            None => {}
            Some(true) => {
                self.ops.remove(&token.0);
            }
            Some(false) => {
                self.abandoned.insert(token.0);
                let cancel = self.submit_raw(-1, Op::cancel(token.0));
                self.abandoned.insert(cancel.0);
            }
        }
    }

    /// An op on `fd`, into the kernel now, while `fd` is the submitter's:
    /// the kernel takes the file then, so a close later (an owner dropped
    /// before the ring) can't send the op to whatever reuses the number.
    /// If this fails, the op goes with the next submit. Ops on no fd wait
    /// for the next submit anyway.
    fn submit(&mut self, fd: BorrowedFd<'_>, op: Box<Op>) -> Token {
        let token = self.submit_raw(fd.as_raw_fd(), op);
        let _ = self.uring.submit();
        token
    }

    fn submit_raw(&mut self, fd: RawFd, mut op: Box<Op>) -> Token {
        let token = self.next;
        self.next += 1;
        let entry = op.entry(fd).user_data(token);
        self.ops.insert(token, op);
        op::push(&mut self.uring, entry);
        Token(token)
    }

    /// Take the op's buffers after its `IoEvent`. `None` if the token is
    /// not an op of this ring or was finished already.
    pub fn finish(&mut self, token: Token) -> Option<Completed> {
        let op = self.ops.get(&token.0)?;
        op.result?;
        Some(self.ops.remove(&token.0).unwrap().complete())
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
    /// completion in completion order. `EINTR` is retried.
    ///
    /// # Panics
    ///
    /// If the kernel refuses `submit_and_wait` with anything other than
    /// `EINTR`: the ring is then in a state no caller can recover from,
    /// and a wait that returned no completion would spin the runner.
    pub fn wait(&mut self) -> Vec<IoEvent> {
        loop {
            match self.uring.submit_and_wait(1) {
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => panic!("io_uring submit_and_wait: {e}"),
            }
        }
        self.completions()
    }

    /// Submit, and return the completions already in without waiting for
    /// any, in completion order. `EINTR` is retried.
    ///
    /// # Panics
    ///
    /// If the kernel refuses `submit` with anything other than `EINTR`,
    /// as [`Ring::wait`] does.
    pub fn ready(&mut self) -> Vec<IoEvent> {
        loop {
            match self.uring.submit() {
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => panic!("io_uring submit: {e}"),
            }
        }
        self.completions()
    }

    /// Every completion in the queue, recorded on its op.
    fn completions(&mut self) -> Vec<IoEvent> {
        let mut out = std::mem::take(&mut self.done);
        for cqe in self.uring.completion() {
            let token = cqe.user_data();
            let result = cqe.result();
            if self.abandoned.remove(&token) {
                self.ops.remove(&token);
                continue;
            }
            if let Some(op) = self.ops.get_mut(&token) {
                op.result = Some(result);
            }
            out.push(IoEvent {
                token: Token(token),
                result,
            });
        }
        out
    }
}

impl Ring {
    /// Every token still in flight, in no particular order.
    fn pending(&self) -> Vec<u64> {
        self.ops
            .iter()
            .filter(|(_, op)| op.result.is_none())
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
            if let Some(op) = self.ops.remove(&token) {
                let _ = Box::leak(op);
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
        while self.ops.values().any(|op| op.result.is_none()) {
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
                if let Some(op) = self.ops.get_mut(&token) {
                    op.result = Some(result);
                }
            }
        }
    }
}

impl Ring {
    /// One turn: signal [`BeforeWait`] and flush; submit, then block for
    /// at least one completion, or, while work is left
    /// ([`App::has_pending_work`]), take only the completions already in;
    /// signal one [`IoEvent`] per completion, in completion order; flush.
    /// A blocking turn with no op in flight blocks forever.
    pub fn turn(app: &mut App) {
        app.signal(BeforeWait);
        app.flush();
        let busy = app.has_pending_work();
        let mut events = {
            let mut ring = app.resource_mut::<Ring>();
            if busy { ring.ready() } else { ring.wait() }
        };
        for e in events.drain(..) {
            app.signal(e);
        }
        app.flush();
        app.resource_mut::<Ring>().done = events;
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
