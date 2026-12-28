//! Reading the node tree as groups and their members. Nothing here writes.
//!
//! - A group's *members* are the items and non-empty groups nearest under
//!   it: the search stops at each one it finds.
//! - The *scope* is what the focus can't leave: a modal group, or the
//!   window.
//! - An item's *trail* is the groups from it out to the scope, each with the
//!   index of the member the item is in. Having one is what makes an item
//!   focusable now.
//! - A *run* is a stop for Tab: items in a row with the same innermost
//!   group.

use app::{App, NodeId};
use geometry::Rect;
use layout::{ComputedLayout, Viewport};

use crate::geometric::nearest;
use crate::group::{Arrangement, Group, NavEntry, NavGroup, NavItem, Remembered};

/// One group around an item, and which of its members holds the item.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Step {
    pub(crate) group: NodeId,
    pub(crate) index: usize,
}

fn group_of(app: &App, id: NodeId) -> Option<Group> {
    app.component::<NavGroup>(id).and_then(|g| g.0)
}

/// `id`'s group; a window without one is geometric.
pub(crate) fn group_or_geometric(app: &App, id: NodeId) -> Group {
    group_of(app, id).unwrap_or(Group::new(Arrangement::Geometric))
}

/// Whether `id` can have the focus now: a live item, not hidden.
pub(crate) fn is_available(app: &App, id: NodeId) -> bool {
    group_of(app, id).is_none()
        && app.component::<NavItem>(id).is_some_and(|i| i.0)
        && app
            .component::<ComputedLayout>(id)
            .is_some_and(|l| !l.rect.is_empty())
}

/// Where `id` shows in its window: its layout box, moved by the scrolling
/// around it.
pub(crate) fn on_screen(app: &App, id: NodeId) -> Rect {
    let rect = app
        .component::<ComputedLayout>(id)
        .map_or(Rect::ZERO, |l| l.rect);
    let origin = app
        .ancestors(id)
        .filter_map(|a| app.component::<Viewport>(a))
        .fold(rect.origin, |at, v| at - v.scroll);
    Rect { origin, ..rect }
}

/// The items and the groups with items nearest under `group`, in tree
/// order.
pub(crate) fn members(app: &App, group: NodeId) -> Vec<NodeId> {
    fn collect(app: &App, parent: NodeId, found: &mut Vec<NodeId>) {
        for &child in app.children(parent).unwrap_or_default() {
            if group_of(app, child).is_some() {
                if has_items(app, child) {
                    found.push(child);
                }
            } else if is_available(app, child) {
                found.push(child);
            } else {
                collect(app, child, found);
            }
        }
    }
    let mut found = Vec::new();
    collect(app, group, &mut found);
    found
}

fn has_items(app: &App, under: NodeId) -> bool {
    !group_of(app, under).is_some_and(|g| g.inert)
        && app
            .children(under)
            .unwrap_or_default()
            .iter()
            .any(|&child| is_available(app, child) || has_items(app, child))
}

/// What the focus can't leave now: the window's last modal group with
/// items, else the window.
pub(crate) fn scope(app: &App, window: NodeId) -> NodeId {
    app.descendants(window)
        .filter(|&id| group_of(app, id).is_some_and(|g| g.modal) && has_items(app, id))
        .last()
        .unwrap_or(window)
}

/// The groups around `item`, innermost first, `scope` last. `None` if the
/// focus can't be on `item`: it is not available, not in `scope`, or
/// inside another item.
pub(crate) fn trail(app: &App, scope: NodeId, item: NodeId) -> Option<Vec<Step>> {
    if !is_available(app, item) {
        return None;
    }
    let mut trail = Vec::new();
    let mut member = item;
    for group in app.ancestors(item) {
        if group != scope && group_of(app, group).is_none() {
            continue;
        }
        let index = members(app, group).iter().position(|&m| m == member)?;
        trail.push(Step { group, index });
        if group == scope {
            return Some(trail);
        }
        member = group;
    }
    None
}

/// The item to focus on going to `member`: itself, or one inside if it is
/// a group.
pub(crate) fn resolve(app: &App, member: NodeId, from: Option<Rect>) -> Option<NodeId> {
    if group_of(app, member).is_some() {
        enter(app, member, from)
    } else {
        Some(member)
    }
}

/// The item to focus on going into `group`. A move comes `from` a box, and
/// lands as the group's [`NavEntry`] says. Without one the focus is
/// returning: to the remembered member, else the first.
pub(crate) fn enter(app: &App, group: NodeId, from: Option<Rect>) -> Option<NodeId> {
    let members = members(app, group);
    let remembered = || {
        app.component::<Remembered>(group)
            .and_then(|r| r.0)
            .filter(|m| members.contains(m))
    };
    let closest = |from| nearest(from, &boxes(app, &members)).map(|i| members[i]);
    let first = members.first().copied();
    let last = members.last().copied();
    let member = match (from, group_or_geometric(app, group).entry) {
        (None, _) => remembered().or(first),
        (Some(from), NavEntry::Remembered) => remembered().or_else(|| closest(from)),
        (Some(from), NavEntry::Nearest) => closest(from),
        (Some(_), NavEntry::First) => first,
        (Some(_), NavEntry::Last) => last,
    }?;
    resolve(app, member, from)
}

pub(crate) fn boxes(app: &App, members: &[NodeId]) -> Vec<Rect> {
    members.iter().map(|&m| on_screen(app, m)).collect()
}

/// Items next to each other in tree order with the same innermost group: a
/// stop for Tab.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) group: NodeId,
    pub(crate) items: Vec<NodeId>,
}

/// Every item in `scope`, in tree order, as runs. A group with other groups
/// among its items has a run on each side of them, so the runs go down the
/// window as the items do.
pub(crate) fn runs(app: &App, scope: NodeId) -> Vec<Run> {
    fn collect(app: &App, group: NodeId, runs: &mut Vec<Run>) {
        for member in members(app, group) {
            if group_of(app, member).is_some() {
                collect(app, member, runs);
                continue;
            }
            match runs.last_mut() {
                Some(run) if run.group == group => run.items.push(member),
                _ => runs.push(Run {
                    group,
                    items: vec![member],
                }),
            }
        }
    }
    let mut runs = Vec::new();
    collect(app, scope, &mut runs);
    runs
}
