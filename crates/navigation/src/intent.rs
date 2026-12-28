//! What the user asked for, whatever they asked with, and doing it.
//! [`on_intent`] is the way through the engine; the crate docs list its
//! steps.

use app::{App, Event, NodeId, Signal};
use interactivity::{Clicked, KeyboardWindow};

use crate::field;
use crate::focus::{NavFocus, place, present, settle};
use crate::geometric::{center, toward};
use crate::group::Remembered;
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
    /// To the next group in tree order, round from the last to the first.
    /// Items between two groups, in the group around them, are a stop of
    /// their own.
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

/// A move Left or Right, at the focused item if it listens for this, else
/// at the first node under it that does: it changes the item, as a slider's
/// value, instead of moving the focus.
/// Such an item is left with Up, Down or Tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavAdjust {
    Left,
    Right,
}
impl Event for NavAdjust {}

impl NavAdjust {
    fn from_direction(direction: NavDirection) -> Option<Self> {
        match direction {
            NavDirection::Left => Some(Self::Left),
            NavDirection::Right => Some(Self::Right),
            NavDirection::Up | NavDirection::Down => None,
        }
    }
}

/// [`NavIntent::Back`], at the nearest listener from the focused item up to
/// its window, which handles it. With nothing focused, from the modal group.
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

/// A [`NavIntent::Move`] had nowhere to go: for a screen to turn its page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveUnhandled {
    pub window: NodeId,
    /// The focused item, which keeps the focus. `None` when the window has
    /// no items.
    pub from: Option<NodeId>,
    pub direction: NavDirection,
}
impl Signal for MoveUnhandled {}

pub(crate) fn on_intent(app: &mut App, intent: &NavIntent) {
    let Some(window) = app.resource::<KeyboardWindow>().0 else {
        return;
    };
    let scope = tree::scope(app, window);
    let focused = settle(app, window, scope);
    if *intent == NavIntent::Back {
        back(app, scope, window, focused);
        return;
    }
    // A field being typed into shows where the user is by its caret.
    let shown = app.resource::<NavFocus>().visible || field::edited(app).is_some();
    app.resource_mut::<NavFocus>().visible = true;
    let Some(item) = focused.filter(|_| shown) else {
        if let Some(item) = focused.or_else(|| tree::enter(app, scope, None)) {
            go(app, window, scope, item);
        } else if let NavIntent::Move(direction) = *intent {
            app.signal(MoveUnhandled {
                window,
                from: None,
                direction,
            });
        }
        return;
    };
    let to = match *intent {
        NavIntent::Move(direction) => match NavAdjust::from_direction(direction) {
            Some(adjust) if let Some(target) = adjusts(app, item) => {
                app.emit(adjust, target);
                None
            }
            _ => {
                let to = neighbour(app, window, direction);
                if to.is_none() {
                    app.signal(MoveUnhandled {
                        window,
                        from: Some(item),
                        direction,
                    });
                }
                to
            }
        },
        NavIntent::NextGroup => cycle(app, scope, item, |i, len| (i + 1) % len),
        NavIntent::PreviousGroup => cycle(app, scope, item, |i, len| (i + len - 1) % len),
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
        let arrangement = tree::group_or_geometric(app, step.group).arrangement;
        let boxes = tree::boxes(app, &members);
        let next = toward(arrangement, direction, from, spot.rect, &boxes);
        if let Some(next) = next {
            return tree::resolve(app, members[next], Some(spot.rect));
        }
        from = tree::on_screen(app, step.group);
    }
    None
}

/// The item to focus in the run of items `next` of the focused one's, out
/// of how many there are: the one its group remembers, else the first.
/// `None` when there is no other run.
fn cycle(
    app: &App,
    scope: NodeId,
    focused: NodeId,
    next: impl Fn(usize, usize) -> usize,
) -> Option<NodeId> {
    let runs = tree::runs(app, scope);
    let here = runs.iter().position(|r| r.items.contains(&focused))?;
    let to = next(here, runs.len());
    if to == here {
        return None;
    }
    let run = &runs[to];
    app.component::<Remembered>(run.group)
        .and_then(|r| r.0)
        .filter(|m| run.items.contains(m))
        .or_else(|| run.items.first().copied())
}

/// Where a [`NavAdjust`] for `item` goes. An item made around a slider
/// needs no forwarding.
fn adjusts(app: &App, item: NodeId) -> Option<NodeId> {
    std::iter::once(item)
        .chain(app.descendants(item))
        .find(|&id| app.listens::<NavAdjust>(id))
}

fn activate(app: &mut App, item: NodeId) {
    if field::is_field(app, item) {
        field::edit(app, item);
        return;
    }
    let position = center(tree::on_screen(app, item));
    app.emit(
        Clicked {
            contact: None,
            position,
        },
        item,
    );
}

fn back(app: &mut App, scope: NodeId, window: NodeId, focused: Option<NodeId>) {
    if focused.is_some() && field::edited(app) == focused {
        field::leave(app);
        app.resource_mut::<NavFocus>().visible = true;
        ring::sync(app);
        return;
    }
    if !emit_up(app, NavBack, focused.unwrap_or(scope)) {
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
