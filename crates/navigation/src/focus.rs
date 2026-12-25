//! Which item has the focus in each window, and keeping that true as the
//! tree and the layout change.
//!
//! Each window has a [`Spot`]: its item, and where that was. [`settle`]
//! checks the spot against the tree, [`place`] writes a new one, and
//! [`present`] makes it seen. The place is kept because a removed item can't
//! be asked where it was: by then its node is gone.

use std::collections::HashMap;

use app::{App, Emitted, NodeId, Resource, Signal};
use geometry::Rect;
use interactivity::{KeyboardWindow, Press};
use layout::LayoutDone;
use scroll::ScrollIntoView;
use window::{InWindow, Windows};

use crate::field;
use crate::geometric::nearest;
use crate::group::{Arrangement, NavItem, Remembered};
use crate::ring;
use crate::tree::{self, Step};

/// The focused item of each window, and whether the focus shows.
#[derive(Debug, Default)]
pub struct NavFocus {
    pub(crate) spots: HashMap<NodeId, Spot>,
    pub(crate) visible: bool,
    /// The last [`FocusItem`], until the next layout.
    requested: Option<NodeId>,
}
impl Resource for NavFocus {}

impl NavFocus {
    /// The item focused in `window`, whether or not that shows. One that
    /// was just removed is still named until the next layout.
    pub fn focused(&self, window: impl Into<NodeId>) -> Option<NodeId> {
        self.spots.get(&window.into()).map(|s| s.item)
    }

    /// Whether the focus shows: the last input was an intent, not a press
    /// or a character typed outside a text field.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub(crate) fn has_request(&self) -> bool {
        self.requested.is_some()
    }
}

/// Focus this item in its window, or, given a group, the item in it that
/// last had the focus, else its first. Carried out after the next layout,
/// so it can name a node just spawned. Doesn't show a hidden focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusItem(pub NodeId);
impl Signal for FocusItem {}

/// A focused item and where it was, to find what replaces it once it is
/// gone.
#[derive(Debug, Clone)]
pub(crate) struct Spot {
    pub(crate) item: NodeId,
    pub(crate) rect: Rect,
    /// The groups around it, innermost first.
    pub(crate) trail: Vec<Step>,
}

/// Focus `item` in `window`, and have the groups around it remember the
/// way there. `false`, changing nothing, if the focus can't be on it.
pub(crate) fn place(app: &mut App, window: NodeId, scope: NodeId, item: NodeId) -> bool {
    let Some(trail) = tree::trail(app, scope, item) else {
        return false;
    };
    let mut member = item;
    for step in &trail {
        if let Some(mut remembered) = app.component_mut::<Remembered>(step.group) {
            remembered.0 = Some(member);
        }
        member = step.group;
    }
    let rect = tree::on_screen(app, item);
    let spot = Spot { item, rect, trail };
    app.resource_mut::<NavFocus>().spots.insert(window, spot);
    true
}

/// Bring `window`'s focus up to date with the tree and return it, if there
/// is anything to focus.
pub(crate) fn settle(app: &mut App, window: NodeId, scope: NodeId) -> Option<NodeId> {
    // The field being typed into has the focus, whoever gave it the
    // keyboard.
    if let Some(field) = field::edited(app)
        && place(app, window, scope, field)
    {
        return Some(field);
    }
    let spot = app.resource::<NavFocus>().spots.get(&window)?.clone();
    if place(app, window, scope, spot.item) {
        return Some(spot.item);
    }
    let item = replacement(app, scope, &spot).or_else(|| tree::enter(app, scope, None));
    match item {
        Some(item) if place(app, window, scope, item) => Some(item),
        _ => {
            app.resource_mut::<NavFocus>().spots.remove(&window);
            None
        }
    }
}

/// What takes over from a spot that is gone: in the innermost group that
/// still has members, the one now in its place, else the last. `None` when
/// the spot was in another scope.
fn replacement(app: &App, scope: NodeId, spot: &Spot) -> Option<NodeId> {
    if spot.trail.last()?.group != scope {
        return None;
    }
    spot.trail.iter().find_map(|step| {
        let members = tree::members(app, step.group);
        let last = members.len().checked_sub(1)?;
        let i = match tree::group_or_geometric(app, step.group).arrangement {
            Arrangement::Geometric => nearest(spot.rect, &tree::boxes(app, &members))?,
            _ => step.index.min(last),
        };
        tree::resolve(app, members[i], Some(spot.rect))
    })
}

/// Make the focus on `item` seen and felt: typing stops going to any other
/// field, and if the focus shows, so does `item`.
pub(crate) fn present(app: &mut App, window: NodeId, item: NodeId) {
    if field::edited(app).is_some_and(|field| field != item) {
        field::leave(app);
    }
    if app.resource::<NavFocus>().visible {
        app.signal(ScrollIntoView(item));
        if app.resource::<KeyboardWindow>().0 == Some(window) && field::is_field(app, item) {
            field::edit(app, item);
        }
    }
    ring::sync(app);
}

fn window_of(app: &App, id: NodeId) -> Option<NodeId> {
    app.component::<InWindow>(id).and_then(|w| w.0)
}

pub(crate) fn on_focus_item(app: &mut App, e: &FocusItem) {
    app.resource_mut::<NavFocus>().requested = Some(e.0);
}

/// A press hides the focus, and moves it to the item pressed, if any, to
/// go on from there.
pub(crate) fn on_press(app: &mut App, e: &Emitted<Press>) {
    app.resource_mut::<NavFocus>().visible = false;
    // The targets run outwards, and an item inside an item isn't one.
    let item = e
        .targets
        .iter()
        .rev()
        .copied()
        .find(|&id| app.component::<NavItem>(id).is_some_and(|i| i.0));
    if let Some(item) = item
        && let Some(window) = window_of(app, item)
    {
        let scope = tree::scope(app, window);
        place(app, window, scope, item);
    }
    ring::sync(app);
}

/// Bring every focus up to date with the layout just done, then carry out
/// a [`FocusItem`].
pub(crate) fn on_layout_done(app: &mut App, e: &LayoutDone) {
    let focused: Vec<(NodeId, NodeId)> = app
        .resource::<NavFocus>()
        .spots
        .iter()
        .map(|(&window, spot)| (window, spot.item))
        .collect();
    for (window, item) in focused {
        if !app.resource::<Windows>().contains(window) {
            app.resource_mut::<NavFocus>().spots.remove(&window);
            continue;
        }
        if !e.roots.contains(&window) && tree::is_available(app, item) {
            continue;
        }
        let scope = tree::scope(app, window);
        match settle(app, window, scope) {
            Some(now) if now != item => present(app, window, now),
            Some(_) => {}
            None => ring::sync(app),
        }
    }
    if !app.resource::<NavFocus>().has_request() {
        return;
    }
    let Some(node) = app.resource_mut::<NavFocus>().requested.take() else {
        return;
    };
    if let Some(window) = window_of(app, node)
        && let Some(item) = tree::resolve(app, node, None)
    {
        let scope = tree::scope(app, window);
        if place(app, window, scope, item) {
            present(app, window, item);
        }
    }
}
