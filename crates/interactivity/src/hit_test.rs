//! The hit test: which nodes a contact at a position goes to, in dispatch
//! order.

use app::{App, Component, NodeId};
use geometry::{Point, Rect};
use layout::{ComputedLayout, Viewport};
use paint::Paint;

use crate::contacts::HitSet;
use crate::events::{Clicked, Enter, Exit, Press, PressCancelled, PressMoved, Release};
use crate::keyboard::Focusable;

/// When `true`, contacts pass through the node even if it draws, e.g. a
/// fade over usable content.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PassInput(pub bool);
impl Component for PassInput {}

/// The frontmost node under `window` whose `ComputedLayout.rect` contains
/// `position` and that [`takes_input`], then its ancestors under
/// `position`, the window last. Nodes behind it get nothing. With no such
/// node, the window alone. A later preorder index paints nearer, as in
/// `render`.
///
/// The walk carries, per node, the shift and clip its ancestors'
/// `Viewport`s impose: the node's rect is moved by `-shift` before the
/// test, and a point outside `clip` matches nothing below the clipping
/// node. A `Viewport` does not move or clip its own node.
///
/// A node whose `ComputedLayout` was never written by `LayoutModule` is
/// `Rect::default()`, which is zero-sized and so never matches; no
/// separate filter is needed for it.
pub(crate) fn hit_test(app: &App, window: NodeId, position: Point) -> HitSet {
    let mut matches = HitSet::new();
    let mut ancestors = Vec::new();
    walk(
        app,
        window,
        Point::default(),
        None,
        position,
        &mut matches,
        &mut ancestors,
    );
    matches.reverse();
    matches
}

/// Whether a contact stops at `id`: it draws, is focusable or has a
/// contact handler, and isn't [`PassInput`].
fn takes_input(app: &App, id: NodeId) -> bool {
    if app.component::<PassInput>(id).is_some_and(|p| p.0) {
        return false;
    }
    app.component::<Paint>(id)
        .is_some_and(|p| !p.is_invisible())
        || app.component::<Focusable>(id).is_some_and(|f| f.0)
        || app.listens::<Press>(id)
        || app.listens::<Release>(id)
        || app.listens::<Clicked>(id)
        || app.listens::<PressMoved>(id)
        || app.listens::<PressCancelled>(id)
        || app.listens::<Enter>(id)
        || app.listens::<Exit>(id)
}

fn walk(
    app: &App,
    id: NodeId,
    shift: Point,
    clip: Option<Rect>,
    position: Point,
    matches: &mut HitSet,
    ancestors: &mut Vec<NodeId>,
) {
    let layout = app
        .component::<ComputedLayout>(id)
        .copied()
        .unwrap_or_default();
    let rect = Rect {
        origin: layout.rect.origin - shift,
        size: layout.rect.size,
    };
    let inside = rect.contains(position) && clip.is_none_or(|c| c.contains(position));
    if inside {
        // The last match is frontmost. The window (no ancestors) always
        // matches, as the fallback.
        if ancestors.is_empty() || takes_input(app, id) {
            matches.clear();
            matches.extend_from_slice(ancestors);
            matches.push(id);
        }
        ancestors.push(id);
    }
    let (shift, clip) = match app.component::<Viewport>(id) {
        Some(v) => {
            let clip = if v.clip {
                let padding_box = rect.inset(layout.border);
                Some(clip.map_or(padding_box, |c| intersect(c, padding_box)))
            } else {
                clip
            };
            (shift + v.scroll, clip)
        }
        None => (shift, clip),
    };
    if let Some(children) = app.tree().children(id) {
        for &c in children {
            walk(app, c, shift, clip, position, matches, ancestors);
        }
    }
    if inside {
        ancestors.pop();
    }
}

/// The overlap of two rects; zero-sized (so it contains nothing) when
/// they do not meet.
fn intersect(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x().max(b.x()), a.y().max(b.y()));
    let (r, bt) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
    Rect::new(x, y, (r - x).max(0.0), (bt - y).max(0.0))
}

#[cfg(test)]
mod tests {
    use app::prelude::*;
    use geometry::{Color, Insets};
    use layout::prelude::*;
    use paint::{PaintModule, Quad};
    use window::prelude::*;

    use super::*;

    struct Leaf;
    impl Build for Leaf {
        type Widget = Leaf;
    }
    impl Widget for Leaf {
        type Builder = Leaf;
        fn build(b: Leaf, _: Handle<Self>, _: &mut Spawner<'_, Self>) -> Self {
            b
        }
    }

    /// Draws nothing, but listens for presses.
    struct Listener;
    impl Build for Listener {
        type Widget = Listener;
    }
    impl Widget for Listener {
        type Builder = Listener;
        fn build(b: Listener, me: Handle<Self>, s: &mut Spawner<'_, Self>) -> Self {
            s.on::<Press>(me, |_, _| {});
            b
        }
    }

    fn app() -> App {
        let mut app = App::new();
        app.add_module(LayoutModule)
            .add_module(WindowModule)
            .add_module(PaintModule)
            .register_component::<PassInput>()
            .register_component::<Focusable>();
        app
    }

    /// A visible paint.
    fn solid() -> Paint {
        Paint::Quad(Quad::new(Color::WHITE))
    }

    /// An absolutely positioned box at `(x, y)`, `w` by `h`, relative to
    /// its containing block.
    fn at(x: f32, y: f32, w: f32, h: f32) -> LayoutStyle {
        LayoutStyle::default()
            .absolute()
            .inset(Insets::new(px(y), auto(), auto(), px(x)))
            .size(px(w), px(h))
    }

    /// A 200x200 window; a 120x120 card absolutely positioned at (20, 20);
    /// a 40x40 button, the card's one flow child, so it sits at the
    /// card's content-box origin — window-relative rect (20, 20, 40, 40).
    fn scene() -> (App, NodeId, NodeId, NodeId) {
        let mut app = app();
        let win = app.spawn(
            app.root(),
            window().layout(LayoutStyle::default().size(px(200.0), px(200.0))),
        );
        let card = app.spawn_with(win, Leaf, (at(20.0, 20.0, 120.0, 120.0), solid()));
        let button = app.spawn_with(
            card,
            Leaf,
            (LayoutStyle::default().size(px(40.0), px(40.0)), solid()),
        );
        app.tick();
        (app, win.id(), card.id(), button.id())
    }

    #[test]
    fn matches_every_nesting_level_deepest_first_window_last() {
        let (app, win, card, button) = scene();
        assert_eq!(
            hit_test(&app, win, Point::new(30.0, 30.0)).into_vec(),
            vec![button, card, win]
        );
    }

    #[test]
    fn a_point_inside_the_card_but_outside_the_button_skips_the_button() {
        let (app, win, card, _) = scene();
        assert_eq!(
            hit_test(&app, win, Point::new(100.0, 100.0)).into_vec(),
            vec![card, win]
        );
    }

    #[test]
    fn a_point_outside_the_card_matches_only_the_window() {
        let (app, win, ..) = scene();
        assert_eq!(
            hit_test(&app, win, Point::new(150.0, 150.0)).into_vec(),
            vec![win]
        );
    }

    #[test]
    fn the_half_open_rule_holds_at_a_nested_edge() {
        let (app, win, card, button) = scene();
        // the button's rect is (20, 20, 40, 40); its right/bottom edge is 60.
        assert_eq!(
            hit_test(&app, win, Point::new(59.9, 59.9)).into_vec(),
            vec![button, card, win]
        );
        assert_eq!(
            hit_test(&app, win, Point::new(60.0, 59.9)).into_vec(),
            vec![card, win],
            "the right edge is excluded"
        );
        assert_eq!(
            hit_test(&app, win, Point::new(20.0, 20.0)).into_vec(),
            vec![button, card, win],
            "the top-left corner is included"
        );
    }

    #[test]
    fn a_point_outside_the_window_matches_nothing() {
        let (app, win, ..) = scene();
        assert!(hit_test(&app, win, Point::new(250.0, 250.0)).is_empty());
    }

    fn scroll(app: &mut App, id: NodeId, clip: bool, x: f32, y: f32) {
        *app.component_mut::<Viewport>(id).unwrap() = Viewport {
            clip,
            scroll: Point::new(x, y),
        };
    }

    #[test]
    fn scroll_shifts_descendants_not_the_node() {
        let (mut app, win, card, button) = scene();
        scroll(&mut app, card, false, 0.0, 30.0);
        // the button now sits at (20, -10, 40, 40).
        assert_eq!(
            hit_test(&app, win, Point::new(30.0, 30.0)).into_vec(),
            vec![card, win],
            "its old place misses"
        );
        assert_eq!(
            hit_test(&app, win, Point::new(30.0, 0.0)).into_vec(),
            vec![button, win],
            "30 px higher hits it, even outside the unclipped card"
        );
        assert_eq!(
            hit_test(&app, win, Point::new(100.0, 100.0)).into_vec(),
            vec![card, win],
            "the card is still hit at its own rect"
        );
    }

    #[test]
    fn clip_hides_descendants_outside_the_padding_box() {
        let (mut app, win, card, button) = scene();
        // push the button to (20, 140): below the card's box (20..140).
        scroll(&mut app, card, true, 0.0, -120.0);
        assert_eq!(
            hit_test(&app, win, Point::new(30.0, 150.0)).into_vec(),
            vec![win],
            "outside the clip, the button is not hit"
        );
        scroll(&mut app, card, true, 0.0, -50.0);
        // the button at (20, 70, 40, 40) is inside the clip.
        assert_eq!(
            hit_test(&app, win, Point::new(30.0, 80.0)).into_vec(),
            vec![button, card, win]
        );
    }

    #[test]
    fn nested_shifts_add_and_clips_intersect() {
        let (mut app, win, card, button) = scene();
        let deep = app
            .spawn_with(
                button,
                Leaf,
                (LayoutStyle::default().size(px(10.0), px(10.0)), solid()),
            )
            .id();
        app.tick();
        // deep's layout rect is (20, 20, 10, 10).
        scroll(&mut app, card, false, 0.0, 10.0);
        scroll(&mut app, button, true, 0.0, 5.0);
        // the button is at (20, 10, 40, 40); deep at (20, 5, 10, 10),
        // shifts 10 + 5 added, clipped to the button's box (y from 10).
        assert_eq!(
            hit_test(&app, win, Point::new(25.0, 12.0)).into_vec(),
            vec![deep, button, win]
        );
        assert_eq!(
            hit_test(&app, win, Point::new(25.0, 7.0)).into_vec(),
            vec![win],
            "deep is shifted there but outside the button's clip"
        );
        // an outer clip on the card (box 20..140) intersects the button's.
        scroll(&mut app, card, true, 0.0, 10.0);
        assert_eq!(
            hit_test(&app, win, Point::new(25.0, 12.0)).into_vec(),
            vec![win],
            "inside the button's clip, outside the card's"
        );
    }

    /// A 200x200 window holding a full-size node that draws, `behind`, and
    /// over it a full-size `overlay` spawned by `spawn` with a 100x100
    /// child that draws.
    fn layered(
        spawn: impl FnOnce(&mut App, NodeId, LayoutStyle) -> NodeId,
    ) -> (App, NodeId, NodeId, NodeId, NodeId) {
        let mut app = app();
        let win = app
            .spawn(
                app.root(),
                window().layout(LayoutStyle::default().size(px(200.0), px(200.0))),
            )
            .id();
        let full = LayoutStyle::default().absolute().size(px(200.0), px(200.0));
        let behind = app.spawn_with(win, Leaf, (full.clone(), solid())).id();
        let overlay = spawn(&mut app, win, full);
        let child = app
            .spawn_with(
                overlay,
                Leaf,
                (LayoutStyle::default().size(px(100.0), px(100.0)), solid()),
            )
            .id();
        app.tick();
        (app, win, behind, overlay, child)
    }

    #[test]
    fn what_is_behind_the_node_that_takes_it_gets_nothing() {
        let (app, win, _, overlay, child) =
            layered(|app, win, full| app.spawn_with(win, Leaf, (full, solid())).id());
        assert_eq!(
            hit_test(&app, win, Point::new(50.0, 50.0)).into_vec(),
            vec![child, overlay, win],
        );
        assert_eq!(
            hit_test(&app, win, Point::new(150.0, 150.0)).into_vec(),
            vec![overlay, win],
        );
    }

    #[test]
    fn a_node_that_neither_draws_nor_listens_is_passed_through() {
        let (app, win, behind, overlay, child) =
            layered(|app, win, full| app.spawn_with(win, Leaf, (full,)).id());
        assert_eq!(
            hit_test(&app, win, Point::new(150.0, 150.0)).into_vec(),
            vec![behind, win],
        );
        assert_eq!(
            hit_test(&app, win, Point::new(50.0, 50.0)).into_vec(),
            vec![child, overlay, win],
            "its child takes it, and it still gets it as an ancestor"
        );
    }

    #[test]
    fn a_node_that_listens_takes_it_without_drawing() {
        let (app, win, _, overlay, _) =
            layered(|app, win, full| app.spawn_with(win, Listener, (full,)).id());
        assert_eq!(
            hit_test(&app, win, Point::new(150.0, 150.0)).into_vec(),
            vec![overlay, win],
        );
    }

    #[test]
    fn pass_input_lets_a_node_draw_without_taking_it() {
        let (app, win, behind, _, _) = layered(|app, win, full| {
            app.spawn_with(win, Leaf, (full, solid(), PassInput(true)))
                .id()
        });
        assert_eq!(
            hit_test(&app, win, Point::new(150.0, 150.0)).into_vec(),
            vec![behind, win],
        );
    }

    #[test]
    fn an_invisible_paint_does_not_take_it() {
        let (app, win, behind, _, _) = layered(|app, win, full| {
            let clear = Paint::Quad(Quad::new(Color::rgba(0.0, 0.0, 0.0, 0.0)));
            app.spawn_with(win, Leaf, (full, clear)).id()
        });
        assert_eq!(
            hit_test(&app, win, Point::new(150.0, 150.0)).into_vec(),
            vec![behind, win],
        );
    }
}
