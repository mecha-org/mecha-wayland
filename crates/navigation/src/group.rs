//! What a node says about itself: that it can have the focus, or how the
//! focus moves among what is under it.

use app::{Component, NodeId};

use crate::intent::NavDirection;

/// A node with `NavItem(true)` can have the navigation focus. Not the same
/// as `interactivity::Focusable`, which is about where typing goes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NavItem(pub bool);
impl Component for NavItem {}

/// How the focus moves among the items and groups nearest under a node.
/// None by default. On a node that is also a [`NavItem`], the group wins.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NavGroup(pub(crate) Option<Group>);
impl Component for NavGroup {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Group {
    pub(crate) arrangement: Arrangement,
    pub(crate) entry: NavEntry,
    pub(crate) modal: bool,
}

impl Group {
    pub(crate) const fn new(arrangement: Arrangement) -> Self {
        Self {
            arrangement,
            entry: NavEntry::Remembered,
            modal: false,
        }
    }
}

/// Which member of a group a move from outside lands on.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum NavEntry {
    /// The one that last had the focus, else as `Nearest`.
    #[default]
    Remembered,
    /// The first.
    First,
    /// The one nearest to where the focus came from.
    Nearest,
}

impl NavGroup {
    /// Members side by side: Left and Right move.
    pub const fn row() -> Self {
        Self(Some(Group::new(Arrangement::Row)))
    }

    /// Members one above the other: Up and Down move.
    pub const fn column() -> Self {
        Self(Some(Group::new(Arrangement::Column)))
    }

    /// Members filling rows of `columns`, in order.
    ///
    /// # Panics
    ///
    /// If `columns` is zero.
    pub const fn grid(columns: usize) -> Self {
        assert!(columns > 0, "a grid has at least one column");
        Self(Some(Group::new(Arrangement::Grid { columns })))
    }

    /// Members anywhere: a move goes to the nearest box that way.
    pub const fn geometric() -> Self {
        Self(Some(Group::new(Arrangement::Geometric)))
    }

    /// [`NavEntry::Remembered`] by default.
    pub fn entry(self, entry: NavEntry) -> Self {
        Self(self.0.map(|group| Group { entry, ..group }))
    }

    /// Keep the focus inside while the group has items, as a dialog does.
    /// Of several in a window, the last in tree order has it.
    pub fn modal(self) -> Self {
        Self(self.0.map(|group| Group {
            modal: true,
            ..group
        }))
    }
}

/// The member of a group that last had the focus, or held what did.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Remembered(pub(crate) Option<NodeId>);
impl Component for Remembered {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Arrangement {
    Row,
    Column,
    Grid { columns: usize },
    Geometric,
}

impl Arrangement {
    /// The member `direction` of member `i` among `len`, by order alone.
    /// Always `None` for `Geometric`, which goes by boxes instead.
    pub(crate) fn step(self, i: usize, len: usize, direction: NavDirection) -> Option<usize> {
        use NavDirection::{Down, Left, Right, Up};
        let next = (i + 1 < len).then_some(i + 1);
        match (self, direction) {
            (Self::Row, Left) | (Self::Column, Up) => i.checked_sub(1),
            (Self::Row, Right) | (Self::Column, Down) => next,
            (Self::Grid { columns }, Left) => (!i.is_multiple_of(columns)).then(|| i - 1),
            (Self::Grid { columns }, Right) => next.filter(|n| !n.is_multiple_of(columns)),
            (Self::Grid { columns }, Up) => i.checked_sub(columns),
            (Self::Grid { columns }, Down) => {
                // A short last row is reached from above its gap too.
                let last = len.checked_sub(1)?;
                (i / columns < last / columns).then(|| (i + columns).min(last))
            }
            (Self::Row | Self::Column | Self::Geometric, _) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use NavDirection::{Down, Left, Right, Up};

    #[test]
    fn rows_and_columns_step_along_themselves_only() {
        assert_eq!(Arrangement::Row.step(1, 3, Left), Some(0));
        assert_eq!(Arrangement::Row.step(1, 3, Right), Some(2));
        assert_eq!(Arrangement::Row.step(0, 3, Left), None);
        assert_eq!(Arrangement::Row.step(2, 3, Right), None);
        assert_eq!(Arrangement::Row.step(1, 3, Down), None);
        assert_eq!(Arrangement::Column.step(1, 3, Up), Some(0));
        assert_eq!(Arrangement::Column.step(2, 3, Down), None);
        assert_eq!(Arrangement::Column.step(1, 3, Right), None);
    }

    #[test]
    fn a_grid_stops_at_its_edges_and_reaches_a_short_last_row() {
        // 0 1 2
        // 3 4
        let step = |i, direction| Arrangement::Grid { columns: 3 }.step(i, 5, direction);
        assert_eq!(step(2, Right), None);
        assert_eq!(step(3, Left), None);
        assert_eq!(step(4, Right), None);
        assert_eq!(step(1, Down), Some(4));
        assert_eq!(step(2, Down), Some(4), "nothing below it, but a row there");
        assert_eq!(step(4, Down), None);
        assert_eq!(step(4, Up), Some(1));
        assert_eq!(step(1, Up), None);
    }

    #[test]
    #[should_panic(expected = "at least one column")]
    fn a_grid_of_no_columns_panics() {
        NavGroup::grid(0);
    }
}
