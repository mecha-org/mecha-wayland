//! What a node says about itself: that it can have the focus, or how the
//! focus moves among what is under it.

use app::{Component, NodeId};
pub use interactivity::NavItem;

/// How the focus moves among the items and groups nearest under a node.
/// Moves go by where the members were laid out, not by their order in the
/// tree, so wrapping, reversed and absolute layouts need nothing said.
/// None by default. On a node that is also a [`NavItem`], the group wins.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NavGroup(pub(crate) Option<Group>);
impl Component for NavGroup {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Group {
    pub(crate) arrangement: Arrangement,
    pub(crate) entry: NavEntry,
    pub(crate) modal: bool,
    pub(crate) inert: bool,
}

impl Group {
    pub(crate) const fn new(arrangement: Arrangement) -> Self {
        Self {
            arrangement,
            entry: NavEntry::Remembered,
            modal: false,
            inert: false,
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
    /// The last: where a header ends in its main button.
    Last,
    /// The one nearest to where the focus came from.
    Nearest,
}

impl NavGroup {
    /// Members side by side, in one line: Left and Right move.
    pub const fn row() -> Self {
        Self(Some(Group::new(Arrangement::Row)))
    }

    /// Members one above the other, in one line: Up and Down move.
    pub const fn column() -> Self {
        Self(Some(Group::new(Arrangement::Column)))
    }

    /// Members in rows, wrapped or placed: Left and Right stay in the row,
    /// Up and Down go to the nearest in the next one.
    pub const fn grid() -> Self {
        Self(Some(Group::new(Arrangement::Grid)))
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

    /// Nothing inside can have the focus, as if it had no items: for what
    /// stays laid out under something that covers it.
    pub const fn inert() -> Self {
        Self(Some(Group {
            inert: true,
            ..Group::new(Arrangement::Geometric)
        }))
    }
}

/// The member of a group that last had the focus, or held what did.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Remembered(pub(crate) Option<NodeId>);
impl Component for Remembered {}

/// Which moves a group answers. Where they lead is up to the members'
/// boxes; see `geometric::toward`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Arrangement {
    Row,
    Column,
    Grid,
    Geometric,
}
