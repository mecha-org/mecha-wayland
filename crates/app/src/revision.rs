use std::cell::Cell;

/// When something was last written, as a place in the app's write order.
///
/// The app keeps one counter; every resource write takes the next value
/// and stamps the resource with it. A reader remembers the
/// [`App::revision`](crate::App::revision) it last looked at and later
/// asks [`Revision::changed_since`]: one comparison, any number of
/// readers, each at its own pace, and nothing is ever cleared.
///
/// Use it where the reader runs anyway, every frame or every tick. State
/// that changes rarely is announced instead: its owner sends a named
/// signal when it writes, so nobody polls it.
///
/// [`Revision::default`] is "never written": the revision of a resource
/// put in by [`App::init_resource`](crate::App::init_resource).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Revision(pub(crate) u64);

impl Revision {
    /// Whether this write came after `seen`.
    pub fn changed_since(self, seen: Revision) -> bool {
        self > seen
    }
}

/// The counter's next value, which becomes its value.
pub(crate) fn next(counter: &Cell<u64>) -> Revision {
    // No overflow check in release builds: it sits on every write, and a
    // u64 cannot run out. At one write per nanosecond, far beyond any
    // app, it takes 584 years. Debug builds still check, through `+`.
    let n = counter.get() + 1;
    counter.set(n);
    Revision(n)
}
