//! Using a window without a pointer: a row of buttons, a grid in a
//! scrolling list, a text field, and a dialog that keeps the focus.
//! Run under a Wayland session: `cargo run --example focus_navigation`.
//!
//! Arrows move, Tab goes to the next group, Enter or Space activates, and
//! Escape goes back: out of the field, then the dialog, then the window.

use mecha_wayland::prelude::*;

const TILES: usize = 40;

const TEXT: Color = Color::rgb(0.92, 0.92, 0.95);
const TILE: Color = Color::rgb(0.2, 0.2, 0.24);
const ACCENT: Color = Color::rgb(0.25, 0.5, 0.9);

struct Demo {
    font: FontId,
    window: Handle<Window>,
    status: Handle<Text>,
    dialog: Option<Handle<Dialog>>,
}

struct DemoBuilder {
    root: NodeId,
    font: FontId,
}

impl Build for DemoBuilder {
    type Widget = Demo;
}

impl Widget for Demo {
    type Builder = DemoBuilder;
    fn build(b: DemoBuilder, _: Handle<Self>, s: &mut Spawner<'_, Self>) -> Self {
        let window = s.spawn(
            b.root,
            window()
                .title("focus navigation")
                .clear(Color::rgb(0.12, 0.12, 0.14))
                .layout(
                    LayoutStyle::default()
                        .column()
                        .gap(px(12.0))
                        .padding_all(px(16.0))
                        .size(px(420.0), px(480.0)),
                ),
        );
        s.on::<CloseRequested>(window, |ctx, _| ctx.signal(Stop::Success));
        // Nothing nearer to the item wanted it.
        s.on::<NavBack>(window, |ctx, _| ctx.signal(Stop::Success));

        let status = s.spawn(window, text(b.font, "Press an arrow key").color(TEXT));

        let row = LayoutStyle::default().row().gap(px(8.0)).shrink(0.0);
        let row = s.spawn_with(window, div().style(row), (NavGroup::row(),));
        for name in ["One", "Two"] {
            let button = push_button(s, row, b.font, name);
            s.on::<Clicked>(button, move |ctx, _| say(ctx, name));
        }
        let open = push_button(s, row, b.font, "Open dialog");
        s.on::<Clicked>(open, |ctx, _| open_dialog(ctx));

        let field = input(b.font)
            .style(
                LayoutStyle::default()
                    .size(percent(100.0), px(32.0))
                    .padding_all(px(6.0)),
            )
            .color(TEXT);
        s.spawn_with(window, field, (NavItem(true),));

        // A `Scrollable` is a group like any other node.
        let list = s.spawn(
            window,
            scrollable().style(LayoutStyle::default().block().grow(1.0).min_height(px(0.0))),
        );
        // Wraps to the window: the group goes by the rows that makes.
        let grid = LayoutStyle::default().row().wrap().gap(px(8.0));
        let grid = s.spawn_with(list, div().style(grid), (NavGroup::grid(),));
        for i in 1..=TILES {
            let tile = div()
                .style(LayoutStyle::default().center().size(px(68.0), px(68.0)))
                .background(TILE)
                .radius(12.0);
            let tile = s.spawn_with(grid, tile, (NavItem(true),));
            s.spawn(tile, text(b.font, i.to_string()).color(TEXT));
            s.on::<Clicked>(tile, move |ctx, _| say(ctx, &format!("Tile {i}")));
        }

        Demo {
            font: b.font,
            window,
            status,
            dialog: None,
        }
    }
}

fn push_button<W: Widget>(
    s: &mut Spawner<'_, W>,
    parent: impl Into<NodeId>,
    font: FontId,
    label: &str,
) -> Handle<Div> {
    let look = div()
        .style(
            LayoutStyle::default()
                .center()
                .size(px(110.0), px(36.0))
                .shrink(0.0),
        )
        .background(ACCENT)
        .radius(8.0);
    let button = s.spawn_with(parent, look, (NavItem(true),));
    s.spawn(button, text(font, label).color(TEXT));
    button
}

fn say(ctx: &mut Context<'_, Demo>, what: &str) {
    let status = ctx.me().status;
    if let Some(mut status) = ctx.at(status) {
        status.set_text(format!("{what} activated"));
    }
}

fn open_dialog(ctx: &mut Context<'_, Demo>) {
    let (window, font, open) = (ctx.me().window, ctx.me().font, ctx.me().dialog);
    if open.is_some_and(|dialog| ctx.at(dialog).is_some()) {
        return;
    }
    let dialog = ctx.spawn_with(window, DialogBuilder { font }, (NavGroup::row().modal(),));
    ctx.me().dialog = Some(dialog);
}

/// A modal group: while it is there the focus can't leave it, and once it
/// is removed the focus is back on the button that opened it.
struct Dialog;

struct DialogBuilder {
    font: FontId,
}

impl Build for DialogBuilder {
    type Widget = Dialog;
}

impl Widget for Dialog {
    type Builder = DialogBuilder;
    fn build(b: DialogBuilder, me: Handle<Self>, s: &mut Spawner<'_, Self>) -> Self {
        *s.component_mut::<LayoutStyle>(me).unwrap() = LayoutStyle::default()
            .absolute()
            .inset(Insets::new(px(180.0), px(60.0), auto(), px(60.0)))
            .row()
            .center()
            .gap(px(8.0))
            .height(px(120.0));
        *s.component_mut::<Paint>(me).unwrap() =
            Paint::Quad(Quad::new(Color::rgb(0.28, 0.28, 0.33)).radius(16.0));
        for label in ["Cancel", "OK"] {
            let button = push_button(s, me, b.font, label);
            s.on::<Clicked>(button, |ctx, _| {
                ctx.remove(ctx.handle());
            });
        }
        s.on::<NavBack>(me, |ctx, _| {
            ctx.remove(ctx.handle());
        });
        Dialog
    }
}

fn main() -> std::process::ExitCode {
    let mut app = App::new();
    app.add_module(LayoutModule)
        .add_module(PaintModule)
        .add_module(WindowModule)
        .add_module(InteractivityModule)
        .add_module(AnimationModule)
        .add_module(ScrollModule)
        .add_module(NavigationModule)
        .add_module(RenderModule::default())
        .insert_resource(Atlas::new());
    app.add_module(RingModule::default())
        .add_module(
            WaylandModule::new()
                .bind::<WlCompositor>()
                .bind::<ZwpLinuxDmabufV1>()
                .bind::<XdgWmBase>()
                .bind::<WlSeat>(),
        )
        .add_module(PresentationModule {
            app_id: "mecha.focus_navigation".into(),
            budget: Budget::default(),
        });

    let font = app
        .resource_mut::<Atlas>()
        .add_font(include_bytes!(
            "../crates/atlas/tests/fixtures/Inter-Regular.ttf"
        ))
        .expect("Inter loads");

    let root = app.root();
    app.spawn(root, DemoBuilder { root, font });
    app.run()
}
