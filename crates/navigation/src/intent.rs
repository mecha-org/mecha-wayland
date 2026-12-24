//! What the user asked for, whatever they asked with, and doing it.

use app::{App, Event, NodeId, Signal};
use interactivity::{Clicked, ContactId, KeyboardWindow};

use crate::field;
use crate::focus::{NavFocus, place, present, settle};
use crate::geometric::{center, toward};
use crate::group::{Arrangement, Remembered};
use crate::ring;
use crate::tree;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavDirection {
    Up,
    Down,
    Left,
    Right,
}

/// A step of navigation, in the window that has the keyboard. Signalled by
/// each kind of input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavIntent {
    Move(NavDirection),
    /// To the next group with items of its own, round from the last to the
    /// first.
    NextGroup,
    PreviousGroup,
    /// Do what a tap on the item does.
    Activate,
    /// Leave the text field, else what the item is in.
    Back,
    /// Open what a long press or a right click on the item does.
    Menu,
}
impl Signal for NavIntent {}

/// [`NavIntent::Back`], at the nearest listener from the focused item up to
/// its window, which handles it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavBack;
impl Event for NavBack {}

/// [`NavIntent::Menu`], at the nearest listener from the focused item up to
/// its window, which handles it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavMenu;
impl Event for NavMenu {}

/// Nothing in this window listened for a [`NavBack`]: for the app to close
/// the window, or leave the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackUnhandled(pub NodeId);
impl Signal for BackUnhandled {}

pub(crate) fn on_intent(app: &mut App, intent: &NavIntent) {
    let Some(window) = app.resource::<KeyboardWindow>().0 else {
        return;
    };
    let scope = tree::scope(app, window);
    let focused = settle(app, window, scope);
    if *intent == NavIntent::Back {
        back(app, window, focused);
        return;
    }
    // A field being typed into shows where the user is by its caret.
    let shown = app.resource::<NavFocus>().visible || field::edited(app).is_some();
    app.resource_mut::<NavFocus>().visible = true;
    let Some(item) = focused.filter(|_| shown) else {
        if let Some(item) = focused.or_else(|| tree::enter(app, scope, None)) {
            go(app, window, scope, item);
        }
        return;
    };
    let to = match *intent {
        NavIntent::Move(direction) => neighbour(app, window, direction),
        NavIntent::NextGroup => cycle(app, window, scope, |i, len| (i + 1) % len),
        NavIntent::PreviousGroup => cycle(app, window, scope, |i, len| (i + len - 1) % len),
        NavIntent::Activate => {
            activate(app, item);
            None
        }
        NavIntent::Menu => {
            emit_up(app, NavMenu, item);
            None
        }
        NavIntent::Back => unreachable!("handled above"),
    };
    match to {
        Some(to) => go(app, window, scope, to),
        // It may have been hidden, with only a caret showing.
        None => ring::sync(app),
    }
}

fn go(app: &mut App, window: NodeId, scope: NodeId, item: NodeId) {
    if place(app, window, scope, item) {
        present(app, window, item);
    }
}

/// The item `direction` of the focused one, asking each group around it in
/// turn.
fn neighbour(app: &App, window: NodeId, direction: NavDirection) -> Option<NodeId> {
    let spot = app.resource::<NavFocus>().spots.get(&window)?;
    let mut from = spot.rect;
    for step in &spot.trail {
        let members = tree::members(app, step.group);
        let next = match tree::group_or_geometric(app, step.group).arrangement {
            Arrangement::Geometric => {
                toward(direction, from, spot.rect, &tree::boxes(app, &members))
            }
            ordered => ordered.step(step.index, members.len(), direction),
        };
        if let Some(next) = next {
            return tree::resolve(app, members[next], Some(spot.rect));
        }
        from = tree::on_screen(app, step.group);
    }
    None
}

/// The item to focus in the group `next` of the focused one's, out of how
/// many there are. `None` when there is no other.
fn cycle(
    app: &App,
    window: NodeId,
    scope: NodeId,
    next: impl Fn(usize, usize) -> usize,
) -> Option<NodeId> {
    let here = app
        .resource::<NavFocus>()
        .spots
        .get(&window)?
        .trail
        .first()?
        .group;
    let stops = tree::stops(app, scope);
    let i = stops.iter().position(|&g| g == here)?;
    let to = stops[next(i, stops.len())];
    if to == here {
        return None;
    }
    // Only its own items: those of a group inside it are another stop.
    let items = tree::own_items(app, to);
    app.component::<Remembered>(to)
        .and_then(|r| r.0)
        .filter(|m| items.contains(m))
        .or_else(|| items.first().copied())
}

fn activate(app: &mut App, item: NodeId) {
    if field::is_field(app, item) {
        field::edit(app, item);
        return;
    }
    let position = center(tree::on_screen(app, item));
    app.emit(
        Clicked {
            contact: ContactId::Mouse,
            position,
        },
        item,
    );
}

fn back(app: &mut App, window: NodeId, focused: Option<NodeId>) {
    if focused.is_some() && field::edited(app) == focused {
        field::leave(app);
        app.resource_mut::<NavFocus>().visible = true;
        ring::sync(app);
        return;
    }
    if !emit_up(app, NavBack, focused.unwrap_or(window)) {
        app.signal(BackUnhandled(window));
    }
}

/// Emit `event` at the nearest listener from `from` outwards. `false` if
/// there is none.
fn emit_up<E: Event>(app: &mut App, event: E, from: NodeId) -> bool {
    let listener = std::iter::once(from)
        .chain(app.ancestors(from))
        .find(|&id| app.listens::<E>(id));
    if let Some(id) = listener {
        app.emit(event, id);
    }
    listener.is_some()
}
