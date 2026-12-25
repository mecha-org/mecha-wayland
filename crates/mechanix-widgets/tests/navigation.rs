//! The themed widgets as navigation items, with nothing said where they are
//! spawned.

use animation::AnimationModule;
use app::prelude::*;
use atlas::Atlas;
use interactivity::prelude::*;
use layout::prelude::*;
use mechanix_widgets::prelude::*;
use navigation::prelude::*;
use paint::prelude::*;
use scroll::prelude::*;
use theme::prelude::*;
use window::prelude::*;

/// A 400×400 window with the keyboard.
fn fixture() -> (App, NodeId) {
    let mut app = App::new();
    app.add_module(LayoutModule)
        .add_module(PaintModule)
        .add_module(WindowModule)
        .add_module(InteractivityModule)
        .add_module(AnimationModule)
        .add_module(ScrollModule)
        .add_module(NavigationModule)
        .add_module(MechanixTheme::dark());
    let mut atlas = Atlas::new();
    let font = atlas
        .add_font(include_bytes!(
            "../../atlas/tests/fixtures/Inter-Regular.ttf"
        ))
        .unwrap();
    app.insert_resource(atlas);
    app.insert_resource(FontBook::new(font));
    let style = LayoutStyle::default().size(px(400.0), px(400.0));
    let win = app.spawn(app.root(), window().layout(style)).id();
    app.resource_mut::<KeyboardWindow>().0 = Some(win);
    (app, win)
}

fn is_item(app: &App, id: impl Into<NodeId>) -> bool {
    app.component::<NavItem>(id).unwrap().0
}

/// Sets both widgets disabled or not.
struct SetDisabled(bool);
impl Event for SetDisabled {}

struct Host {
    button: Handle<Button>,
    slider: Handle<Slider>,
}
struct HostBuilder;
impl Build for HostBuilder {
    type Widget = Host;
}
impl Widget for Host {
    type Builder = HostBuilder;
    fn build(_: HostBuilder, me: Handle<Self>, s: &mut Spawner<'_, Self>) -> Self {
        let button = s.spawn(me, button().label("Go"));
        let slider = s.spawn(me, slider());
        s.on::<SetDisabled>(me, |ctx, e| {
            let (button, slider) = (ctx.me().button, ctx.me().slider);
            ctx.at(button).unwrap().set_disabled(e.0);
            ctx.at(slider).unwrap().set_disabled(e.0);
        });
        Host { button, slider }
    }
}

#[test]
fn buttons_and_sliders_are_items_while_enabled() {
    let (mut app, win) = fixture();
    let host = app.spawn(win, HostBuilder);
    let Host { button, slider } = *app.widget::<Host>(host).unwrap();
    assert!(is_item(&app, button) && is_item(&app, slider));
    for disabled in [true, false] {
        app.emit(SetDisabled(disabled), host);
        app.tick();
        assert_eq!(is_item(&app, button), !disabled);
        assert_eq!(is_item(&app, slider), !disabled);
    }
}

#[test]
fn what_starts_disabled_or_only_shows_a_value_is_no_item() {
    let (mut app, win) = fixture();
    let b = app.spawn(win, button().label("Go").disabled(true));
    let disabled = app.spawn(win, slider().disabled(true));
    let display = app.spawn(win, slider().interactive(false));
    assert!(!is_item(&app, b) && !is_item(&app, disabled) && !is_item(&app, display));
    app.tick();
    app.signal(NavIntent::Activate);
    app.tick();
    assert_eq!(app.resource::<NavFocus>().focused(win), None);
}

#[test]
fn the_ring_has_the_corners_the_button_shows() {
    let (mut app, win) = fixture();
    let b = app.spawn(win, button().label("Go"));
    app.tick();
    app.signal(NavIntent::Activate);
    app.tick();
    let radii = |id: NodeId| match app.component::<Paint>(id) {
        Some(Paint::Quad(quad)) => quad.radii,
        other => panic!("not a quad: {other:?}"),
    };
    let face = app.widget::<Button>(b).unwrap().native().id();
    let ring = *app.children(b).unwrap().last().unwrap();
    assert_ne!(ring, face);
    assert_ne!(radii(face), Default::default());
    assert_eq!(radii(ring), radii(face));
}
