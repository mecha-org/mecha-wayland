//! Counts of this process's open fds. Alone in their own test binary:
//! a test running in parallel would open and close fds under the count.

use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;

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
struct Sent(Completion);

impl From<Completion> for Sent {
    fn from(c: Completion) -> Self {
        Sent(c)
    }
}

/// Results of the completions each owner heard, fds left untaken.
#[derive(Default, Resource)]
struct Heard {
    got: Vec<i32>,
    sent: Vec<i32>,
}

fn on_got(app: &mut App, g: &Got) {
    app.resource_mut::<Heard>().got.push(g.0.result());
}

fn on_sent(app: &mut App, s: &Sent) {
    app.resource_mut::<Heard>().sent.push(s.0.result());
}

fn open_fds() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

/// Turn until `done` holds, at most ten turns.
fn turn_until(app: &mut App, done: impl Fn(&Heard) -> bool) {
    for _ in 0..10 {
        if done(&app.resource::<Heard>()) {
            return;
        }
        Ring::turn(app);
    }
    assert!(done(&app.resource::<Heard>()), "not done after ten turns");
}

#[test]
fn untaken_fds_close_when_the_signal_drops() {
    let (a, b) = UnixStream::pair().unwrap();
    let (_reader, writer) = std::io::pipe().unwrap();
    let mut app = App::new();
    app.add_module(RingModule::default())
        .init_resource::<Heard>()
        .system(on_got)
        .system(on_sent);

    // The send completes first, dropping its own copy of the fd, so the
    // count below covers only what the receive brings in.
    app.resource_mut::<Ring>().submit::<Sent>(Op::Send {
        fd: a.as_fd(),
        bytes: b"x".to_vec(),
        fds: vec![OwnedFd::from(writer)],
    });
    turn_until(&mut app, |h| !h.sent.is_empty());
    assert_eq!(app.resource::<Heard>().sent, vec![1]);

    let before = open_fds();
    app.resource_mut::<Ring>().submit::<Got>(Op::Recv {
        fd: b.as_fd(),
        len: 16,
        max_fds: 2,
    });
    turn_until(&mut app, |h| !h.got.is_empty());
    assert_eq!(app.resource::<Heard>().got, vec![1]);
    assert_eq!(open_fds(), before, "the received fd was closed, not leaked");
}
