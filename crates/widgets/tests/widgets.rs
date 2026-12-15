//! The four primitive widgets end to end: spawned, ticked, their
//! `Context` setters exercised, `OnChanged<Paint>`/`OnChanged<ComputedLayout>`
//! observed.

// TODO(revisions): these tests log Emitted<OnChanged<Paint>>/<ComputedLayout> to prove writes
// (and no-op writes) -> rewrite Paint checks on component revisions (step "component
// revisions") and layout checks on `Resized` (step "Resized"); delete what no longer applies.
#![allow(deprecated)]

use std::cell::RefCell;

use app::prelude::*;
use atlas::prelude::*;
use geometry::{Color, Corners, Insets, Rect};
use layout::prelude::*;
use paint::prelude::*;
use widgets::prelude::*;

// ── logging ─────────────────────────────────────────────────────────────

thread_local! {
    /// Every `Emitted<OnChanged<Paint>>` seen: its targets.
    static PAINTED: RefCell<Vec<Vec<NodeId>>> = const { RefCell::new(Vec::new()) };
    /// Every `Emitted<OnChanged<ComputedLayout>>` seen: its targets.
    static MOVED: RefCell<Vec<Vec<NodeId>>> = const { RefCell::new(Vec::new()) };
}

fn log_painted(_: &mut App, e: &Emitted<OnChanged<Paint>>) {
    PAINTED.with(|l| l.borrow_mut().push(e.targets.to_vec()));
}
fn log_moved(_: &mut App, e: &Emitted<OnChanged<ComputedLayout>>) {
    MOVED.with(|l| l.borrow_mut().push(e.targets.to_vec()));
}
fn take_painted() -> Vec<Vec<NodeId>> {
    PAINTED.with(|l| std::mem::take(&mut *l.borrow_mut()))
}
fn take_moved() -> Vec<Vec<NodeId>> {
    MOVED.with(|l| std::mem::take(&mut *l.borrow_mut()))
}

// ── fixtures ────────────────────────────────────────────────────────────

/// This test file's one event: run a stored action against a widget's
/// own `Context`. `Context` cannot be built directly outside `app`, so
/// every setter call below goes through a real dispatch.
struct Poke;
impl Event for Poke {}

/// Hosts one action against another node's `Context`, reached with
/// `Context::at`. Not generic over the target widget type: the target
/// type is fixed inside each test's own closure, so one concrete
/// `Controller` covers `Div`, `Text`, `Icon` and `Image` alike.
struct Controller;
type Act = Box<dyn FnMut(&mut Context<'_, Controller>)>;
struct ControllerBuilder(Act);
impl Build for ControllerBuilder {
    type Widget = Controller;
}
impl Widget for Controller {
    type Builder = ControllerBuilder;
    fn build(b: ControllerBuilder, me: Handle<Self>, s: &mut Spawner<'_, Self>) -> Self {
        let mut action = b.0;
        s.on::<Poke>(me, move |ctx, _| action(ctx));
        Controller
    }
}

fn poke(app: &mut App, id: NodeId) {
    app.emit(Poke, id);
    app.flush();
}

fn app() -> App {
    let mut app = App::new();
    app.add_module(LayoutModule)
        .add_module(PaintModule)
        // `InteractivityModule`'s, for the input; the rest needs windows.
        .register_component::<interactivity::Focusable>()
        .system(log_painted)
        .system(log_moved);
    app.insert_resource(Atlas::new());
    app
}

/// A `LayoutRoot` sized `width` by `height`, so a child's `auto` box
/// resolves against it.
fn root(app: &mut App, width: f32, height: f32) -> NodeId {
    app.spawn_with(
        app.root(),
        div().style(LayoutStyle::default().size(px(width), px(height))),
        (LayoutRoot(true),),
    )
    .id()
}

fn rect(app: &App, id: NodeId) -> Rect {
    app.component::<ComputedLayout>(id).unwrap().rect
}

// ── Div ─────────────────────────────────────────────────────────────────

#[test]
fn a_div_with_a_background_paints_a_quad_and_a_bare_div_paints_nothing() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let panel = app
        .spawn(
            root,
            div()
                .style(LayoutStyle::default().size(px(40.0), px(20.0)))
                .background(Color::rgb(0.2, 0.4, 0.8))
                .radius(4.0),
        )
        .id();
    let bare = app.spawn(root, div()).id();

    app.tick();
    assert_eq!(
        app.component::<Paint>(panel),
        Some(&Paint::Quad(
            Quad::new(Color::rgb(0.2, 0.4, 0.8)).radius(4.0)
        ))
    );
    assert_eq!(app.component::<Paint>(bare), Some(&Paint::None));
}

#[test]
fn div_context_set_background_fires_on_change_only() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let panel: Handle<Div> = app.spawn(root, div().background(Color::BLACK));
    app.tick();
    take_painted();

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(panel).unwrap().set_background(Color::WHITE);
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    assert_eq!(
        app.component::<Paint>(panel),
        Some(&Paint::Quad(Quad::new(Color::WHITE)))
    );
    assert_eq!(take_painted(), vec![vec![panel.id()]]);

    poke(&mut app, controller.id());
    app.tick();
    assert!(
        take_painted().is_empty(),
        "an equal colour fires no OnChanged<Paint>"
    );
}

#[test]
fn div_context_set_radius_and_set_border_rewrite_their_own_field() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let panel: Handle<Div> = app.spawn(root, div().background(Color::BLACK));

    let radius = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(panel).unwrap().set_radius(6.0);
        })),
    );
    poke(&mut app, radius.id());
    assert_eq!(
        app.component::<Paint>(panel),
        Some(&Paint::Quad(Quad::new(Color::BLACK).radius(6.0)))
    );

    let border = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(panel).unwrap().set_border(2.0, Color::WHITE);
        })),
    );
    poke(&mut app, border.id());
    assert_eq!(
        app.component::<Paint>(panel),
        Some(&Paint::Quad(
            Quad::new(Color::BLACK)
                .radius(6.0)
                .border(2.0, Color::WHITE)
        ))
    );
}

#[test]
fn div_context_set_radii_writes_per_corner_values_and_fires_on_change() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let panel: Handle<Div> = app.spawn(root, div().background(Color::BLACK));
    app.tick();
    take_painted();

    let radii = Corners::new(1.0, 2.0, 3.0, 4.0);
    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(panel).unwrap().set_radii(radii);
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    match app.component::<Paint>(panel).unwrap() {
        Paint::Quad(q) => assert_eq!(q.radii, radii),
        other => panic!("expected Quad, got {other:?}"),
    }
    assert_eq!(take_painted(), vec![vec![panel.id()]]);
}

// ── Text ────────────────────────────────────────────────────────────────

const INTER: &[u8] = include_bytes!("../../atlas/tests/fixtures/Inter-Regular.ttf");

#[test]
fn a_text_paints_a_monochrome_run_sized_to_its_content() {
    let mut app = app();
    let root = root(&mut app, 200.0, 100.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(root, text(font, "hi"));
    app.tick();
    match app.component::<Paint>(label).unwrap() {
        Paint::Monochrome(sprites) => assert_eq!(sprites.len(), 2),
        other => panic!("expected a Monochrome run, got {other:?}"),
    }
    assert!(rect(&app, label.id()).width() > 0.0);
    assert!(rect(&app, label.id()).height() > 0.0);
}

fn sprite_tiles(app: &App, id: NodeId) -> Vec<AtlasTile> {
    match app.component::<Paint>(id).unwrap() {
        Paint::Monochrome(sprites) => sprites.iter().map(|s| s.tile).collect(),
        other => panic!("expected a Monochrome run, got {other:?}"),
    }
}

fn fresh_tiles(app: &mut App, font: FontId, string: &str, px: u16) -> Vec<AtlasTile> {
    let mut atlas = app.resource_mut::<Atlas>();
    string
        .chars()
        .filter_map(|c| {
            let (f, id) = atlas.lookup(&[font], c)?;
            Some(atlas.glyph(f, id, px).tile)
        })
        .filter(|t| t.bounds.width() > 0.0)
        .collect()
}

#[test]
fn a_text_reshapes_on_rescale() {
    let mut app = app();
    let root = root(&mut app, 200.0, 100.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(root, text(font, "hi").size(16));
    app.tick();
    let size = rect(&app, label.id()).size;
    let before = sprite_tiles(&app, label.id());

    app.resource_mut::<Atlas>().set_scale(2.0);
    app.emit(Rescaled, label.id());
    app.tick();

    let after = sprite_tiles(&app, label.id());
    assert_ne!(before, after);
    assert_eq!(after, fresh_tiles(&mut app, font, "hi", 16));
    assert_eq!(rect(&app, label.id()).size, size, "Measure is unchanged");
}

#[test]
fn a_text_built_after_rescale_is_sharp() {
    let mut app = app();
    let root = root(&mut app, 200.0, 100.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    app.resource_mut::<Atlas>().set_scale(2.0);
    let label: Handle<Text> = app.spawn(root, text(font, "hi").size(16));
    app.tick();
    assert_eq!(
        sprite_tiles(&app, label.id()),
        fresh_tiles(&mut app, font, "hi", 16)
    );
}

#[test]
fn text_context_set_text_reshapes_and_relayouts() {
    let mut app = app();
    let root = root(&mut app, 200.0, 100.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(root, text(font, "hi"));
    app.tick();
    let before = rect(&app, label.id()).width();
    take_painted();
    take_moved();

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(label).unwrap().set_text("a much longer label");
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    let after = rect(&app, label.id()).width();
    assert!(after > before, "a longer string is a wider box");
    assert_eq!(take_painted(), vec![vec![label.id()]]);
    assert_eq!(take_moved(), vec![vec![label.id()]]);
}

#[test]
fn text_context_set_color_retints_without_reshaping_or_relayout() {
    let mut app = app();
    let root = root(&mut app, 200.0, 100.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(root, text(font, "hi").color(Color::WHITE));
    app.tick();
    let before = rect(&app, label.id());
    take_painted();
    take_moved();

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(label).unwrap().set_color(Color::BLACK);
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    assert_eq!(
        take_painted(),
        vec![vec![label.id()]],
        "the retint is a paint change"
    );
    assert!(
        take_moved().is_empty(),
        "no relayout: the glyphs did not move"
    );
    assert_eq!(rect(&app, label.id()), before);
    match app.component::<Paint>(label).unwrap() {
        Paint::Monochrome(sprites) => {
            assert!(sprites.iter().all(|s| s.color == Color::BLACK));
        }
        other => panic!("expected Monochrome, got {other:?}"),
    }

    // An equal colour is a no-op write: no second OnChanged<Paint>.
    let controller2 = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(label).unwrap().set_color(Color::BLACK);
        })),
    );
    poke(&mut app, controller2.id());
    app.tick();
    assert!(
        take_painted().is_empty(),
        "an equal colour fires no OnChanged<Paint>"
    );
}

#[test]
fn text_context_set_size_widens_the_box_and_fires_both_changes() {
    let mut app = app();
    let root = root(&mut app, 200.0, 100.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(root, text(font, "hi"));
    app.tick();
    let before = rect(&app, label.id()).width();
    take_painted();
    take_moved();

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(label).unwrap().set_size(48);
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    let after = rect(&app, label.id()).width();
    assert!(after > before, "a bigger px is a wider box");
    assert_eq!(take_painted(), vec![vec![label.id()]]);
    assert_eq!(take_moved(), vec![vec![label.id()]]);
}

#[test]
fn empty_text_paints_an_empty_run() {
    let mut app = app();
    let root = root(&mut app, 200.0, 100.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(root, text(font, ""));
    app.tick();
    assert_eq!(
        app.component::<Paint>(label),
        Some(&Paint::Monochrome(Vec::new()))
    );
    assert_eq!(rect(&app, label.id()).width(), 0.0);
}

/// The tile a sprite of the ellipsis carries in `font` at `px`.
fn ellipsis_tile(app: &mut App, font: FontId, px: u16) -> AtlasTile {
    fresh_tiles(app, font, "\u{2026}", px)[0]
}

#[test]
fn an_ellipsis_text_wider_than_its_row_shrinks_and_ends_in_an_ellipsis() {
    let mut app = app();
    let root = root(&mut app, 40.0, 20.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(
        root,
        text(font, "Hello world").overflow(TextOverflow::Ellipsis),
    );
    app.tick();
    assert!(
        rect(&app, label.id()).width() <= 40.0,
        "min-content is the ellipsis, so the flex item shrinks to its row"
    );
    let tiles = sprite_tiles(&app, label.id());
    assert!(tiles.len() < 10, "fewer than the ten inked glyphs");
    assert_eq!(tiles.last(), Some(&ellipsis_tile(&mut app, font, 16)));
}

#[test]
fn an_ellipsis_text_that_fits_is_drawn_whole() {
    let mut app = app();
    let root = root(&mut app, 200.0, 20.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(root, text(font, "Hello").overflow(TextOverflow::Ellipsis));
    app.tick();
    assert_eq!(
        sprite_tiles(&app, label.id()),
        fresh_tiles(&mut app, font, "Hello", 16),
        "a box rounded from the pen does not cut the line"
    );
}

#[test]
fn widening_an_ellipsis_texts_row_restores_the_whole_line() {
    let mut app = app();
    let root = root(&mut app, 40.0, 20.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(
        root,
        text(font, "Hello world").overflow(TextOverflow::Ellipsis),
    );
    app.tick();
    assert!(sprite_tiles(&app, label.id()).len() < 10);

    app.component_mut::<LayoutStyle>(root).unwrap().width = px(400.0);
    app.tick();
    assert_eq!(
        sprite_tiles(&app, label.id()),
        fresh_tiles(&mut app, font, "Hello world", 16)
    );
}

#[test]
fn a_clip_text_keeps_its_whole_line_in_a_narrow_row() {
    let mut app = app();
    let root = root(&mut app, 40.0, 20.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(root, text(font, "Hello world"));
    app.tick();
    assert_eq!(
        sprite_tiles(&app, label.id()),
        fresh_tiles(&mut app, font, "Hello world", 16)
    );
}

#[test]
fn text_context_set_overflow_cuts_a_fixed_box_without_a_layout_change() {
    let mut app = app();
    let root = root(&mut app, 200.0, 20.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(
        root,
        text(font, "Hello world").style(LayoutStyle::default().width(px(40.0))),
    );
    app.tick();
    assert_eq!(sprite_tiles(&app, label.id()).len(), 10);
    take_moved();

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(label).unwrap().set_overflow(TextOverflow::Ellipsis);
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    assert!(
        !take_moved().iter().flatten().any(|&id| id == label.id()),
        "the fixed box did not move, so no layout change refitted it"
    );
    let tiles = sprite_tiles(&app, label.id());
    assert!(tiles.len() < 10);
    assert_eq!(tiles.last(), Some(&ellipsis_tile(&mut app, font, 16)));
}

#[test]
fn an_ellipsis_text_switched_to_clip_and_back_is_cut_to_its_row_again() {
    let mut app = app();
    let root = root(&mut app, 40.0, 20.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(
        root,
        text(font, "Hello world").overflow(TextOverflow::Ellipsis),
    );
    app.tick();
    let cut = sprite_tiles(&app, label.id());
    assert!(cut.len() < 10);

    let set = |app: &mut App, overflow: TextOverflow| {
        let controller = app.spawn(
            app.root(),
            ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
                ctx.at(label).unwrap().set_overflow(overflow);
            })),
        );
        poke(app, controller.id());
        app.tick();
    };
    set(&mut app, TextOverflow::Clip);
    assert_eq!(
        sprite_tiles(&app, label.id()).len(),
        10,
        "clip draws it whole"
    );
    set(&mut app, TextOverflow::Ellipsis);
    assert_eq!(
        sprite_tiles(&app, label.id()),
        cut,
        "back in its 40 px row, it is cut as before, not fitted to the wider clip box"
    );
}

#[test]
fn an_ellipsis_text_refits_as_set_text_and_set_size_grow_and_shrink_it() {
    let mut app = app();
    let root = root(&mut app, 120.0, 100.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let label: Handle<Text> = app.spawn(
        root,
        text(font, "Hi").size(16).overflow(TextOverflow::Ellipsis),
    );
    app.tick();

    // Runs one setter on the label through a real dispatch, then ticks.
    type Act = Box<dyn FnMut(&mut Context<'_, Text>)>;
    let act = |app: &mut App, f: Act| {
        let mut f = f;
        let controller = app.spawn(
            app.root(),
            ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
                f(&mut ctx.at(label).unwrap());
            })),
        );
        poke(app, controller.id());
        app.tick();
    };
    let whole = |app: &mut App, s: &str, px: u16, why: &str| {
        assert_eq!(
            sprite_tiles(app, label.id()),
            fresh_tiles(app, font, s, px),
            "{why}: drawn whole"
        );
    };
    let cut = |app: &mut App, s: &str, px: u16, why: &str| {
        let tiles = sprite_tiles(app, label.id());
        assert!(
            tiles.len() < fresh_tiles(app, font, s, px).len(),
            "{why}: fewer glyphs than the whole line"
        );
        assert_eq!(
            tiles.last(),
            Some(&ellipsis_tile(app, font, px)),
            "{why}: ends in the ellipsis"
        );
        assert!(
            rect(app, label.id()).width() <= 120.0,
            "{why}: box within the row"
        );
    };

    whole(&mut app, "Hi", 16, "short text at build");

    let long = "Hello world, how are you doing today";
    act(&mut app, Box::new(move |c| c.set_text(long)));
    cut(&mut app, long, 16, "set_text longer");

    act(&mut app, Box::new(|c| c.set_text("Hi")));
    whole(&mut app, "Hi", 16, "set_text shorter");

    act(&mut app, Box::new(|c| c.set_text("Hello")));
    whole(&mut app, "Hello", 16, "set_text that still fits");

    act(&mut app, Box::new(|c| c.set_size(64)));
    cut(&mut app, "Hello", 64, "set_size larger");

    act(&mut app, Box::new(|c| c.set_size(16)));
    whole(&mut app, "Hello", 16, "set_size back down");
}

// ── Icon ────────────────────────────────────────────────────────────────

fn icon_sprite(app: &mut App) -> SpriteId {
    app.resource_mut::<Atlas>()
        .insert(
            Class::Icon,
            &Bitmap {
                width: 8,
                height: 8,
                format: Format::R8,
                pixels: vec![255; 64],
            },
        )
        .unwrap()
}

#[test]
fn an_icon_paints_one_tinted_sprite_at_its_master_size() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let sprite = icon_sprite(&mut app);
    let glyph: Handle<Icon> = app.spawn(root, icon(sprite).color(Color::rgb(1.0, 0.0, 0.0)));
    app.tick();
    match app.component::<Paint>(glyph).unwrap() {
        Paint::Monochrome(sprites) => {
            assert_eq!(sprites.len(), 1);
            assert_eq!(sprites[0].color, Color::rgb(1.0, 0.0, 0.0));
            assert_eq!(sprites[0].size, geometry::Size::new(8.0, 8.0));
        }
        other => panic!("expected Monochrome, got {other:?}"),
    }
    assert_eq!(rect(&app, glyph.id()).width(), 8.0);
}

#[test]
fn icon_context_set_color_does_not_move_the_box() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let sprite = icon_sprite(&mut app);
    let glyph: Handle<Icon> = app.spawn(root, icon(sprite));
    app.tick();
    take_painted();
    take_moved();

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(glyph).unwrap().set_color(Color::rgb(0.0, 1.0, 0.0));
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    assert_eq!(take_painted(), vec![vec![glyph.id()]]);
    assert!(
        take_moved().is_empty(),
        "a retint alone does not move the box"
    );

    let controller2 = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(glyph).unwrap().set_color(Color::rgb(0.0, 1.0, 0.0));
        })),
    );
    poke(&mut app, controller2.id());
    app.tick();
    assert!(
        take_painted().is_empty(),
        "an equal colour fires no OnChanged<Paint>"
    );
}

#[test]
fn icon_context_set_size_resizes_without_touching_the_atlas() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let sprite = icon_sprite(&mut app);
    let glyph: Handle<Icon> = app.spawn(root, icon(sprite));
    app.tick();
    take_moved();

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(glyph)
                .unwrap()
                .set_size(geometry::Size::new(16.0, 16.0));
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    assert_eq!(rect(&app, glyph.id()).width(), 16.0);
    assert_eq!(take_moved(), vec![vec![glyph.id()]]);
}

#[test]
fn icon_context_set_sprite_swaps_the_tile_and_keeps_color() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let sprite = icon_sprite(&mut app);
    let glyph: Handle<Icon> = app.spawn(root, icon(sprite).color(Color::rgb(1.0, 0.0, 0.0)));
    app.tick();
    let other_sprite = icon_sprite(&mut app);

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(glyph).unwrap().set_sprite(other_sprite);
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    assert_eq!(
        rect(&app, glyph.id()).width(),
        8.0,
        "the new sprite's own master size"
    );
    match app.component::<Paint>(glyph).unwrap() {
        Paint::Monochrome(sprites) => assert_eq!(sprites[0].color, Color::rgb(1.0, 0.0, 0.0)),
        other => panic!("expected Monochrome, got {other:?}"),
    }
}

// ── Image ───────────────────────────────────────────────────────────────

fn image_sprite(app: &mut App) -> SpriteId {
    app.resource_mut::<Atlas>()
        .insert(
            Class::Image,
            &Bitmap {
                width: 4,
                height: 4,
                format: Format::Rgba8,
                pixels: vec![255; 4 * 4 * 4],
            },
        )
        .unwrap()
}

#[test]
fn an_image_paints_one_polychrome_sprite_with_the_builders_look() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let sprite = image_sprite(&mut app);
    let photo: Handle<Image> =
        app.spawn(root, image(sprite).radius(2.0).opacity(0.5).grayscale(true));
    app.tick();
    match app.component::<Paint>(photo).unwrap() {
        Paint::Polychrome(p) => {
            assert_eq!(p.radii, Corners::all(2.0));
            assert_eq!(p.opacity, 0.5);
            assert!(p.grayscale);
        }
        other => panic!("expected Polychrome, got {other:?}"),
    }
    assert_eq!(rect(&app, photo.id()).width(), 4.0);
}

#[test]
fn image_context_set_opacity_and_set_grayscale_change_only_their_own_field() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let sprite = image_sprite(&mut app);
    let photo: Handle<Image> = app.spawn(root, image(sprite).radius(2.0));
    app.tick();
    take_painted();
    take_moved();

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(photo).unwrap().set_opacity(0.25);
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    match app.component::<Paint>(photo).unwrap() {
        Paint::Polychrome(p) => {
            assert_eq!(p.opacity, 0.25);
            assert_eq!(
                p.radii,
                Corners::all(2.0),
                "set_opacity did not touch radii"
            );
        }
        other => panic!("expected Polychrome, got {other:?}"),
    }
    assert_eq!(take_painted(), vec![vec![photo.id()]]);
    assert!(
        take_moved().is_empty(),
        "opacity alone does not move the box"
    );

    let controller2 = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(photo).unwrap().set_grayscale(true);
        })),
    );
    poke(&mut app, controller2.id());
    app.tick();
    match app.component::<Paint>(photo).unwrap() {
        Paint::Polychrome(p) => {
            assert!(p.grayscale);
            assert_eq!(p.opacity, 0.25, "set_grayscale did not touch opacity");
        }
        other => panic!("expected Polychrome, got {other:?}"),
    }

    // An equal opacity is a no-op write: no further OnChanged<Paint>.
    take_painted();
    let controller3 = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(photo).unwrap().set_opacity(0.25);
        })),
    );
    poke(&mut app, controller3.id());
    app.tick();
    assert!(
        take_painted().is_empty(),
        "an equal opacity fires no OnChanged<Paint>"
    );
}

#[test]
fn image_context_set_radius_and_set_radii_change_only_radii() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let sprite = image_sprite(&mut app);
    let photo: Handle<Image> = app.spawn(root, image(sprite).opacity(0.5).grayscale(true));
    app.tick();
    take_painted();

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(photo).unwrap().set_radius(5.0);
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    match app.component::<Paint>(photo).unwrap() {
        Paint::Polychrome(p) => {
            assert_eq!(p.radii, Corners::all(5.0));
            assert_eq!(p.opacity, 0.5, "set_radius did not touch opacity");
            assert!(p.grayscale, "set_radius did not touch grayscale");
        }
        other => panic!("expected Polychrome, got {other:?}"),
    }
    assert_eq!(take_painted(), vec![vec![photo.id()]]);

    let radii = Corners::new(1.0, 2.0, 3.0, 4.0);
    let controller2 = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(photo).unwrap().set_radii(radii);
        })),
    );
    poke(&mut app, controller2.id());
    app.tick();
    match app.component::<Paint>(photo).unwrap() {
        Paint::Polychrome(p) => {
            assert_eq!(p.radii, radii);
            assert_eq!(p.opacity, 0.5, "set_radii did not touch opacity");
            assert!(p.grayscale, "set_radii did not touch grayscale");
        }
        other => panic!("expected Polychrome, got {other:?}"),
    }
}

#[test]
fn image_context_set_sprite_changes_the_box_and_keeps_the_look() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let sprite = image_sprite(&mut app);
    let photo: Handle<Image> = app.spawn(root, image(sprite).opacity(0.5));
    app.tick();
    take_moved();

    let bigger = app
        .resource_mut::<Atlas>()
        .insert(
            Class::Image,
            &Bitmap {
                width: 8,
                height: 8,
                format: Format::Rgba8,
                pixels: vec![255; 8 * 8 * 4],
            },
        )
        .unwrap();

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(photo).unwrap().set_sprite(bigger);
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    assert_eq!(rect(&app, photo.id()).width(), 8.0);
    match app.component::<Paint>(photo).unwrap() {
        Paint::Polychrome(p) => assert_eq!(p.opacity, 0.5, "set_sprite kept the opacity"),
        other => panic!("expected Polychrome, got {other:?}"),
    }
    assert_eq!(take_moved(), vec![vec![photo.id()]]);
}

// ── StyleContext reaches a real widget here too ─────────────────────────

#[test]
fn style_context_reaches_a_div_through_its_context() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let panel: Handle<Div> = app.spawn(root, div());
    app.tick();
    take_moved();

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(panel).unwrap().set_width(px(50.0));
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    assert_eq!(rect(&app, panel.id()).width(), 50.0);
    assert_eq!(take_moved(), vec![vec![panel.id()]]);
}

// ── Button ──────────────────────────────────────────────────────────────

#[test]
fn button_paints_quad_and_updates_on_pointer_events() {
    use geometry::Point;
    use interactivity::prelude::{Enter, Exit, Press, Release};

    let mut app = app();
    let root = root(&mut app, 100.0, 40.0);
    let btn: Handle<Button> = app.spawn(
        root,
        button()
            .background(Color::BLACK)
            .hover_background(Color::rgba(0.2, 0.2, 0.2, 1.0))
            .pressed_background(Color::rgba(0.4, 0.4, 0.4, 1.0))
            .radius(Corners::all(8.0)),
    );
    app.tick();

    assert_eq!(
        app.widget::<Button>(btn).unwrap().state,
        WidgetState::Enabled
    );
    match app.component::<Paint>(btn).unwrap() {
        Paint::Quad(q) => {
            assert_eq!(q.color, Color::BLACK);
            assert_eq!(q.radii, Corners::all(8.0));
        }
        other => panic!("expected Quad, got {other:?}"),
    }

    use interactivity::ContactId;

    // Pointer Enter -> Hovered
    app.emit(
        Enter {
            contact: ContactId::Mouse,
            position: Point::ZERO,
        },
        btn.id(),
    );
    app.flush();
    assert_eq!(
        app.widget::<Button>(btn).unwrap().state,
        WidgetState::Hovered
    );
    match app.component::<Paint>(btn).unwrap() {
        Paint::Quad(q) => assert_eq!(q.color, Color::rgba(0.2, 0.2, 0.2, 1.0)),
        other => panic!("expected Quad, got {other:?}"),
    }

    // Pointer Press -> Pressed
    app.emit(
        Press {
            contact: ContactId::Mouse,
            position: Point::ZERO,
            time: 0,
        },
        btn.id(),
    );
    app.flush();
    assert_eq!(
        app.widget::<Button>(btn).unwrap().state,
        WidgetState::Pressed
    );
    match app.component::<Paint>(btn).unwrap() {
        Paint::Quad(q) => assert_eq!(q.color, Color::rgba(0.4, 0.4, 0.4, 1.0)),
        other => panic!("expected Quad, got {other:?}"),
    }

    // Pointer Release -> Hovered
    app.emit(
        Release {
            contact: ContactId::Mouse,
            position: Point::ZERO,
            time: 0,
        },
        btn.id(),
    );
    app.flush();
    assert_eq!(
        app.widget::<Button>(btn).unwrap().state,
        WidgetState::Hovered
    );
    match app.component::<Paint>(btn).unwrap() {
        Paint::Quad(q) => assert_eq!(q.color, Color::rgba(0.2, 0.2, 0.2, 1.0)),
        other => panic!("expected Quad, got {other:?}"),
    }

    // Pointer Exit -> Enabled
    app.emit(
        Exit {
            contact: ContactId::Mouse,
            position: Point::ZERO,
        },
        btn.id(),
    );
    app.flush();
    assert_eq!(
        app.widget::<Button>(btn).unwrap().state,
        WidgetState::Enabled
    );
    match app.component::<Paint>(btn).unwrap() {
        Paint::Quad(q) => assert_eq!(q.color, Color::BLACK),
        other => panic!("expected Quad, got {other:?}"),
    }
}

#[test]
fn button_context_setters_mutate_props_and_paint() {
    let mut app = app();
    let root = root(&mut app, 100.0, 40.0);
    let btn: Handle<Button> = app.spawn(root, button().background(Color::BLACK));
    app.tick();

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            let mut c = ctx.at(btn).unwrap();
            c.set_background(Color::WHITE);
            c.set_radius(Corners::all(12.0));
            c.set_disabled(true);
        })),
    );
    poke(&mut app, controller.id());
    app.tick();

    let b = app.widget::<Button>(btn).unwrap();
    assert_eq!(b.state, WidgetState::Disabled);
    assert!(b.is_disabled());
    match app.component::<Paint>(btn).unwrap() {
        Paint::Quad(q) => {
            assert_eq!(q.color, Color::WHITE);
            assert_eq!(q.radii, Corners::all(12.0));
        }
        other => panic!("expected Quad, got {other:?}"),
    }
}

const SQUARE_SVG: &[u8] =
    br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><rect width="20" height="20" fill="black"/></svg>"#;

#[test]
fn an_icon_follows_rescale() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let id = app
        .resource_mut::<Atlas>()
        .insert_svg(SQUARE_SVG, 20)
        .unwrap();
    let red = Color::rgb(1.0, 0.0, 0.0);
    let glyph: Handle<Icon> = app.spawn(root, icon(id).color(red));
    app.tick();
    let before = app.resource::<Atlas>().sprite(id).tile;

    app.resource_mut::<Atlas>().set_scale(2.0);
    app.emit(Rescaled, glyph.id());
    app.tick();

    let sprite = app.resource::<Atlas>().sprite(id);
    assert_ne!(sprite.tile, before);
    assert_eq!(sprite.size, geometry::Size::new(20.0, 20.0));
    match app.component::<Paint>(glyph).unwrap() {
        Paint::Monochrome(sprites) => {
            assert_eq!(sprites.len(), 1);
            assert_eq!(sprites[0].tile, sprite.tile);
            assert_eq!(sprites[0].size, geometry::Size::new(20.0, 20.0));
            assert_eq!(sprites[0].color, red);
        }
        other => panic!("expected Monochrome, got {other:?}"),
    }
    assert_eq!(rect(&app, glyph.id()).width(), 20.0);
}

#[test]
fn an_image_follows_rescale() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let id = app
        .resource_mut::<Atlas>()
        .insert_svg(SQUARE_SVG, 20)
        .unwrap();
    let photo: Handle<Image> = app.spawn(root, image(id).opacity(0.5));
    app.tick();
    let before = app.resource::<Atlas>().sprite(id).tile;

    app.resource_mut::<Atlas>().set_scale(2.0);
    app.emit(Rescaled, photo.id());
    app.tick();

    let sprite = app.resource::<Atlas>().sprite(id);
    assert_ne!(sprite.tile, before);
    assert_eq!(sprite.size, geometry::Size::new(20.0, 20.0));
    match app.component::<Paint>(photo).unwrap() {
        Paint::Polychrome(p) => {
            assert_eq!(p.tile, sprite.tile);
            assert_eq!(p.opacity, 0.5);
        }
        other => panic!("expected Polychrome, got {other:?}"),
    }
    assert_eq!(rect(&app, photo.id()).width(), 20.0);
}

// ── input: Return ───────────────────────────────────────────────────────

thread_local! {
    static SUBMITTED: RefCell<u32> = const { RefCell::new(0) };
}

fn log_submit(_: &mut App, _: &Emitted<InputSubmit>) {
    SUBMITTED.with(|n| *n.borrow_mut() += 1);
}

fn key(app: &mut App, field: NodeId, meaning: interactivity::KeyMeaning) {
    let modifiers = Default::default();
    app.emit(interactivity::KeyPress { meaning, modifiers }, field);
    app.tick();
}

fn press(app: &mut App, field: NodeId, text: &str) {
    key(app, field, interactivity::KeyMeaning::Text(text.into()));
}

#[test]
fn return_submits_a_single_line_input_and_inserts_nothing() {
    let mut app = app();
    app.system(log_submit);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let root = app.root();
    let field = app.spawn(root, input(font)).id();
    app.tick();
    press(&mut app, field, "ab");
    key(&mut app, field, interactivity::KeyMeaning::Enter);
    assert_eq!(app.widget::<Input>(field).unwrap().text(), "ab");
    assert_eq!(SUBMITTED.with(|n| *n.borrow()), 1);
}

#[test]
fn return_in_a_multiline_input_is_a_line_break() {
    let mut app = app();
    app.system(log_submit);
    SUBMITTED.with(|n| *n.borrow_mut() = 0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let root = app.root();
    let field = app
        .spawn(root, input(font).content_hint(ContentHint::MULTILINE))
        .id();
    app.tick();
    press(&mut app, field, "a");
    key(&mut app, field, interactivity::KeyMeaning::Enter);
    assert_eq!(app.widget::<Input>(field).unwrap().text(), "a\n");
    assert_eq!(SUBMITTED.with(|n| *n.borrow()), 0);
}

// ── input: changes ──────────────────────────────────────────────────────

thread_local! {
    static CHANGED: RefCell<u32> = const { RefCell::new(0) };
}

fn log_changed(_: &mut App, _: &Emitted<InputChanged>) {
    CHANGED.with(|n| *n.borrow_mut() += 1);
}

#[test]
fn edits_say_the_text_changed_and_caret_moves_do_not() {
    let mut app = app();
    app.system(log_changed);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let root = app.root();
    let field = app.spawn(root, input(font)).id();
    app.tick();
    let changed = || CHANGED.with(|n| *n.borrow());
    press(&mut app, field, "ab");
    key(&mut app, field, interactivity::KeyMeaning::Left);
    assert_eq!(changed(), 1, "typing, not moving the caret");
    key(&mut app, field, interactivity::KeyMeaning::Backspace);
    app.emit(
        InputEdit {
            commit: Some("c".into()),
            ..InputEdit::default()
        },
        field,
    );
    app.emit(
        InputEdit {
            preedit: Some("d".into()),
            ..InputEdit::default()
        },
        field,
    );
    app.tick();
    assert_eq!(changed(), 3, "a deletion and a commit, not a preedit");
}

// ── input: taking the text ──────────────────────────────────────────────

thread_local! {
    static TAKEN: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[test]
fn take_text_hands_over_what_was_typed_and_empties_the_field() {
    let mut app = app();
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let root = app.root();
    let field: Handle<Input> =
        app.spawn(root, input(font).content_purpose(ContentPurpose::Password));
    app.tick();
    // Past any first allocation, so the text moves as it grows.
    let typed = "correct horse battery staple, and then some more";
    for c in typed.chars() {
        press(&mut app, field.id(), &c.to_string());
    }
    key(&mut app, field.id(), interactivity::KeyMeaning::Backspace);
    assert!(app.widget::<Input>(field.id()).unwrap().is_sensitive());

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            let secret = ctx.at(field).unwrap().take_text();
            TAKEN.with(|t| *t.borrow_mut() = secret.as_bytes().to_vec());
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    let typed = &typed[..typed.len() - 1];
    assert_eq!(TAKEN.with(|t| t.borrow().clone()), typed.as_bytes());
    let field = app.widget::<Input>(field.id()).unwrap();
    assert_eq!((field.text(), field.cursor()), ("", 0));
}

#[test]
fn a_disabled_field_keeps_its_text_and_takes_nothing() {
    let mut app = app();
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let root = app.root();
    let field: Handle<Input> = app.spawn(root, input(font));
    app.tick();
    press(&mut app, field.id(), "ab");

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            ctx.at(field).unwrap().set_disabled(true);
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    press(&mut app, field.id(), "c");
    let f = app.widget::<Input>(field.id()).unwrap();
    assert!(f.is_disabled());
    assert_eq!(f.text(), "ab", "keys go nowhere");
    assert_eq!(f.secret().as_bytes(), b"ab");
    assert_eq!(
        app.component::<interactivity::Focusable>(field.id()),
        Some(&interactivity::Focusable(false))
    );
}

// ── input: caret ────────────────────────────────────────────────────────

#[test]
fn the_caret_follows_the_text_in_a_padded_input() {
    let mut app = app();
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let parent = root(&mut app, 400.0, 100.0);
    let field = app
        .spawn(
            parent,
            input(font).size(20).style(
                LayoutStyle::default()
                    .row()
                    .size(px(300.0), px(48.0))
                    .padding(Insets::new(px(0.0), px(16.0), px(0.0), px(16.0))),
            ),
        )
        .id();
    app.tick();
    app.emit(InputFocus { focused: true }, field);
    press(&mut app, field, "ab");
    app.tick();
    // The text is the input's one Text; the caret its 1px-wide bar.
    let text = app
        .descendants(field)
        .find(|&n| app.widget::<Text>(n).is_some())
        .unwrap();
    let caret = app
        .descendants(field)
        .find(|&n| {
            app.widget::<Div>(n).is_some()
                && app
                    .component::<ComputedLayout>(n)
                    .is_some_and(|l| l.rect.width() == 1.0)
        })
        .unwrap();
    let (text, caret) = (rect(&app, text), rect(&app, caret));
    assert!(text.x() >= 16.0, "the padding moves the text: {text:?}");
    assert!(
        (caret.x() - text.right()).abs() < 1.0,
        "the caret ends the text: caret {caret:?}, text {text:?}"
    );
    let line = app.resource::<Atlas>().line(font, 20);
    assert!(
        (caret.y() - text.y()).abs() < 1.0
            && (caret.height() - (line.ascent - line.descent)).abs() < 1.0,
        "the caret starts with the text and is a line tall: caret {caret:?}, text {text:?}, {line:?}"
    );
}

// ── Text wrap ───────────────────────────────────────────────────────────

/// `root`, but children keep their own height instead of stretching to
/// the root's.
fn top_root(app: &mut App, width: f32, height: f32) -> NodeId {
    let style = LayoutStyle::default()
        .size(px(width), px(height))
        .align_items(Align::Start);
    app.spawn_with(app.root(), div().style(style), (LayoutRoot(true),))
        .id()
}

/// Each sprite's y offset in `id`'s Monochrome run.
fn sprite_ys(app: &App, id: NodeId) -> Vec<f32> {
    match app.component::<Paint>(id).unwrap() {
        Paint::Monochrome(sprites) => sprites.iter().map(|s| s.offset.y).collect(),
        other => panic!("expected a Monochrome run, got {other:?}"),
    }
}

#[test]
fn a_word_wrapped_text_narrower_than_its_line_grows_taller_and_paints_every_line() {
    let mut app = app();
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let wide = top_root(&mut app, 400.0, 200.0);
    let one_line: Handle<Text> = app.spawn(wide, text(font, "aaa bbb ccc ddd"));
    let narrow = top_root(&mut app, 60.0, 200.0);
    let wrapped: Handle<Text> =
        app.spawn(narrow, text(font, "aaa bbb ccc ddd").wrap(TextWrap::Word));
    app.tick();

    let line_h = rect(&app, one_line.id()).height();
    let r = rect(&app, wrapped.id());
    assert!(r.width() <= 60.0, "fits its row: {r:?}");
    assert!(r.height() >= 2.0 * line_h, "more than one line tall: {r:?}");

    let ys = sprite_ys(&app, wrapped.id());
    assert_eq!(ys.len(), 12, "every inked glyph is painted");
    let lowest = ys.iter().copied().fold(f32::MIN, f32::max);
    assert!(lowest >= line_h, "some glyphs sit on a lower line");
    assert!(lowest < r.height(), "and inside the box");
}

#[test]
fn widening_a_word_wrapped_texts_row_puts_it_back_on_one_line() {
    let mut app = app();
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let root = top_root(&mut app, 60.0, 200.0);
    let label: Handle<Text> = app.spawn(root, text(font, "aaa bbb ccc").wrap(TextWrap::Word));
    app.tick();
    let tall = rect(&app, label.id()).height();

    app.component_mut::<LayoutStyle>(root).unwrap().width = px(400.0);
    app.tick();
    let r = rect(&app, label.id());
    assert!(r.height() < tall, "one line now: {r:?}");
    let ys = sprite_ys(&app, label.id());
    let spread =
        ys.iter().copied().fold(f32::MIN, f32::max) - ys.iter().copied().fold(f32::MAX, f32::min);
    assert!(spread < r.height(), "all glyphs on the one line");
}

// ── opacity ─────────────────────────────────────────────────────────────

fn all_opaque(app: &App, id: NodeId) -> Vec<bool> {
    match app.component::<Paint>(id).unwrap() {
        Paint::Monochrome(sprites) => sprites.iter().map(|s| s.is_opaque).collect(),
        other => panic!("expected Monochrome, got {other:?}"),
    }
}

#[test]
fn an_icon_is_opaque_unless_told_otherwise_and_keeps_it_through_setters() {
    let mut app = app();
    let root = root(&mut app, 100.0, 100.0);
    let sprite = icon_sprite(&mut app);
    let plain: Handle<Icon> = app.spawn(root, icon(sprite));
    let see_through: Handle<Icon> = app.spawn(root, icon(sprite).opaque(false));
    app.tick();
    assert_eq!(all_opaque(&app, plain.id()), [true]);
    assert_eq!(all_opaque(&app, see_through.id()), [false]);

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            let mut c = ctx.at(see_through).unwrap();
            c.set_color(Color::BLACK);
            c.set_size(geometry::Size::new(4.0, 4.0));
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    assert_eq!(all_opaque(&app, see_through.id()), [false]);
}

#[test]
fn a_text_is_opaque_unless_told_otherwise_and_keeps_it_through_setters() {
    let mut app = app();
    let root = root(&mut app, 200.0, 100.0);
    let font = app.resource_mut::<Atlas>().add_font(INTER).unwrap();
    let plain: Handle<Text> = app.spawn(root, text(font, "hi"));
    let see_through: Handle<Text> = app.spawn(root, text(font, "hi").opaque(false));
    app.tick();
    assert_eq!(all_opaque(&app, plain.id()), [true, true]);
    assert_eq!(all_opaque(&app, see_through.id()), [false, false]);

    let controller = app.spawn(
        app.root(),
        ControllerBuilder(Box::new(move |ctx: &mut Context<'_, Controller>| {
            let mut c = ctx.at(see_through).unwrap();
            c.set_text("hey");
            c.set_color(Color::BLACK);
        })),
    );
    poke(&mut app, controller.id());
    app.tick();
    assert_eq!(all_opaque(&app, see_through.id()), [false, false, false]);
}
