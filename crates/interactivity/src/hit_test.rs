//! The hit test: every node under a window whose `ComputedLayout` contains a
//! position, in dispatch order.

use app::{App, Component, NodeId};
use geometry::{Point, Rect};
use layout::{ComputedLayout, Viewport};

use crate::contacts::HitSet;

/// When `true` on a node whose hit rect contains the contact, nodes painted
/// behind it (earlier siblings and their subtrees) are excluded from the hit
/// set. Its own descendants and ancestors still receive hits as usual.
///
/// Use on in-window modal overlays (scrims, sheets, popups) so taps and focus
/// presses cannot leak through to controls underneath.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlockInput(pub bool);
impl Component for BlockInput {}

/// Every node under `window` (`window` included) whose `ComputedLayout.rect`
/// contains `position`, in frontmost-first dispatch order.
///
/// A preorder walk collects matches in paint order (back to front), then
/// reverses the list so it lines up with `render`'s rule that a later
/// preorder index paints nearer. Any matching node with [`BlockInput`]`(true)`
/// discards earlier matches other than its own matching ancestors, stopping
/// hits (and `Focusable` presses) from passing through to siblings behind it.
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
        if app.component::<BlockInput>(id).is_some_and(|b| b.0) {
            matches.clear();
            matches.extend_from_slice(ancestors);
        }
        matches.push(id);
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
    use geometry::Insets;
    use layout::prelude::*;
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

    fn app() -> App {
        let mut app = App::new();
        app.add_module(LayoutModule)
            .add_module(WindowModule)
            .register_component::<BlockInput>();
        app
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
        let card = app.spawn_with(win, Leaf, (at(20.0, 20.0, 120.0, 120.0),));
        let button = app.spawn_with(
            card,
            Leaf,
            (LayoutStyle::default().size(px(40.0), px(40.0)),),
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
                (LayoutStyle::default().size(px(10.0), px(10.0)),),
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

    #[test]
    fn block_input_stops_hits_from_reaching_earlier_siblings() {
        let mut app = App::new();
        app.add_module(LayoutModule)
            .add_module(WindowModule)
            .add_module(crate::InteractivityModule);
        let win = app
            .spawn(
                app.root(),
                window().layout(LayoutStyle::default().size(px(200.0), px(200.0))),
            )
            .id();
        let behind = app
            .spawn_with(
                win,
                Leaf,
                (LayoutStyle::default().absolute().size(px(200.0), px(200.0)),),
            )
            .id();
        let overlay = app
            .spawn_with(
                win,
                Leaf,
                (
                    LayoutStyle::default().absolute().size(px(200.0), px(200.0)),
                    BlockInput(true),
                ),
            )
            .id();
        let child = app
            .spawn_with(
                overlay,
                Leaf,
                (LayoutStyle::default().size(px(100.0), px(100.0)),),
            )
            .id();
        app.tick();

        assert_eq!(
            hit_test(&app, win, Point::new(50.0, 50.0)).into_vec(),
            vec![child, overlay, win],
            "overlay blocks earlier sibling while keeping its own descendants and ancestors"
        );
        assert_eq!(
            hit_test(&app, win, Point::new(150.0, 150.0)).into_vec(),
            vec![overlay, win],
            "scrim area blocks earlier sibling too"
        );

        app.component_mut::<BlockInput>(overlay).unwrap().0 = false;
        assert_eq!(
            hit_test(&app, win, Point::new(150.0, 150.0)).into_vec(),
            vec![overlay, behind, win],
            "BlockInput(false) passes hits through"
        );
    }
}
