//! The mark on the focused item. A child of the item, filling it, so it
//! scrolls, clips and moves with it.

use app::{App, NodeId, OnChanged, Resource};
use geometry::{Color, Corners};
use interactivity::{KeyboardWindow, PassInput};
use layout::{ComputedLayout, LayoutStyle, px};
use paint::{Paint, Quad};
use widgets::div;

use crate::focus::NavFocus;

/// How the ring around the focused item looks. It is drawn just inside the
/// item's box, with the item's own corners. White by default: set it from
/// the theme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FocusRing {
    pub color: Color,
    pub width: f32,
}
impl Resource for FocusRing {}

impl Default for FocusRing {
    fn default() -> Self {
        Self {
            color: Color::WHITE,
            width: 2.0,
        }
    }
}

/// The ring's node, while it shows.
#[derive(Debug, Default)]
pub(crate) struct RingNode(Option<NodeId>);
impl Resource for RingNode {}

/// Put the ring where it belongs: on the focused item of the window with
/// the keyboard, if the focus shows.
pub(crate) fn sync(app: &mut App) {
    let focus = app.resource::<NavFocus>();
    let item = app
        .resource::<KeyboardWindow>()
        .0
        .filter(|_| focus.is_visible())
        .and_then(|window| focus.focused(window))
        .filter(|&item| app.is_live(item));
    // It goes with its item when that is removed.
    let ring = app
        .resource::<RingNode>()
        .0
        .filter(|&ring| app.is_live(ring));
    let ring = match (item, ring) {
        (Some(item), Some(ring)) => {
            app.move_to(ring, item);
            Some(ring)
        }
        (Some(item), None) => {
            let style = LayoutStyle::default()
                .absolute()
                .inset(geometry::Insets::all(px(0.0)));
            let ring = app.spawn_with(item, div().style(style), (PassInput(true),));
            Some(ring.id())
        }
        (None, Some(ring)) => {
            app.remove(ring);
            None
        }
        (None, None) => None,
    };
    if let (Some(item), Some(ring)) = (item, ring) {
        let FocusRing { color, width } = *app.resource::<FocusRing>();
        let radii = corners(app, item);
        // Blended, not opaque: the item shows through the middle.
        let quad = Quad::default()
            .radii(radii)
            .border(width, color)
            .opaque(false);
        if let Some(mut paint) = app.component_mut::<Paint>(ring) {
            *paint = Paint::Quad(quad);
        }
    }
    app.resource_mut::<RingNode>().0 = ring;
}

/// The corners `item` is seen with: its own, or, if it paints nothing, those
/// of the first child that fills it, as a themed button's does.
fn corners(app: &App, item: NodeId) -> Corners<f32> {
    let of = |id| match app.component::<Paint>(id) {
        Some(Paint::Quad(quad)) => Some(quad.radii),
        Some(Paint::Polychrome(sprite)) => Some(sprite.radii),
        _ => None,
    };
    let rect = |id| app.component::<ComputedLayout>(id).map(|l| l.rect);
    let filling = |&id: &NodeId| rect(id) == rect(item);
    let children = app.children(item).unwrap_or_default();
    of(item)
        .or_else(|| children.iter().copied().filter(filling).find_map(of))
        .unwrap_or(Corners::all(0.0))
}

pub(crate) fn on_keyboard_window(app: &mut App, _: &OnChanged<KeyboardWindow>) {
    sync(app);
}

pub(crate) fn on_style(app: &mut App, _: &OnChanged<FocusRing>) {
    sync(app);
}
