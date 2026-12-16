//! `Ring::submit::<S>`: each completion reaches its owner as the owner's
//! own signal, with its bytes behind a `View` until the next wait.

use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use app::prelude::*;
use ring::Ring;
use ring::prelude::*;

#[derive(Signal)]
struct Got(Completion);

impl From<Completion> for Got {
    fn from(c: Completion) -> Self {
        Got(c)
    }
}

#[derive(Signal)]
struct Rang(Completion);

impl From<Completion> for Rang {
    fn from(c: Completion) -> Self {
        Rang(c)
    }
}

/// What `Got`'s owner saw: the result and the bytes behind the view.
#[derive(Default, Resource)]
struct Seen(Vec<(i32, Vec<u8>)>);

/// What `Rang`'s owner saw.
#[derive(Default, Resource)]
struct RangSeen(Vec<(i32, Vec<u8>)>);

/// Every view `Got`'s owner was handed, kept past its delivery.
#[derive(Default, Resource)]
struct Views(Vec<View>);

/// How many `IoEvent`s were broadcast.
#[derive(Default, Resource)]
struct IoEvents(usize);

fn on_got(app: &mut App, g: &Got) {
    let bytes = app.resource::<Ring>().view(g.0.view()).to_vec();
    app.resource_mut::<Seen>().0.push((g.0.result(), bytes));
    app.resource_mut::<Views>().0.push(g.0.view());
}

fn on_rang(app: &mut App, r: &Rang) {
    let bytes = app.resource::<Ring>().view(r.0.view()).to_vec();
    app.resource_mut::<RangSeen>().0.push((r.0.result(), bytes));
}

#[allow(deprecated)]
fn on_io_event(app: &mut App, _: &IoEvent) {
    app.resource_mut::<IoEvents>().0 += 1;
}

fn app() -> App {
    let mut app = App::new();
    app.add_module(RingModule::default())
        .init_resource::<Seen>()
        .init_resource::<RangSeen>()
        .init_resource::<Views>()
        .init_resource::<IoEvents>()
        .system(on_got)
        .system(on_rang)
        .system(on_io_event);
    app
}

/// The flags `/proc/self/fdinfo` shows for `fd`, `O_CLOEXEC` included.
/// Octal, as `fdinfo` prints it.
fn fd_flags(fd: std::os::fd::RawFd) -> u32 {
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).unwrap();
    let line = info
        .lines()
        .find_map(|l| l.strip_prefix("flags:"))
        .expect("fdinfo has a flags line");
    u32::from_str_radix(line.trim(), 8).expect("the flags are octal")
}

/// Turn until `done` holds, at most ten turns.
fn turn_until(app: &mut App, done: impl Fn(&App) -> bool) {
    for _ in 0..10 {
        if done(app) {
            return;
        }
        Ring::turn(app);
    }
    assert!(done(app), "not done after ten turns");
}

#[test]
fn recv_delivers_bytes_to_its_owner() {
    let (a, mut b) = UnixStream::pair().unwrap();
    b.write_all(b"hi").unwrap();
    let mut app = app();
    app.resource_mut::<Ring>().submit::<Got>(Op::Recv {
        fd: a.as_fd(),
        len: 64,
        max_fds: 0,
    });
    Ring::turn(&mut app);
    assert_eq!(app.resource::<Seen>().0, vec![(2, b"hi".to_vec())]);
}

#[test]
fn recv_takes_no_more_than_len() {
    let (a, mut b) = UnixStream::pair().unwrap();
    b.write_all(b"hello").unwrap();
    let mut app = app();
    app.resource_mut::<Ring>().submit::<Got>(Op::Recv {
        fd: a.as_fd(),
        len: 2,
        max_fds: 0,
    });
    Ring::turn(&mut app);
    app.resource_mut::<Ring>().submit::<Got>(Op::Recv {
        fd: a.as_fd(),
        len: 64,
        max_fds: 0,
    });
    turn_until(&mut app, |app| app.resource::<Seen>().0.len() == 2);
    assert_eq!(
        app.resource::<Seen>().0,
        vec![(2, b"he".to_vec()), (3, b"llo".to_vec())]
    );
}

#[test]
fn a_failed_recv_has_a_negative_result_and_no_bytes() {
    // A pipe is no socket: the receive fails with `-ENOTSOCK`.
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(b"unread").unwrap();
    let mut app = app();
    app.resource_mut::<Ring>().submit::<Got>(Op::Recv {
        fd: reader.as_fd(),
        len: 64,
        max_fds: 0,
    });
    Ring::turn(&mut app);
    assert_eq!(
        app.resource::<Seen>().0,
        vec![(-libc::ENOTSOCK, Vec::new())]
    );
}

#[test]
fn a_typed_send_gives_back_no_fds() {
    #[derive(Default, Resource)]
    struct Sent(Vec<(i32, usize)>);
    fn on_sent(app: &mut App, r: &Rang) {
        let fds = r.0.take_fds().len();
        app.init_resource::<Sent>();
        app.resource_mut::<Sent>().0.push((r.0.result(), fds));
    }
    let (a, _b) = UnixStream::pair().unwrap();
    let (_reader, writer) = std::io::pipe().unwrap();
    let mut app = app();
    app.system(on_sent);
    app.resource_mut::<Ring>().submit::<Rang>(Op::Send {
        fd: a.as_fd(),
        bytes: b"x".to_vec(),
        fds: vec![OwnedFd::from(writer)],
    });
    Ring::turn(&mut app);
    assert_eq!(app.resource::<Sent>().0, vec![(1, 0)]);
}

#[test]
fn a_typed_sends_view_holds_the_bytes_it_sent() {
    let (a, _b) = UnixStream::pair().unwrap();
    let mut app = app();
    app.resource_mut::<Ring>().submit::<Rang>(Op::Send {
        fd: a.as_fd(),
        bytes: b"hello".to_vec(),
        fds: Vec::new(),
    });
    Ring::turn(&mut app);
    assert_eq!(app.resource::<RangSeen>().0, vec![(5, b"hello".to_vec())]);
}

#[test]
fn read_delivers_bytes_to_its_owner() {
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(b"piped").unwrap();
    let mut app = app();
    app.resource_mut::<Ring>().submit::<Got>(Op::Read {
        fd: reader.as_fd(),
        len: 64,
    });
    Ring::turn(&mut app);
    assert_eq!(app.resource::<Seen>().0, vec![(5, b"piped".to_vec())]);
}

#[test]
fn timeout_delivers_etime() {
    for clock in [Clock::Monotonic, Clock::Boot] {
        let mut app = app();
        app.resource_mut::<Ring>().submit::<Rang>(Op::Timeout {
            after: Duration::from_millis(1),
            clock,
        });
        Ring::turn(&mut app);
        assert_eq!(
            app.resource::<RangSeen>().0,
            vec![(-libc::ETIME, Vec::new())],
            "{clock:?}"
        );
        assert!(app.resource::<Seen>().0.is_empty());
    }
}

#[test]
fn typed_completion_is_not_an_io_event() {
    let (a, mut b) = UnixStream::pair().unwrap();
    b.write_all(b"hi").unwrap();
    let mut app = app();
    app.resource_mut::<Ring>().submit::<Got>(Op::Recv {
        fd: a.as_fd(),
        len: 64,
        max_fds: 0,
    });
    Ring::turn(&mut app);
    assert_eq!(app.resource::<Seen>().0.len(), 1);
    assert_eq!(app.resource::<IoEvents>().0, 0);
}

#[test]
fn a_view_is_empty_after_the_next_wait() {
    let (a, mut b) = UnixStream::pair().unwrap();
    let mut app = app();

    b.write_all(b"first").unwrap();
    app.resource_mut::<Ring>().submit::<Got>(Op::Recv {
        fd: a.as_fd(),
        len: 64,
        max_fds: 0,
    });
    Ring::turn(&mut app);
    let old = app.resource::<Views>().0[0];
    assert_eq!(app.resource::<Ring>().view(old), b"first");

    b.write_all(b"second").unwrap();
    app.resource_mut::<Ring>().submit::<Got>(Op::Recv {
        fd: a.as_fd(),
        len: 64,
        max_fds: 0,
    });
    Ring::turn(&mut app);
    let new = app.resource::<Views>().0[1];
    assert_ne!(old, new);
    assert_eq!(app.resource::<Ring>().view(old), b"");
    assert_eq!(app.resource::<Ring>().view(new), b"second");
}

#[test]
fn two_owners_each_hear_only_their_own() {
    let (a, mut b) = UnixStream::pair().unwrap();
    let (c, mut d) = UnixStream::pair().unwrap();
    b.write_all(b"for got").unwrap();
    d.write_all(b"for rang").unwrap();
    let mut app = app();
    {
        let mut ring = app.resource_mut::<Ring>();
        ring.submit::<Got>(Op::Recv {
            fd: a.as_fd(),
            len: 64,
            max_fds: 0,
        });
        ring.submit::<Rang>(Op::Recv {
            fd: c.as_fd(),
            len: 64,
            max_fds: 0,
        });
    }
    turn_until(&mut app, |app| {
        !app.resource::<Seen>().0.is_empty() && !app.resource::<RangSeen>().0.is_empty()
    });
    assert_eq!(app.resource::<Seen>().0, vec![(7, b"for got".to_vec())]);
    assert_eq!(
        app.resource::<RangSeen>().0,
        vec![(8, b"for rang".to_vec())]
    );
    assert_eq!(app.resource::<IoEvents>().0, 0);
}

#[test]
#[allow(deprecated)]
// TODO(ring-submit): migrate to Ring::submit
fn old_and_typed_ops_share_a_turn() {
    let (a, mut b) = UnixStream::pair().unwrap();
    let (c, _d) = UnixStream::pair().unwrap();
    b.write_all(b"typed").unwrap();
    let mut app = app();
    let old = {
        let mut ring = app.resource_mut::<Ring>();
        ring.submit::<Got>(Op::Recv {
            fd: a.as_fd(),
            len: 64,
            max_fds: 0,
        });
        ring.sendmsg(c.as_fd(), b"old".to_vec(), vec![])
    };
    turn_until(&mut app, |app| {
        !app.resource::<Seen>().0.is_empty() && app.resource::<IoEvents>().0 == 1
    });
    assert_eq!(app.resource::<Seen>().0, vec![(5, b"typed".to_vec())]);
    let done = app.resource_mut::<Ring>().finish(old).unwrap();
    assert_eq!(done.buf, b"old");
}

#[test]
#[allow(deprecated)]
// TODO(ring-submit): migrate to Ring::submit
fn a_typed_completion_found_by_wait_is_delivered_by_the_next_turn() {
    let (a, mut b) = UnixStream::pair().unwrap();
    b.write_all(b"later").unwrap();
    let mut app = app();
    let events = {
        let mut ring = app.resource_mut::<Ring>();
        ring.submit::<Got>(Op::Recv {
            fd: a.as_fd(),
            len: 64,
            max_fds: 0,
        });
        ring.wait()
    };
    assert!(events.is_empty(), "a typed completion is no IoEvent");
    // A second wait must not recycle the undelivered completion's bytes.
    let t = app.resource_mut::<Ring>().timeout(Duration::from_millis(1));
    let events = app.resource_mut::<Ring>().wait();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].token, t);
    app.resource_mut::<Ring>().finish(t).unwrap();
    // Nothing is in flight now; `ready` keeps the turn from blocking.
    app.resource_mut::<Ring>().timeout(Duration::from_millis(1));
    Ring::turn(&mut app);
    assert_eq!(app.resource::<Seen>().0, vec![(5, b"later".to_vec())]);
}

#[test]
fn completion_debug_shows_result_and_fd_count() {
    let mut app = app();
    #[derive(Default, Resource)]
    struct Printed(String);
    fn print(app: &mut App, r: &Rang) {
        let s = format!("{:?}", r.0);
        assert!(r.0.take_fds().is_empty());
        app.init_resource::<Printed>();
        app.resource_mut::<Printed>().0 = s;
    }
    app.system(print);
    app.resource_mut::<Ring>().submit::<Rang>(Op::Timeout {
        after: Duration::from_millis(1),
        clock: Clock::Monotonic,
    });
    Ring::turn(&mut app);
    let s = app.resource::<Printed>().0.clone();
    assert!(s.contains(&format!("{}", -libc::ETIME)), "{s}");
    assert!(s.contains("fds: 0"), "{s}");
}

#[test]
fn received_fds_are_taken_once() {
    /// The fd counts `Got`'s owner saw on its two takes, and the flags of
    /// the fd it took first.
    #[derive(Default, Resource)]
    struct Taken(Vec<(usize, usize, u32)>);
    fn take_twice(app: &mut App, g: &Got) {
        let first = g.0.take_fds();
        let second = g.0.take_fds();
        let flags = first.first().map_or(0, |fd| fd_flags(fd.as_raw_fd()));
        app.init_resource::<Taken>();
        app.resource_mut::<Taken>()
            .0
            .push((first.len(), second.len(), flags));
    }
    let (a, b) = UnixStream::pair().unwrap();
    let (_reader, writer) = std::io::pipe().unwrap();
    let mut app = app();
    app.system(take_twice);
    {
        let mut ring = app.resource_mut::<Ring>();
        ring.submit::<Rang>(Op::Send {
            fd: a.as_fd(),
            bytes: b"x".to_vec(),
            fds: vec![OwnedFd::from(writer)],
        });
        ring.submit::<Got>(Op::Recv {
            fd: b.as_fd(),
            len: 16,
            max_fds: 2,
        });
    }
    turn_until(&mut app, |app| {
        !app.resource::<Seen>().0.is_empty() && !app.resource::<RangSeen>().0.is_empty()
    });
    let taken = &app.resource::<Taken>().0;
    assert_eq!(taken.len(), 1);
    let (first, second, flags) = taken[0];
    assert_eq!((first, second), (1, 0));
    // `MSG_CMSG_CLOEXEC`: a received fd must not survive an exec.
    const O_CLOEXEC: u32 = 0o2000000;
    assert_eq!(
        flags & O_CLOEXEC,
        O_CLOEXEC,
        "a received fd is close-on-exec"
    );
}

#[test]
#[allow(deprecated)]
// TODO(ring-submit): migrate to Ring::submit
fn cancel_completes_the_target_to_its_owner_only() {
    let (a, _b) = UnixStream::pair().unwrap();
    let mut app = app();
    let token = app.resource_mut::<Ring>().submit::<Got>(Op::Recv {
        fd: a.as_fd(),
        len: 64,
        max_fds: 0,
    });
    app.resource_mut::<Ring>().cancel(token);
    turn_until(&mut app, |app| !app.resource::<Seen>().0.is_empty());
    // The cancel's own completion may come a turn later: give it one.
    app.resource_mut::<Ring>().timeout(Duration::from_millis(1));
    Ring::turn(&mut app);
    assert_eq!(
        app.resource::<Seen>().0,
        vec![(-libc::ECANCELED, Vec::new())]
    );
    // The timeout's IoEvent alone: none for the cancel.
    assert_eq!(app.resource::<IoEvents>().0, 1);
}

#[test]
#[allow(deprecated)]
// TODO(ring-submit): migrate to Ring::submit
fn an_abandoned_typed_op_raises_nothing() {
    let mut app = app();
    let token = app.resource_mut::<Ring>().submit::<Rang>(Op::Timeout {
        after: Duration::from_millis(1),
        clock: Clock::Monotonic,
    });
    app.resource_mut::<Ring>().abandon(token);
    for _ in 0..2 {
        // Something to wake each turn.
        app.resource_mut::<Ring>().timeout(Duration::from_millis(5));
        Ring::turn(&mut app);
    }
    assert!(app.resource::<RangSeen>().0.is_empty());
}

#[test]
#[allow(deprecated)]
// TODO(ring-submit): migrate to Ring::submit
fn abandoning_a_completed_undelivered_typed_op_raises_nothing() {
    let (a, b) = UnixStream::pair().unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    let mut app = app();
    // The bytes and the fd are queued on `a` before the recv is
    // submitted, so it completes as it goes in.
    let sent =
        app.resource_mut::<Ring>()
            .sendmsg(b.as_fd(), b"x".to_vec(), vec![OwnedFd::from(writer)]);
    let events = app.resource_mut::<Ring>().wait();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].token, sent);
    app.resource_mut::<Ring>().finish(sent);
    let (got, rang) = {
        let mut ring = app.resource_mut::<Ring>();
        let got = ring.submit::<Got>(Op::Recv {
            fd: a.as_fd(),
            len: 64,
            max_fds: 4,
        });
        // `b` is writable now: the poll completes as it goes in, too.
        let rang = ring.submit::<Rang>(Op::Poll {
            fd: b.as_fd(),
            events: libc::POLLOUT as u32,
        });
        // Both completions in, and sitting undelivered.
        assert!(ring.ready().is_empty());
        (got, rang)
    };
    {
        let mut ring = app.resource_mut::<Ring>();
        ring.abandon(got);
        ring.abandon(rang);
    }
    for _ in 0..2 {
        // Something to wake each turn.
        app.resource_mut::<Ring>().timeout(Duration::from_millis(1));
        Ring::turn(&mut app);
    }
    assert!(app.resource::<Seen>().0.is_empty());
    assert!(app.resource::<RangSeen>().0.is_empty());
    // The received fd was dropped with the completion.
    assert_reads_eof(reader, "the abandoned completion's fd is still open");
}

/// `reader` reads end-of-file, where an open write end would leave it
/// waiting: watched from a thread, so a failure fails rather than hangs.
fn assert_reads_eof(mut reader: std::io::PipeReader, open: &str) {
    let (eof, read) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut rest = Vec::new();
        let _ = std::io::Read::read_to_end(&mut reader, &mut rest);
        let _ = eof.send(());
    });
    read.recv_timeout(Duration::from_secs(5)).expect(open);
}

#[test]
#[allow(deprecated)]
// TODO(ring-submit): migrate to Ring::submit
fn an_abandoned_recv_closes_the_fds_it_received() {
    let (a, b) = UnixStream::pair().unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    let mut app = app();
    // The fd is queued on `a` before the recv goes in, so the recv has it
    // by the time it is abandoned: its completion meets the abandon.
    let sent =
        app.resource_mut::<Ring>()
            .sendmsg(b.as_fd(), b"x".to_vec(), vec![OwnedFd::from(writer)]);
    let events = app.resource_mut::<Ring>().wait();
    assert_eq!(events.len(), 1);
    app.resource_mut::<Ring>().finish(sent);
    {
        let mut ring = app.resource_mut::<Ring>();
        let got = ring.submit::<Got>(Op::Recv {
            fd: a.as_fd(),
            len: 64,
            max_fds: 4,
        });
        ring.abandon(got);
    }
    for _ in 0..3 {
        // Something to wake each turn.
        app.resource_mut::<Ring>().timeout(Duration::from_millis(1));
        Ring::turn(&mut app);
    }
    assert!(app.resource::<Seen>().0.is_empty());
    assert_reads_eof(reader, "the abandoned recv's fd is still open");
    drop((a, b));
}

#[test]
fn dropping_a_ring_with_typed_ops_in_flight_returns() {
    // The app is not `Send`: it is built and dropped inside the watched
    // thread.
    let (done, waited) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (_a, b) = UnixStream::pair().unwrap();
        let mut app = app();
        {
            let mut ring = app.resource_mut::<Ring>();
            ring.submit::<Got>(Op::Recv {
                fd: b.as_fd(),
                len: 64,
                max_fds: 4,
            });
            ring.submit::<Rang>(Op::Timeout {
                after: Duration::from_secs(60),
                clock: Clock::Boot,
            });
        }
        drop(app);
        let _ = done.send(());
    });
    waited
        .recv_timeout(Duration::from_secs(5))
        .expect("dropping the app hung with typed ops in flight");
}

/// Two ops of one owner under one signal type, told apart by token.
#[derive(Default, Resource)]
struct Pair {
    first: Option<Token<Tick2>>,
    second: Option<Token<Tick2>>,
    heard: Vec<&'static str>,
}

#[derive(Signal)]
struct Tick2(Completion);

impl From<Completion> for Tick2 {
    fn from(c: Completion) -> Self {
        Tick2(c)
    }
}

fn on_tick2(app: &mut App, t: &Tick2) {
    let mut pair = app.resource_mut::<Pair>();
    let which = if pair.first.is_some_and(|f| t.0.is(f)) {
        "first"
    } else if pair.second.is_some_and(|s| t.0.is(s)) {
        "second"
    } else {
        "neither"
    };
    pair.heard.push(which);
}

#[test]
fn a_completion_says_which_token_it_answers() {
    let (a, mut b) = UnixStream::pair().unwrap();
    let (c, mut d) = UnixStream::pair().unwrap();
    let mut app = app();
    app.init_resource::<Pair>().system(on_tick2);
    let (first, second) = {
        let mut ring = app.resource_mut::<Ring>();
        let first = ring.submit::<Tick2>(Op::Recv {
            fd: a.as_fd(),
            len: 64,
            max_fds: 0,
        });
        let second = ring.submit::<Tick2>(Op::Recv {
            fd: c.as_fd(),
            len: 64,
            max_fds: 0,
        });
        (first, second)
    };
    {
        let mut pair = app.resource_mut::<Pair>();
        pair.first = Some(first);
        pair.second = Some(second);
    }
    d.write_all(b"2").unwrap();
    turn_until(&mut app, |app| app.resource::<Pair>().heard.len() == 1);
    b.write_all(b"1").unwrap();
    turn_until(&mut app, |app| app.resource::<Pair>().heard.len() == 2);
    assert_eq!(app.resource::<Pair>().heard, vec!["second", "first"]);
}
