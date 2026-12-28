//! Navigation end to end: keys, intents and presses in; focus, events and
//! scrolling out.

use animation::AnimationModule;
use app::prelude::*;
use atlas::prelude::*;
use geometry::{Color, Insets, Point, Rect};
use interactivity::prelude::*;
use layout::prelude::*;
use navigation::prelude::*;
use paint::prelude::*;
use scroll::prelude::*;
use widgets::prelude::*;
use window::prelude::*;

/// What reached the app.
#[derive(Default)]
struct Log {
    clicks: Vec<(NodeId, Point)>,
    unhandled: Vec<NodeId>,
    stuck: Vec<(Option<NodeId>, NavDirection)>,
    backs: Vec<NodeId>,
    menus: Vec<NodeId>,
    adjusts: Vec<NavAdjust>,
}
impl Resource for Log {}

struct Fixture {
    app: App,
    win: NodeId,
}

/// A node that listens for the bubbling events.
struct Listener;
impl Build for Listener {
    type Widget = Listener;
}
impl Widget for Listener {
    type Builder = Listener;
    fn build(b: Listener, me: Handle<Self>, s: &mut Spawner<'_, Self>) -> Self {
        s.on::<NavBack>(me, |ctx, _| {
            let target = ctx.target();
            ctx.resource_mut::<Log>().backs.push(target);
        });
        s.on::<NavMenu>(me, |ctx, _| {
            let target = ctx.target();
            ctx.resource_mut::<Log>().menus.push(target);
        });
        b
    }
}

/// A node that takes Left and Right for itself.
struct Dial;
impl Build for Dial {
    type Widget = Dial;
}
impl Widget for Dial {
    type Builder = Dial;
    fn build(b: Dial, me: Handle<Self>, s: &mut Spawner<'_, Self>) -> Self {
        *s.component_mut::<LayoutStyle>(me).unwrap() = sized(50.0, 50.0);
        s.on::<NavAdjust>(me, |ctx, e| ctx.resource_mut::<Log>().adjusts.push(*e));
        b
    }
}

/// A 400×400 window with the keyboard.
fn fixture() -> Fixture {
    let mut app = App::new();
    app.add_module(LayoutModule)
        .add_module(PaintModule)
        .add_module(WindowModule)
        .add_module(InteractivityModule)
        .add_module(AnimationModule)
        .add_module(ScrollModule)
        .add_module(NavigationModule)
        .init_resource::<Log>()
        .system(|app: &mut App, e: &Emitted<Clicked>| {
            let position = e.event.position;
            let clicks = e.targets.iter().map(|&t| (t, position));
            app.resource_mut::<Log>().clicks.extend(clicks);
        })
        .system(|app: &mut App, e: &BackUnhandled| {
            app.resource_mut::<Log>().unhandled.push(e.0);
        })
        .system(|app: &mut App, e: &MoveUnhandled| {
            app.resource_mut::<Log>().stuck.push((e.from, e.direction));
        });
    let mut f = Fixture {
        win: app.root(),
        app,
    };
    f.win = f.window();
    f.app.resource_mut::<KeyboardWindow>().0 = Some(f.win);
    f
}

fn sized(w: f32, h: f32) -> LayoutStyle {
    LayoutStyle::default().size(px(w), px(h)).shrink(0.0)
}

fn at(x: f32, y: f32, w: f32, h: f32) -> LayoutStyle {
    sized(w, h)
        .absolute()
        .inset(Insets::new(px(y), auto(), auto(), px(x)))
}

impl Fixture {
    fn window(&mut self) -> NodeId {
        let style = LayoutStyle::default().column().size(px(400.0), px(400.0));
        self.app.spawn(self.app.root(), window().layout(style)).id()
    }
    fn group(&mut self, parent: NodeId, style: LayoutStyle, group: NavGroup) -> NodeId {
        self.app
            .spawn_with(parent, div().style(style), (group,))
            .id()
    }
    fn item(&mut self, parent: NodeId, style: LayoutStyle) -> NodeId {
        self.app
            .spawn_with(
                parent,
                // Drawn, so a press lands on it.
                div().style(style).background(Color::BLACK),
                (NavItem(true),),
            )
            .id()
    }
    /// `n` items of 50×50 in `parent`.
    fn items(&mut self, parent: NodeId, n: usize) -> Vec<NodeId> {
        (0..n)
            .map(|_| self.item(parent, sized(50.0, 50.0)))
            .collect()
    }
    /// A row group of `n` items, across the window.
    fn row(&mut self, n: usize) -> (NodeId, Vec<NodeId>) {
        let style = LayoutStyle::default().row().height(px(50.0));
        let row = self.group(self.win, style, NavGroup::row());
        (row, self.items(row, n))
    }
    fn send(&mut self, intent: NavIntent) {
        self.app.signal(intent);
        self.app.flush();
        self.app.tick();
    }
    fn go(&mut self, direction: NavDirection) -> Option<NodeId> {
        self.send(NavIntent::Move(direction));
        self.focused()
    }
    fn focus(&mut self, node: NodeId) {
        self.app.signal(FocusItem(node));
        self.app.tick();
        self.app.tick();
    }
    /// Focus `node`, showing.
    fn show(&mut self, node: NodeId) {
        self.focus(node);
        if !self.app.resource::<NavFocus>().is_visible() {
            self.send(NavIntent::Move(Right));
        }
        assert_eq!(self.focused(), Some(node));
    }
    fn focused(&self) -> Option<NodeId> {
        self.app.resource::<NavFocus>().focused(self.win)
    }
    fn key(&mut self, meaning: KeyMeaning) {
        self.app.signal(KeyboardInput {
            meaning,
            state: KeyState::Pressed,
            modifiers: Modifiers::default(),
        });
        self.app.flush();
        self.app.tick();
    }
    fn tap(&mut self, x: f32, y: f32) {
        for phase in [
            ContactPhase::Moved,
            ContactPhase::Pressed,
            ContactPhase::Released,
        ] {
            self.app.signal(ContactInput {
                window: self.win,
                contact: ContactId::Touch(0),
                phase,
                position: Point::new(x, y),
                time: 0,
            });
        }
        self.app.flush();
        self.app.tick();
    }
    fn hide(&mut self, node: NodeId) {
        self.app.component_mut::<LayoutStyle>(node).unwrap().display = Display::Hidden;
        self.app.tick();
        self.app.tick();
    }
    fn log(&self) -> &Log {
        self.app.resource::<Log>()
    }
    fn rect(&self, id: NodeId) -> Rect {
        self.app.component::<ComputedLayout>(id).unwrap().rect
    }
    /// The nodes with a ring on them.
    fn ringed(&self) -> Vec<NodeId> {
        let app = &self.app;
        app.descendants(app.root())
            .filter(|&id| app.component::<PassInput>(id).unwrap().0)
            .map(|ring| app.parent(ring).unwrap())
            .collect()
    }
}

use NavDirection::{Down, Left, Right, Up};

#[test]
fn the_first_intent_shows_the_focus_and_the_next_moves_it() {
    let mut f = fixture();
    let (_, items) = f.row(3);
    f.app.tick();
    assert_eq!(f.focused(), None);
    assert_eq!(f.go(Right), Some(items[0]));
    assert_eq!(f.go(Right), Some(items[1]));

    f.tap(300.0, 300.0);
    assert!(!f.app.resource::<NavFocus>().is_visible());
    assert_eq!(f.ringed(), []);
    f.send(NavIntent::Activate);
    assert_eq!(f.log().clicks, [], "nothing unseen is activated");
    assert_eq!(f.ringed(), [items[1]]);
    assert_eq!(f.go(Right), Some(items[2]));
}

#[test]
fn pressing_an_item_focuses_it_without_showing() {
    let mut f = fixture();
    let (_, items) = f.row(3);
    f.app.tick();
    f.tap(125.0, 25.0);
    assert_eq!(f.focused(), Some(items[2]));
    assert_eq!(f.ringed(), []);
}

#[test]
fn typing_hides_the_focus_but_a_space_activates() {
    let mut f = fixture();
    let (_, items) = f.row(2);
    f.show(items[1]);
    f.key(KeyMeaning::Text("1".into()));
    assert_eq!(f.ringed(), []);
    f.key(KeyMeaning::Enter);
    assert_eq!(f.log().clicks, [], "only shown again");
    assert_eq!(f.ringed(), [items[1]]);
    f.key(KeyMeaning::Text(" ".into()));
    assert_eq!(f.log().clicks.len(), 1, "a space activates");
    f.app.signal(KeyboardInput {
        meaning: KeyMeaning::Text(" ".into()),
        state: KeyState::Repeated,
        modifiers: Modifiers::default(),
    });
    f.app.flush();
    assert_eq!(f.log().clicks.len(), 1, "once, however long it is held");
    assert_eq!(f.ringed(), [items[1]]);
}

#[test]
fn activate_clicks_the_item_at_its_centre() {
    let mut f = fixture();
    let (_, items) = f.row(2);
    f.show(items[1]);
    f.key(KeyMeaning::Enter);
    f.key(KeyMeaning::Text(" ".into()));
    let click = (items[1], Point::new(75.0, 25.0));
    assert_eq!(f.log().clicks, [click, click]);
}

#[test]
fn a_group_passes_on_a_move_it_cannot_make() {
    let mut f = fixture();
    let (_, top) = f.row(3);
    let (_, bottom) = f.row(3);
    f.show(top[1]);
    assert_eq!(f.go(Down), Some(bottom[1]), "nearest, never having been in");
    assert_eq!(f.go(Right), Some(bottom[2]));
    assert_eq!(f.go(Right), Some(bottom[2]), "nothing that way");
    assert_eq!(f.go(Up), Some(top[1]), "remembered");
    assert_eq!(f.go(Down), Some(bottom[2]), "remembered");
}

#[test]
fn a_wrapping_grid_goes_by_the_columns_it_was_laid_out_in() {
    let mut f = fixture();
    let style = LayoutStyle::default().row().wrap().width(px(250.0));
    let grid = f.group(f.win, style, NavGroup::grid());
    let items = f.items(grid, 12);
    f.show(items[0]);
    assert_eq!(f.go(Down), Some(items[5]));
    f.go(Up);
    f.app.component_mut::<LayoutStyle>(grid).unwrap().width = px(300.0);
    f.app.tick();
    assert_eq!(f.go(Down), Some(items[6]), "wider now");
}

#[test]
fn a_reversed_row_goes_the_way_it_looks() {
    let mut f = fixture();
    let style = LayoutStyle::default().row_reverse().height(px(50.0));
    let row = f.group(f.win, style, NavGroup::row());
    let items = f.items(row, 3);
    f.show(items[0]);
    assert_eq!(f.go(Right), Some(items[0]), "at the right edge");
    assert_eq!(f.go(Left), Some(items[1]));
}

#[test]
fn entry_rules_choose_the_member() {
    let mut f = fixture();
    let (_, top) = f.row(3);
    let style = || LayoutStyle::default().row().height(px(50.0));
    let first = f.group(f.win, style(), NavGroup::row().entry(NavEntry::First));
    let firsts = f.items(first, 3);
    let near = f.group(f.win, style(), NavGroup::row().entry(NavEntry::Nearest));
    let nears = f.items(near, 3);
    let last = f.group(f.win, style(), NavGroup::row().entry(NavEntry::Last));
    let lasts = f.items(last, 3);
    f.show(top[2]);
    assert_eq!(f.go(Down), Some(firsts[0]));
    assert_eq!(f.go(Right), Some(firsts[1]));
    assert_eq!(f.go(Down), Some(nears[1]));
    assert_eq!(f.go(Right), Some(nears[2]));
    assert_eq!(f.go(Up), Some(firsts[0]), "first every time");
    assert_eq!(f.go(Down), Some(nears[0]), "nearest every time");
    assert_eq!(f.go(Down), Some(lasts[2]));
}

#[test]
fn an_empty_group_is_stepped_over() {
    let mut f = fixture();
    let (_, top) = f.row(1);
    f.row(0);
    let (_, bottom) = f.row(1);
    f.show(top[0]);
    assert_eq!(f.go(Down), Some(bottom[0]));
}

#[test]
fn tab_goes_round_the_groups_with_items_of_their_own() {
    let mut f = fixture();
    let (_, a) = f.row(2);
    let outer = f.group(f.win, LayoutStyle::default().column(), NavGroup::column());
    let inner = f.group(outer, LayoutStyle::default().row(), NavGroup::row());
    let b = f.items(inner, 2);
    f.show(a[1]);
    f.send(NavIntent::NextGroup);
    assert_eq!(f.focused(), Some(b[0]), "`outer` has none itself");
    f.send(NavIntent::NextGroup);
    assert_eq!(f.focused(), Some(a[1]), "round, and remembered");
    f.send(NavIntent::PreviousGroup);
    assert_eq!(f.focused(), Some(b[0]));
}

#[test]
fn tab_goes_down_the_window_past_items_between_groups() {
    let mut f = fixture();
    let (_, a) = f.row(2);
    let field = f.item(f.win, sized(50.0, 50.0));
    let (_, b) = f.row(2);
    let last = f.item(f.win, sized(50.0, 50.0));
    f.show(a[0]);
    let mut order = |intent| {
        [(); 4].map(|()| {
            f.send(intent);
            f.focused().unwrap()
        })
    };
    assert_eq!(order(NavIntent::NextGroup), [field, b[0], last, a[0]]);
    assert_eq!(order(NavIntent::PreviousGroup), [last, b[0], field, a[0]]);
}

#[test]
fn a_removed_item_passes_the_focus_to_what_took_its_place() {
    let mut f = fixture();
    let (_, items) = f.row(4);
    f.show(items[1]);
    f.app.remove(items[1]);
    f.app.tick();
    f.app.tick();
    assert_eq!(f.focused(), Some(items[2]));
    assert_eq!(f.ringed(), [items[2]]);
    f.show(items[3]);
    f.app.remove(items[3]);
    f.app.tick();
    assert_eq!(f.focused(), Some(items[2]), "the last: the one before");
}

#[test]
fn an_intent_right_after_a_removal_finds_the_new_place() {
    let mut f = fixture();
    let (_, items) = f.row(4);
    f.show(items[1]);
    f.app.remove(items[1]);
    f.app.signal(NavIntent::Move(Right));
    f.app.flush();
    assert_eq!(f.focused(), Some(items[3]), "on from the third");
}

#[test]
fn the_place_is_kept_current_as_siblings_come_and_go() {
    let mut f = fixture();
    let (row, items) = f.row(2);
    f.show(items[1]);
    // The item is first now, no longer second.
    f.app.remove(items[0]);
    f.app.tick();
    let after = f.items(row, 2);
    f.app.tick();
    f.app.remove(items[1]);
    f.app.tick();
    assert_eq!(f.focused(), Some(after[0]));
}

#[test]
fn hidden_and_disabled_items_lose_the_focus() {
    let mut f = fixture();
    let (_, items) = f.row(3);
    let (bottom, others) = f.row(1);
    f.show(items[0]);
    f.hide(items[0]);
    assert_eq!(f.focused(), Some(items[1]));
    f.app.component_mut::<NavItem>(items[1]).unwrap().0 = false;
    f.app.tick();
    assert_eq!(f.focused(), Some(items[2]));
    f.focus(others[0]);
    f.hide(bottom);
    assert_eq!(f.focused(), Some(items[2]), "with the whole group hidden");
}

#[test]
fn emptying_the_window_drops_the_focus() {
    let mut f = fixture();
    let (row, items) = f.row(2);
    f.show(items[0]);
    f.app.remove(row);
    f.app.tick();
    assert_eq!(f.focused(), None);
    f.send(NavIntent::Move(Right));
    f.send(NavIntent::Activate);
    assert_eq!(f.log().clicks, []);
}

#[test]
fn a_modal_group_takes_the_focus_keeps_it_and_gives_it_back() {
    let mut f = fixture();
    let (_, items) = f.row(3);
    f.show(items[1]);
    let dialog = f.group(
        f.win,
        at(100.0, 200.0, 200.0, 50.0).row(),
        NavGroup::row().modal(),
    );
    let buttons = f.items(dialog, 2);
    f.app.tick();
    assert_eq!(f.focused(), Some(buttons[0]));
    assert_eq!(f.go(Up), Some(buttons[0]));
    assert_eq!(f.go(Right), Some(buttons[1]));
    f.send(NavIntent::NextGroup);
    assert_eq!(f.focused(), Some(buttons[1]));
    f.focus(items[0]);
    assert_eq!(f.focused(), Some(buttons[1]), "not even by request");

    f.app.remove(dialog);
    f.app.tick();
    assert_eq!(f.focused(), Some(items[1]));
}

#[test]
fn an_inert_group_gives_up_the_focus_and_is_passed_by() {
    let mut f = fixture();
    let (_, above) = f.row(1);
    let (covered, items) = f.row(2);
    f.show(items[1]);
    let set = |f: &mut Fixture, group| {
        *f.app.component_mut::<NavGroup>(covered).unwrap() = group;
    };
    set(&mut f, NavGroup::inert());
    assert_eq!(f.go(Down), Some(above[0]));
    f.focus(items[0]);
    assert_eq!(f.focused(), Some(above[0]), "not even by request");
    f.send(NavIntent::NextGroup);
    assert_eq!(f.focused(), Some(above[0]));
    set(&mut f, NavGroup::row());
    assert_eq!(f.go(Down), Some(items[1]), "it remembers");

    set(&mut f, NavGroup::inert().modal());
    f.focus(above[0]);
    assert_eq!(f.focused(), Some(above[0]), "it doesn't trap the focus");
}

#[test]
fn back_reaches_a_dialog_with_nothing_focused_yet() {
    let mut f = fixture();
    let screen = f.app.spawn(f.win, Listener).id();
    let dialog = f.group(screen, sized(50.0, 50.0), NavGroup::row().modal());
    f.items(dialog, 1);
    f.app.tick();
    assert_eq!(f.focused(), None);
    f.key(KeyMeaning::Escape);
    assert_eq!(f.log().backs, [screen]);
    assert_eq!(f.log().unhandled, []);
}

#[test]
fn each_window_keeps_its_own_focus() {
    let mut f = fixture();
    let (_, items) = f.row(3);
    f.show(items[2]);
    let (first, other) = (f.win, f.window());
    f.win = other;
    let (_, others) = f.row(2);
    f.app.tick();
    f.app.resource_mut::<KeyboardWindow>().0 = Some(other);
    f.app.tick();
    assert_eq!(f.ringed(), [], "the first window's no longer shows");
    f.go(Right);
    assert_eq!(f.focused(), Some(others[0]));
    assert_eq!(f.ringed(), [others[0]]);

    f.app.resource_mut::<KeyboardWindow>().0 = Some(first);
    f.app.tick();
    assert_eq!(f.ringed(), [items[2]]);
    f.app.resource_mut::<KeyboardWindow>().0 = None;
    f.send(NavIntent::Move(Left));
    f.win = first;
    assert_eq!(f.focused(), Some(items[2]), "no keyboard, no intents");
}

#[test]
fn back_and_menu_go_to_the_nearest_listener() {
    let mut f = fixture();
    let (_, outside) = f.row(1);
    let screen = f.app.spawn(f.win, Listener).id();
    let inside = f.items(screen, 1);
    f.show(outside[0]);
    f.key(KeyMeaning::Escape);
    assert_eq!(f.log().unhandled, [f.win]);
    f.focus(inside[0]);
    f.key(KeyMeaning::Escape);
    f.key(KeyMeaning::Menu);
    assert_eq!(f.log().backs, [screen]);
    assert_eq!(f.log().menus, [screen]);
    assert_eq!(f.log().unhandled, [f.win], "handled this time");
}

#[test]
fn a_move_with_nowhere_to_go_is_signalled() {
    let mut f = fixture();
    let (row, items) = f.row(2);
    f.app.tick();
    f.go(Left);
    assert_eq!(f.log().stuck, [], "it only showed the focus");
    f.go(Right);
    assert_eq!(f.log().stuck, [], "it moved");
    assert_eq!(f.go(Right), Some(items[1]));
    assert_eq!(f.log().stuck, [(Some(items[1]), Right)]);
    f.app.remove(row);
    f.app.tick();
    f.go(Left);
    assert_eq!(f.log().stuck[1..], [(None, Left)]);
}

#[test]
fn an_item_that_adjusts_takes_left_and_right_once_the_focus_shows() {
    let mut f = fixture();
    let (row, items) = f.row(1);
    let dial = f.app.spawn_with(row, Dial, (NavItem(true),)).id();
    let (_, below) = f.row(1);
    f.focus(dial);
    assert_eq!(f.go(Left), Some(dial));
    assert_eq!(f.log().adjusts, [], "only shown");
    assert_eq!(f.go(Left), Some(dial));
    assert_eq!(f.go(Right), Some(dial));
    assert_eq!(f.log().adjusts, [NavAdjust::Left, NavAdjust::Right]);
    assert_eq!(f.go(Down), Some(below[0]), "the other moves leave it");
    f.show(items[0]);
    assert_eq!(f.go(Right), Some(dial), "and moves reach it");
}

#[test]
fn an_item_around_a_dial_adjusts_it() {
    let mut f = fixture();
    let (_, items) = f.row(2);
    let inner = f.app.spawn(items[0], Dial).id();
    f.show(items[0]);
    assert_eq!(f.go(Right), Some(items[0]));
    assert_eq!(f.log().adjusts, [NavAdjust::Right]);
    f.app.remove(inner);
    assert_eq!(f.go(Right), Some(items[1]), "moves again");
}

/// A control and, behind it, something that only hears taps.
struct Panel(NodeId);
struct PanelBuilder;
impl Build for PanelBuilder {
    type Widget = Panel;
}
impl Widget for Panel {
    type Builder = PanelBuilder;
    fn build(_: PanelBuilder, me: Handle<Self>, s: &mut Spawner<'_, Self>) -> Self {
        let control = s.spawn(me, div().style(sized(50.0, 50.0)));
        s.on::<Clicked>(me, |_, _| panic!("only by a tap"));
        s.clickable(control, |ctx, _| {
            ctx.resource_mut::<Log>().adjusts.push(NavAdjust::Left);
        });
        Panel(control.id())
    }
}

#[test]
fn clickable_makes_an_item_and_a_bare_listener_does_not() {
    let mut f = fixture();
    let panel = f.app.spawn(f.win, PanelBuilder);
    let control = f.app.widget::<Panel>(panel).unwrap().0;
    f.app.tick();
    f.show(control);
    f.app.signal(NavIntent::Activate);
    f.app.tick();
    assert_eq!(f.log().adjusts.len(), 1, "its handler ran");
}

#[test]
fn the_ring_fills_the_item_with_its_corners_and_takes_no_presses() {
    let mut f = fixture();
    let (row, _) = f.row(0);
    let look = div()
        .style(sized(80.0, 40.0))
        .background(Color::BLACK)
        .radius(8.0);
    let item = f.app.spawn_with(row, look, (NavItem(true),)).id();
    f.app.insert_resource(FocusRing {
        color: Color::rgb(1.0, 0.0, 0.0),
        width: 3.0,
    });
    f.show(item);
    f.app.tick();
    let ring = *f.app.children(item).unwrap().last().unwrap();
    assert_eq!(f.rect(ring), f.rect(item));
    let Paint::Quad(quad) = f.app.component::<Paint>(ring).unwrap() else {
        panic!("a ring is a quad");
    };
    assert_eq!(quad.radii, Corners::all(8.0));
    assert!(!quad.is_opaque, "or it would hide what it surrounds");
    assert_eq!(quad.border, Insets::all(3.0));
    assert_eq!(quad.border_color, Color::rgb(1.0, 0.0, 0.0));
}

#[test]
fn focusing_scrolls_the_item_into_view() {
    let mut f = fixture();
    let list = f
        .app
        .spawn_with(
            f.win,
            scrollable().style(sized(100.0, 120.0).block()),
            (NavGroup::column(),),
        )
        .id();
    let items = f.items(list, 6);
    let scrolled = |f: &Fixture| f.app.component::<Viewport>(list).unwrap().scroll.y;
    f.show(items[0]);
    f.go(Down);
    assert_eq!(scrolled(&f), 0.0, "already in view");
    f.go(Down);
    assert_eq!(scrolled(&f), 30.0, "just far enough");
    f.focus(items[5]);
    assert_eq!(scrolled(&f), 180.0);
    f.send(NavIntent::Activate);
    assert_eq!(
        f.log().clicks,
        [(items[5], Point::new(25.0, 95.0))],
        "clicked where it shows"
    );
}

/// Two items with a text field between them, in a column.
fn form() -> (Fixture, NodeId, NodeId, NodeId) {
    let mut f = fixture();
    let mut atlas = Atlas::new();
    let font = atlas
        .add_font(include_bytes!(
            "../../atlas/tests/fixtures/Inter-Regular.ttf"
        ))
        .unwrap();
    f.app.insert_resource(atlas);
    let column = f.group(f.win, LayoutStyle::default().column(), NavGroup::column());
    let above = f.item(column, sized(50.0, 50.0));
    let field = f
        .app
        .spawn_with(
            column,
            input(font).style(sized(100.0, 30.0)),
            (NavItem(true),),
        )
        .id();
    let below = f.item(column, sized(50.0, 50.0));
    f.app.tick();
    (f, above, field, below)
}

fn typing(f: &Fixture) -> Option<NodeId> {
    f.app.resource::<KeyboardFocus>().focused()
}

#[test]
fn a_focused_field_is_edited_until_the_focus_leaves() {
    let (mut f, above, field, below) = form();
    f.show(above);
    f.key(KeyMeaning::Down);
    assert_eq!(typing(&f), Some(field));
    f.key(KeyMeaning::Text("a".into()));
    f.key(KeyMeaning::Text(" ".into()));
    assert_eq!(f.ringed(), [field], "typing in a field keeps the ring");
    f.key(KeyMeaning::Left);
    assert_eq!(f.focused(), Some(field), "Left is the field's");
    assert_eq!(f.app.widget::<Input>(field).unwrap().text(), "a ");
    f.key(KeyMeaning::Down);
    assert_eq!((f.focused(), typing(&f)), (Some(below), None));
}

#[test]
fn back_stops_the_editing_first_and_activate_resumes_it() {
    let (mut f, _, field, _) = form();
    f.show(field);
    assert_eq!(typing(&f), Some(field));
    f.key(KeyMeaning::Escape);
    assert_eq!((f.focused(), typing(&f)), (Some(field), None));
    assert_eq!(f.log().unhandled, []);
    f.key(KeyMeaning::Enter);
    assert_eq!(typing(&f), Some(field));
    assert_eq!(f.log().clicks, []);
    f.key(KeyMeaning::Escape);
    f.key(KeyMeaning::Escape);
    assert_eq!(f.log().unhandled, [f.win]);
}

#[test]
fn a_field_focused_by_its_owner_is_where_the_focus_goes_on_from() {
    let (mut f, above, field, below) = form();
    f.show(above);
    f.app.resource_mut::<KeyboardFocus>().focus(field);
    f.key(KeyMeaning::Down);
    assert_eq!((f.focused(), typing(&f)), (Some(below), None));
}

#[test]
fn moving_on_from_a_pressed_field_needs_no_extra_key() {
    let (mut f, _, field, below) = form();
    f.tap(50.0, 65.0);
    assert_eq!((f.focused(), typing(&f)), (Some(field), Some(field)));
    f.key(KeyMeaning::Down);
    assert_eq!(f.focused(), Some(below));
}
