#![forbid(unsafe_code)]
//! The window system integration: what puts a `Window` on the compositor.
//!
//! # Model
//!
//! - Every window gets a `wl_surface` and a shell role at its `Spawned`:
//!   an xdg toplevel by default, a layer surface when the spawn bundle
//!   carries [`Role::Layer`], or a session lock surface for
//!   [`Role::Lock`] (see [`lock`]). The role is read once.
//! - A toplevel or layer surface is committed empty at once, for its first
//!   configure; a lock surface is not (see [`lock`]).
//! - Of the configures a window gets between ticks, only the last is acked
//!   and settled, at the next `Tick`, before that tick's layout: at the
//!   shell's size where it gave one, else the window's `Layout`, else
//!   [`DEFAULT_SIZE`]; the window hears `Resized`, and its frame draws the
//!   new layout. `preferred_buffer_scale` becomes
//!   `ScaleFactorChanged`; `close` and `closed` become `CloseRequested`,
//!   which this module only reports.
//! - The frame loop: `FrameRequested` marks the window wanting; when it
//!   is configured, no callback is outstanding and a slot is free, this
//!   module signals `Frame`. Its own `Frame` system runs last of all: it
//!   asks `Scenes::queue` for the free slot's age, draws the queue into
//!   the slot's dmabuf through `gles`, attaches, damages each rect of the
//!   queue's scissor, asks for the callback and commits. An empty scissor
//!   commits bare, still asking for the callback, so a window that keeps
//!   wanting frames without drawing waits for the next refresh too; a
//!   surface with no buffer at the compositor has no refresh to wait for,
//!   and commits bare only when [`Surfaces::request_commit`] asked. The
//!   callback's `done` and a buffer's `release` each try again.
//! - A configure settles the size and, for a shown window when the device
//!   size changed, replaces the two slots and drops the outstanding callback
//!   (a hidden surface may never get its `done`, and the new size must still
//!   be committed), and always asks for a frame. Hidden windows defer slot
//!   allocation and resize until shown so reconfigures don't churn DMABUFs
//!   for invisible surfaces. It must: `window` lets one
//!   frame request stand until a `Frame` answers it, so a configure that
//!   asked for none would strand the request the window's own content
//!   raised before the compositor ever configured it, and nothing would
//!   ever draw. The window's pending request is let through for it
//!   (`Window::reopen`), as `wanting` holds it already. A new size asks
//!   through the relayout the `Resized` causes, after it; the same size
//!   asks at once. A preferred scale change replaces the slots (when shown)
//!   and kicks.
//! - A layer window is hidden and shown with [`Surfaces::set_hidden`]: in
//!   place where the compositor offers shell surfaces, else by unmapping.
//!   Its layer state (layer, anchors, zone, keyboard interactivity, size)
//!   goes to the compositor as it is set, except while unmapped, when the
//!   compositor has dropped it; the show then sends all of it again.
//! - The atlas is uploaded on `OnChanged<Atlas>`, which the core queues
//!   at `PostTick` ahead of any frame request the same tick raises.
//! - A rescale rebuilds the atlas, and every tile a displayed paint holds
//!   is then stale until the widgets' `Rescaled` paint has been copied to
//!   `AnimatedPaint` at the next `PostTick`. No frame draws in between:
//!   one that comes declines and wants again, and the windows are kicked
//!   once the copy ran.
//! - Removal destroys the role objects, the buffers and targets, and the
//!   surface.
//!
//! Installs last of everything, after `RenderModule` and `WaylandModule`,
//! which must have bound `WlCompositor`, `ZwpLinuxDmabufV1`, `XdgWmBase`
//! and `WlSeat`. Opens the GPU at install; no GPU is a panic.
//!
//! # Quick start
//!
//! ```no_run
//! use animation::AnimationModule;
//! use app::prelude::*;
//! use atlas::Atlas;
//! use gles::Budget;
//! use layout::prelude::*;
//! use paint::prelude::*;
//! use presentation::prelude::*;
//! use render::prelude::*;
//! use wayland::fake::Fake;
//! use wayland::prelude::*;
//! use window::prelude::*;
//!
//! let globals = [
//!     ("wl_compositor", 6),
//!     ("zwp_linux_dmabuf_v1", 3),
//!     ("xdg_wm_base", 7),
//!     ("wl_seat", 9),
//! ];
//! let mut f = Fake::new(&globals, |m| {
//!     m.bind::<WlCompositor>()
//!         .bind::<ZwpLinuxDmabufV1>()
//!         .bind::<XdgWmBase>()
//!         .bind::<WlSeat>()
//! });
//! f.app
//!     .add_module(LayoutModule)
//!     .add_module(PaintModule)
//!     .add_module(WindowModule)
//!     .add_module(AnimationModule)
//!     .add_module(RenderModule::default());
//! f.app.insert_resource(Atlas::new());
//! f.app.add_module(PresentationModule { app_id: "example".into(), budget: Budget::default() });
//! let root = f.app.root();
//! let win = f.app.spawn(root, window().title("hi")).id();
//! f.app.tick();
//! f.turn();
//! // The compositor configures the toplevel (id 10) and its xdg surface (id 9).
//! f.send(10, 0, |w| { w.int(320); w.int(200); w.array(&[]); });
//! f.send(9, 0, |w| w.uint(1));
//! f.turn();
//! assert!(f.app.resource::<Surfaces>().is_configured(win));
//! assert_eq!(f.app.component::<LayoutStyle>(win).unwrap().width, px(320.0));
//! ```

use std::collections::HashMap;

use app::prelude::*;
use atlas::{Atlas, Rescaled};
use backend::Device;
use geometry::{Color, Rect, Size};
use gles::Budget;
use layout::prelude::*;
use render::Scenes;
use wayland::prelude::*;
use window::prelude::*;

mod backend;
pub mod lock;
mod seat;
mod slots;

use seat::{Seat, on_keyboard, on_pointer, on_repeat_timer, on_seat, on_touch};
use slots::Slots;

pub use lock::{LockState, SessionLock, SessionLockFinished, SessionLocked};
pub use wayland::{
    MxShellSurfaceManagerV1Role as ShellRole, ZwlrLayerShellV1Layer as Layer,
    ZwlrLayerSurfaceV1Anchor as Anchor,
    ZwlrLayerSurfaceV1KeyboardInteractivity as KeyboardInteractivity,
};

pub mod prelude {
    pub use crate::{
        Anchor, BUFFERS, DEFAULT_SIZE, KeyboardInteractivity, Layer, LayerRole, LockState,
        PresentationModule, Role, SessionLock, SessionLockFinished, SessionLocked, ShellRole,
        ShowingHome, Surfaces, set_window_hidden, set_window_scrim,
    };
}

/// Emitted at a layer window that asked to show home
/// ([`Surfaces::set_showing_home`]) when its output starts or stops
/// showing it, as asked or by itself: an app came to the front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShowingHome {
    pub showing: bool,
}
impl Event for ShowingHome {}

/// The size of a toplevel the compositor leaves to us when the window
/// has no content to size it.
pub const DEFAULT_SIZE: Size = Size::new(640.0, 480.0);

/// How many slots a window holds. `RenderModule::buffers` must be at
/// least this, which its default is, for a free slot's scissor to be
/// exact; `PresentationModule::install` asserts it.
pub const BUFFERS: usize = 2;

/// `DRM_FORMAT_MOD_INVALID`: a compositor's way of saying "implicit",
/// which GBM cannot be asked for.
const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// What a window is to the shell. Read once, at the window's `Spawned`;
/// set it through the spawn bundle. Rewriting it later changes nothing.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Role {
    #[default]
    Toplevel,
    Layer(LayerRole),
    /// The session lock's surface on this output. Spawn one per output
    /// after [`Surfaces::lock`]; the compositor sizes it to the output.
    Lock(WlOutput),
}
impl Component for Role {}

#[derive(Debug, Clone, PartialEq)]
pub struct LayerRole {
    pub layer: Layer,
    pub anchor: Anchor,
    pub exclusive_zone: i32,
    pub namespace: String,
    pub keyboard_interactivity: KeyboardInteractivity,
    pub shell_role: Option<ShellRole>,
}

enum Shell {
    Toplevel {
        xdg: XdgSurface,
        toplevel: XdgToplevel,
    },
    Layer(ZwlrLayerSurfaceV1),
    Lock(ExtSessionLockSurfaceV1),
}

struct Entry {
    surface: WlSurface,
    shell: Shell,
    /// The toplevel's last proposal; zero means ours to choose.
    proposed: (i32, i32),
    /// The settled logical size.
    size: Size,
    scale: i32,
    scale_sent: i32,
    configured: bool,
    callback: Option<WlCallback>,
    wanting: bool,
    slots: Option<Slots>,
    frames: u64,
    /// Hidden by [`Surfaces::set_hidden`] or [`Surfaces::set_mapped`]:
    /// configures are acked and settled but nothing is drawn.
    hidden: bool,
    /// A layer window's role and requested size: the compositor resets
    /// the layer state when the surface is unmapped, so a remap sends it
    /// again.
    layer: Option<(LayerRole, (u32, u32))>,
    /// The window clears to transparent, so its slots want alpha.
    transparent: bool,
    /// [`Surfaces::request_commit`]: the next `Frame` commits even with
    /// nothing to draw.
    commit_wanted: bool,
    /// The shell's latest configure, until the next `Tick` settles it.
    configure: Option<Configure>,
    /// A buffer is attached at the compositor: the surface is mapped there.
    attached: bool,
    /// [`Surfaces::set_mapped`] unmapped the surface, which reset the
    /// compositor's state: the next show sends a fresh initial commit.
    unmapped: bool,
    /// How a layer window hides in place, when the compositor offers shell
    /// surfaces.
    in_place: Option<InPlace>,
    /// Layer state was set while it could not go ([`Entry::send_or_hold`]):
    /// the show sends it.
    layer_held: bool,
}

/// A straight-alpha channel `0.0..=1.0` as the full `u32` range
/// `mx_shell_surface_v1.set_scrim` takes. Non-finite values clamp to `0`.
fn scrim_channel(channel: f32) -> u32 {
    if !channel.is_finite() {
        return 0;
    }
    (f64::from(channel.clamp(0.0, 1.0)) * f64::from(u32::MAX)).round() as u32
}

/// Convert an optional colour to the quantized `(r, g, b, a)` straight-alpha
/// channels `mx_shell_surface_v1.set_scrim` takes, or `None` when alpha rounds
/// to `0` (scrim disabled).
fn scrim_channels(color: Option<Color>) -> Option<(u32, u32, u32, u32)> {
    let c = color?;
    let a = scrim_channel(c.a);
    if a == 0 {
        return None;
    }
    Some((
        scrim_channel(c.r),
        scrim_channel(c.g),
        scrim_channel(c.b),
        a,
    ))
}

/// A layer window's `mx_shell_surface_v1`: its role, and the way
/// [`Surfaces::set_hidden`] hides it in place.
struct InPlace {
    shell_surface: MxShellSurfaceV1,
    /// [`Surfaces::set_hidden`] showed it, and the next frame's commit
    /// carries that.
    show_pending: bool,
    /// Its output shows home, as last asked or told.
    showing_home: bool,
    /// Quantized backdrop colour last sent via `set_scrim`, if any.
    scrim: Option<(u32, u32, u32, u32)>,
}

impl InPlace {
    /// Send the show the window waits for, if it does, for the commit that
    /// follows.
    fn send_pending_show(&mut self, wl: &mut Wayland) {
        if std::mem::take(&mut self.show_pending) {
            self.shell_surface.set_hidden(wl, 0);
        }
    }
}

/// A configure from the shell, held until the next `Tick` settles it.
#[derive(Debug, Clone, Copy)]
struct Configure {
    serial: u32,
    size: (i32, i32),
}

impl Entry {
    /// Stop waiting for the frame callback; a late `done` finds no owner.
    fn drop_callback(&mut self, owner: &mut HashMap<ObjectId, NodeId>) {
        if let Some(callback) = self.callback.take() {
            owner.remove(&callback.id());
        }
    }

    /// Send layer state just set, with `send`, and commit: while shown, and
    /// while hidden in place, where the compositor keeps it and a hidden
    /// surface's counts for nothing until the show. While hidden by
    /// unmapping, where the compositor dropped it, or, before the first
    /// buffer, would count it for a surface not on screen, it is held, and
    /// the show sends it ([`Entry::send_layer_state`]).
    fn send_or_hold(
        &mut self,
        wl: &mut Wayland,
        send: impl FnOnce(&ZwlrLayerSurfaceV1, &mut Wayland),
    ) {
        match self.shell {
            Shell::Layer(ls) if !self.hidden || self.in_place.is_some() => {
                send(&ls, wl);
                self.surface.commit(wl);
            }
            Shell::Layer(_) => self.layer_held = true,
            _ => {}
        }
    }

    /// Send all of a layer window's state, for the commit that follows.
    fn send_layer_state(&self, wl: &mut Wayland) {
        if let (Shell::Layer(ls), Some((l, size))) = (&self.shell, &self.layer) {
            ls.set_layer(wl, l.layer);
            ls.set_anchor(wl, l.anchor);
            ls.set_exclusive_zone(wl, l.exclusive_zone);
            ls.set_keyboard_interactivity(wl, l.keyboard_interactivity);
            ls.set_size(wl, size.0, size.1);
        }
    }
}

/// What was asked for a window before `on_spawned` made its entry.
#[derive(Default)]
struct Pending {
    hidden: bool,
    layer: Option<Layer>,
    showing_home: bool,
    scrim: Option<(u32, u32, u32, u32)>,
}

/// Presentation's own state: one entry per window it put on screen, and
/// the owner of every object it created.
pub struct Surfaces {
    entries: HashMap<NodeId, Entry>,
    /// What was asked for windows whose entry does not exist yet.
    pending: HashMap<NodeId, Pending>,
    /// Windows shown without a fresh initial commit: their frame is asked
    /// for at `on_post_tick`, which has the `App`.
    to_kick: Vec<NodeId>,
    rescale: Rescale,
    owner: HashMap<ObjectId, NodeId>,
    layer_shell: Option<ZwlrLayerShellV1>,
    shell_surface_mgr: Option<MxShellSurfaceManagerV1>,
    compositor: WlCompositor,
    app_id: String,
    device: Device,
    dmabuf: ZwpLinuxDmabufV1,
    formats: Formats,
}
impl Resource for Surfaces {}

/// What the compositor said it imports, in the order advertised. The
/// dmabuf global is bound at version 3 at most (`wayland::bind_version`),
/// where it names every format and layout this way; a compositor that
/// names none rules nothing out.
#[derive(Default)]
struct Formats {
    /// Some format or layout was named.
    listed: bool,
    /// The layouts for XRGB8888.
    xrgb: Vec<u64>,
    /// The layouts for ARGB8888; `None` until the compositor names the
    /// format at all, which it may do with no explicit layout.
    argb: Option<Vec<u64>>,
}

impl Formats {
    /// Whether a slot is ARGB8888, and the layouts to make it with. A
    /// transparent window on a compositor that listed formats without
    /// ARGB8888 is drawn opaque, its clear showing black, rather than not
    /// at all.
    fn pick(&self, transparent: bool) -> (bool, &[u64]) {
        match (&self.argb, transparent) {
            (Some(m), true) => (true, m),
            (None, true) if !self.listed => (true, &[]),
            (None, true) => {
                eprintln!(
                    "presentation: the compositor does not import ARGB8888; a transparent window is drawn opaque"
                );
                (false, &self.xrgb)
            }
            (_, false) => (false, &self.xrgb),
        }
    }
}

/// Where the paint stands against the atlas's last rebuild.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rescale {
    /// The displayed paint holds current tiles.
    Settled,
    /// The atlas was rebuilt; the widgets' new paint has not been drained.
    Pending,
    /// The drain is queued: [`Drained`] follows the copy to
    /// `AnimatedPaint`.
    Draining,
}

/// Emitted at `PostTick` after a rebuild. Paint's drain is a `PostTick`
/// system registered before presentation's, so its `OnChanged<Paint>`
/// is queued first, and that event's `Emitted`, which animation copies
/// to `AnimatedPaint` on, is signalled before this one's.
struct Drained;
impl Event for Drained {}

/// Hide or show a layer window, keeping its surface: [`Surfaces::set_hidden`]
/// for a caller holding the [`App`]. No-op without presentation and
/// Wayland installed, as in tests.
pub fn set_window_hidden(app: &mut App, window: NodeId, hidden: bool) {
    if !app.has_resource::<Surfaces>() || !app.has_resource::<Wayland>() {
        return;
    }
    let (mut surfaces, mut wl) = app.query::<(ResMut<Surfaces>, ResMut<Wayland>)>();
    surfaces.set_hidden(window, hidden, &mut wl);
}

/// Set or clear a prompt layer window's compositor-drawn backdrop scrim:
/// [`Surfaces::set_scrim`] for a caller holding the [`App`]. No-op without
/// presentation and Wayland installed, as in tests.
pub fn set_window_scrim(app: &mut App, window: NodeId, color: Option<Color>) {
    if !app.has_resource::<Surfaces>() || !app.has_resource::<Wayland>() {
        return;
    }
    let (mut surfaces, mut wl) = app.query::<(ResMut<Surfaces>, ResMut<Wayland>)>();
    surfaces.set_scrim(window, color, &mut wl);
}

impl Surfaces {
    pub fn surface_of(&self, window: NodeId) -> Option<WlSurface> {
        self.entries.get(&window).map(|e| e.surface)
    }

    /// Make `window`'s next `Frame` commit its surface even when nothing
    /// in it needs drawing, so state the compositor applies on commit
    /// (such as a thumbnail's placement) is applied then.
    /// A frame that draws commits anyway; one with no damage sends a bare
    /// `wl_surface.commit`. Does not itself request the frame: call it
    /// from a `Frame` system of `window`, or signal `RequestFrame` too.
    /// Unknown windows are ignored.
    pub fn request_commit(&mut self, window: NodeId) {
        if let Some(entry) = self.entries.get_mut(&window) {
            entry.commit_wanted = true;
        }
    }

    /// `window`'s `zwlr_layer_surface_v1`, or `None` for a toplevel or an
    /// unknown window.
    pub fn layer_surface_of(&self, window: NodeId) -> Option<ZwlrLayerSurfaceV1> {
        match self.entries.get(&window)?.shell {
            Shell::Layer(ls) => Some(ls),
            _ => None,
        }
    }

    /// Re-send `set_size` on `window`'s `zwlr_layer_surface_v1`, requesting a
    /// new width/height. `0` defers to the compositor on that axis (e.g. a
    /// width of `0` with left+right anchored stretches full-width). The
    /// compositor answers with a `Configure`; `settle` then reports `Resized`
    /// and the window's layout updates to the new size. While hidden by
    /// unmapping, the size is only kept, for the show to send. No-op for a
    /// toplevel or an unknown window.
    ///
    /// This is the dynamic-resize path that [`on_spawned`](#) only opens at
    /// surface creation: call it whenever the window's desired size changes
    /// after the surface exists (e.g. a keyboard that collapses to a toggle
    /// bar when no text input is focused).
    pub fn request_layer_size(
        &mut self,
        window: NodeId,
        width: u32,
        height: u32,
        wl: &mut Wayland,
    ) {
        let Some(entry) = self.entries.get_mut(&window) else {
            return;
        };
        let Some((_, size)) = entry.layer.as_mut() else {
            return;
        };
        *size = (width, height);
        entry.send_or_hold(wl, |ls, wl| ls.set_size(wl, width, height));
    }

    /// Map or unmap a layer window without despawning it, so its place in
    /// the compositor's stacking is kept: how [`Surfaces::set_hidden`] hides
    /// one where the compositor offers no shell surfaces. No-op for a
    /// toplevel or an unknown window.
    ///
    /// Hiding a surface with a buffer attached attaches null and commits,
    /// which unmaps it and resets the compositor's configure state; the
    /// outstanding frame callback is dropped and every slot forgets what
    /// it drew. While hidden, configures are acked and settled but nothing
    /// is drawn, and layer state set is only kept. Showing it again after
    /// such an unmap commits empty so the compositor sends a fresh initial
    /// configure, whose settle draws the whole window. The unmap also resets
    /// the compositor's layer state (layer, anchor, zone, keyboard, size),
    /// so the show sends all of it first. A configure that arrives while
    /// hidden does not change this: it was sent before the unmap. A window
    /// hidden with no buffer attached (before its first, or shown and
    /// hidden again before its configure came) was not unmapped: its show
    /// sends the layer state kept meanwhile, and its frame is asked for at
    /// the end of the tick (`PostTick`), drawing at the configure it has or
    /// gets.
    fn set_mapped(&mut self, window: NodeId, mapped: bool, wl: &mut Wayland) {
        let Some(entry) = self.entries.get_mut(&window) else {
            return;
        };
        if !matches!(entry.shell, Shell::Layer(_)) || entry.hidden == !mapped {
            return;
        }
        entry.hidden = !mapped;
        if !mapped {
            // Only a surface with a buffer attached is unmapped by a null
            // one: one shown and hidden again before its configure came has
            // none, and the compositor keeps its state.
            if entry.attached {
                entry.surface.attach(wl, None, 0, 0);
                entry.surface.commit(wl);
                entry.attached = false;
                entry.unmapped = true;
                // An ack after this unmap may name a serial the shell has
                // dropped; the next initial commit gets a fresh configure.
                entry.configure = None;
                entry.configured = false;
                entry.drop_callback(&mut self.owner);
                if let Some(slots) = entry.slots.as_mut() {
                    for slot in &mut slots.slots {
                        slot.drawn = None;
                    }
                }
            }
        } else {
            let held = std::mem::take(&mut entry.layer_held);
            // An unmap reset the compositor's state, so the window needs all
            // of it again and a fresh initial commit, even if a configure sent
            // before the unmap arrived while hidden and marked it configured,
            // or is still held. Without an unmap, only state kept while
            // hidden goes, and the frame is asked for.
            if std::mem::take(&mut entry.unmapped) {
                entry.configure = None;
                entry.configured = false;
                entry.send_layer_state(wl);
                entry.surface.commit(wl);
            } else {
                if held {
                    entry.send_layer_state(wl);
                    entry.surface.commit(wl);
                }
                if !self.to_kick.contains(&window) {
                    self.to_kick.push(window);
                }
            }
        }
    }

    /// Hide or show a layer window, keeping its surface: with
    /// `mx_shell_surface_v1.set_hidden` where the compositor offers shell
    /// surfaces, else by unmapping it: attaching null, which resets the
    /// compositor's state for it, so its show waits for a fresh configure
    /// and draws the whole window.
    ///
    /// Hidden in place, the window keeps its buffer and configure state (slot
    /// allocation and resize are deferred until shown if size or scale
    /// changes while hidden), and the compositor neither shows it, gives it
    /// input nor counts its exclusive zone. The hide is sent and committed at
    /// outstanding frame callback is dropped: the compositor answers none
    /// while the window is hidden, and the show must not wait on one. Layer
    /// state set while hidden goes at once: the compositor keeps it and
    /// counts it from the show. The show is not sent at once: the next frame,
    /// asked for at the next `PostTick`, carries it with the frame's buffer,
    /// in one commit. A commit with the show before that would show the
    /// buffer the window was hidden with, as the compositor applies one that
    /// attaches a fresh buffer only once that is drawn. Its slots kept what
    /// they drew, so the frame redraws only what changed.
    ///
    /// Hiding a window whose entry does not exist yet (it was spawned this
    /// tick) makes the entry start hidden. No-op for a toplevel.
    pub fn set_hidden(&mut self, window: NodeId, hidden: bool, wl: &mut Wayland) {
        let Some(entry) = self.entries.get_mut(&window) else {
            self.pending.entry(window).or_default().hidden = hidden;
            return;
        };
        let Some(in_place) = entry.in_place.as_mut() else {
            self.set_mapped(window, !hidden, wl);
            return;
        };
        if entry.hidden == hidden {
            return;
        }
        entry.hidden = hidden;
        if !hidden {
            in_place.show_pending = true;
            entry.commit_wanted = true;
            // Not wanting yet: the frame asked for at `PostTick` comes after
            // this tick's layout, where an earlier `kick` (a buffer released
            // meanwhile) would draw what it has yet to update.
            if !self.to_kick.contains(&window) {
                self.to_kick.push(window);
            }
            return;
        }
        // Hidden again before the frame that would show it: nothing was sent.
        if !std::mem::take(&mut in_place.show_pending) {
            in_place.shell_surface.set_hidden(wl, 1);
            entry.surface.commit(wl);
            entry.drop_callback(&mut self.owner);
        }
    }

    /// Show home on the output layer window `window` is on, or stop: with
    /// `mx_shell_surface_v1.set_showing_home`, which hides the toplevels
    /// covering what the shell shows below them, `window` among it. Not
    /// double-buffered: it goes at once. The compositor also stops by itself
    /// when an app comes to the front; [`ShowingHome`] is emitted at
    /// `window` whenever it starts or stops.
    ///
    /// Asking for the state the output is in, as last asked or told, sends
    /// nothing. Asking before the window's entry exists (it was spawned this
    /// tick) asks once it does. No-op for a toplevel, and where the
    /// compositor offers no shell surfaces.
    pub fn set_showing_home(&mut self, window: NodeId, showing: bool, wl: &mut Wayland) {
        let Some(entry) = self.entries.get_mut(&window) else {
            self.pending.entry(window).or_default().showing_home = showing;
            return;
        };
        let Some(in_place) = entry.in_place.as_mut() else {
            return;
        };
        if in_place.showing_home != showing {
            in_place.showing_home = showing;
            in_place
                .shell_surface
                .set_showing_home(wl, u32::from(showing));
        }
    }

    /// Set or clear a layer window's solid backdrop scrim via
    /// `mx_shell_surface_v1.set_scrim`. Double-buffered on the surface: when
    /// set before `on_spawned`, while hidden, or while a show is waiting for
    /// the next frame, it applies atomically with the surface's next commit
    /// (such as its show + buffer); when changed on a window already shown,
    /// it commits straight away. `None` or a zero-alpha colour disables the
    /// scrim. No-op for a toplevel or where the compositor offers no shell
    /// surfaces.
    pub fn set_scrim(&mut self, window: NodeId, color: Option<Color>, wl: &mut Wayland) {
        let channels = scrim_channels(color);
        let Some(entry) = self.entries.get_mut(&window) else {
            self.pending.entry(window).or_default().scrim = channels;
            return;
        };
        let Some(in_place) = entry.in_place.as_mut() else {
            return;
        };
        if in_place.scrim == channels {
            return;
        }
        in_place.scrim = channels;
        let (r, g, b, a) = channels.unwrap_or((0, 0, 0, 0));
        in_place.shell_surface.set_scrim(wl, r, g, b, a);
        if !entry.hidden && !in_place.show_pending && entry.attached {
            entry.surface.commit(wl);
        }
    }

    /// Move a layer window to `layer`: sends
    /// `zwlr_layer_surface_v1.set_layer` and commits; while hidden by
    /// unmapping, only kept for the show. The same layer sends nothing. A
    /// window whose entry does not exist yet (spawned this tick) starts in
    /// `layer` instead of the layer in its [`Role`]. No-op for a toplevel.
    pub fn set_layer(&mut self, window: NodeId, layer: Layer, wl: &mut Wayland) {
        let Some(entry) = self.entries.get_mut(&window) else {
            self.pending.entry(window).or_default().layer = Some(layer);
            return;
        };
        let Some((role, _)) = entry.layer.as_mut() else {
            return;
        };
        if role.layer == layer {
            return;
        }
        role.layer = layer;
        entry.send_or_hold(wl, |ls, wl| ls.set_layer(wl, layer));
    }

    /// Change a layer window's exclusive zone: sends
    /// `zwlr_layer_surface_v1.set_exclusive_zone` and commits; while hidden
    /// by unmapping, only kept for the show. Hidden in place, it goes at
    /// once, and the compositor counts it from the show. The same zone sends
    /// nothing. No-op for a toplevel or an unknown window.
    pub fn set_exclusive_zone(&mut self, window: NodeId, zone: i32, wl: &mut Wayland) {
        let Some(entry) = self.entries.get_mut(&window) else {
            return;
        };
        let Some((role, _)) = entry.layer.as_mut() else {
            return;
        };
        if role.exclusive_zone == zone {
            return;
        }
        role.exclusive_zone = zone;
        entry.send_or_hold(wl, |ls, wl| ls.set_exclusive_zone(wl, zone));
    }

    /// Whether [`Surfaces::set_hidden`] hides layer windows in place, as the
    /// compositor offers shell surfaces, rather than unmapping them. Hidden
    /// in place, a surface keeps its layer state, anchors included.
    pub fn hides_in_place(&self) -> bool {
        self.shell_surface_mgr.is_some()
    }

    /// The current exclusive zone of a known layer window; `None` for a
    /// toplevel or an unknown window.
    pub fn exclusive_zone_of(&self, window: NodeId) -> Option<i32> {
        self.entries
            .get(&window)?
            .layer
            .as_ref()
            .map(|(role, _)| role.exclusive_zone)
    }

    /// Change a layer window's keyboard interactivity: sends
    /// `zwlr_layer_surface_v1.set_keyboard_interactivity` and commits; while
    /// hidden by unmapping, only kept for the show. Hidden in place, it goes
    /// at once, and the compositor counts it from the show. The same value
    /// sends nothing. No-op for a toplevel or an unknown window.
    pub fn set_keyboard_interactivity(
        &mut self,
        window: NodeId,
        ki: KeyboardInteractivity,
        wl: &mut Wayland,
    ) {
        let Some(entry) = self.entries.get_mut(&window) else {
            return;
        };
        let Some((role, _)) = entry.layer.as_mut() else {
            return;
        };
        if role.keyboard_interactivity == ki {
            return;
        }
        role.keyboard_interactivity = ki;
        entry.send_or_hold(wl, |ls, wl| ls.set_keyboard_interactivity(wl, ki));
    }

    /// The current keyboard interactivity of a known layer window; `None`
    /// for a toplevel or an unknown window.
    pub fn keyboard_interactivity_of(&self, window: NodeId) -> Option<KeyboardInteractivity> {
        self.entries
            .get(&window)?
            .layer
            .as_ref()
            .map(|(role, _)| role.keyboard_interactivity)
    }

    /// The current layer of a known layer window; `None` for a toplevel
    /// or an unknown window.
    pub fn layer_of(&self, window: NodeId) -> Option<Layer> {
        self.entries
            .get(&window)?
            .layer
            .as_ref()
            .map(|(role, _)| role.layer)
    }

    /// Set which part of a window takes input; touches elsewhere fall
    /// through to what is beneath. Works for any known window, toplevel
    /// or layer; call it once the window is configured. `None` restores
    /// the default, the whole surface. `Some(rects)` is the union of
    /// `rects` (logical px, rounded outward); `Some(&[])` takes no input
    /// at all. Committed straight away. No-op for an unknown window.
    pub fn set_input_region(&mut self, window: NodeId, region: Option<&[Rect]>, wl: &mut Wayland) {
        let Some(entry) = self.entries.get(&window) else {
            return;
        };
        let surface = entry.surface;
        match region {
            None => surface.set_input_region(wl, None),
            Some(rects) => {
                let region = self.compositor.create_region(wl);
                for &r in rects {
                    let (x, y, w, h) = outward(r);
                    region.add(wl, x, y, w, h);
                }
                surface.set_input_region(wl, Some(region));
                region.destroy(wl);
            }
        }
        surface.commit(wl);
    }

    /// Whether `window` has an entry and is not hidden by [`Surfaces::set_hidden`].
    pub fn is_mapped(&self, window: NodeId) -> bool {
        self.entries.get(&window).is_some_and(|e| !e.hidden)
    }

    pub fn is_configured(&self, window: NodeId) -> bool {
        self.entries.get(&window).is_some_and(|e| e.configured)
    }

    /// The window that owns `surface`, if any: for whatever gets surface
    /// focus events, like `seat.rs`'s pointer/touch reducer.
    pub fn window_of(&self, surface: ObjectId) -> Option<NodeId> {
        self.owner.get(&surface).copied()
    }

    fn entry_of(&mut self, object: ObjectId) -> Option<(NodeId, &mut Entry)> {
        let w = *self.owner.get(&object)?;
        self.entries.get_mut(&w).map(|e| (w, e))
    }

    /// How many sub-image uploads the device has issued. For tests.
    pub fn upload_calls(&self) -> u64 {
        self.device.upload_calls()
    }

    /// The pixels of the slot most recently drawn for `window`, as
    /// `(width, height, RGBA8 rows top-down)`. `None` before the first
    /// frame. For tests.
    pub fn last_frame(&mut self, window: NodeId) -> Option<(u32, u32, Vec<u8>)> {
        let e = self.entries.get(&window)?;
        let slots = e.slots.as_ref()?;
        let slot = slots
            .slots
            .iter()
            .filter(|s| s.drawn.is_some())
            .max_by_key(|s| s.drawn)?;
        Some((slots.width, slots.height, self.device.read(&slot.target)))
    }
}

/// Registers `Role`, inserts `Surfaces` and [`SessionLock`], opens the
/// GPU, and binds the layer shell and the session lock manager if the
/// compositor offers them. Installs last of everything.
///
/// # Panics
///
/// If `WlCompositor`, `ZwpLinuxDmabufV1`, `XdgWmBase` or `WlSeat` were not
/// bound by `WaylandModule`, if `wl_compositor` is below version 4 or
/// `zwp_linux_dmabuf_v1` below 3, or if the GPU does not open with a
/// GLES 3.0 context.
pub struct PresentationModule {
    pub app_id: String,
    /// Room on the GPU for the atlas, allocated once at install.
    pub budget: Budget,
}

impl Module for PresentationModule {
    fn install(self, app: &mut App) {
        let compositor = *app.resource::<WlCompositor>();
        let dmabuf = *app.resource::<ZwpLinuxDmabufV1>();
        let _ = app.resource::<XdgWmBase>();
        let seat = *app.resource::<WlSeat>();
        {
            let wl = app.resource::<Wayland>();
            assert!(
                wl.version(compositor) >= 4,
                "presentation: wl_compositor must be version 4 or above for damage_buffer"
            );
            assert!(
                wl.version(dmabuf) >= 3,
                "presentation: zwp_linux_dmabuf_v1 must be version 3 or above for modifier events"
            );
        }
        assert!(
            app.resource::<Scenes>().buffers() >= BUFFERS,
            "presentation: a window holds {BUFFERS} slots, so a slot can be {BUFFERS} frames old, but render keeps only {} frames of damage: raise RenderModule::buffers to {BUFFERS}",
            app.resource::<Scenes>().buffers()
        );
        let device = Device::open(self.budget);
        // Version 2 for `set_layer`.
        let (layer_shell, shell_surface_mgr) = {
            let (globals, mut wl) = app.query::<(Res<Globals>, ResMut<Wayland>)>();
            (
                globals.bind_if_offered(&mut wl, 2),
                globals.bind_if_offered(&mut wl, 1),
            )
        };
        app.register_component::<Role>().insert_resource(Surfaces {
            entries: HashMap::new(),
            pending: HashMap::new(),
            to_kick: Vec::new(),
            rescale: Rescale::Settled,
            owner: HashMap::new(),
            layer_shell,
            shell_surface_mgr,
            app_id: self.app_id,
            device,
            compositor,
            dmabuf,
            formats: Formats::default(),
        });
        app.init_resource::<interactivity::KeyboardWindow>();
        app.insert_resource(Seat::new(seat));
        lock::install(app);
        app.system(on_spawned)
            .system(on_lock_surface)
            .system(on_wm_base)
            .system(on_dmabuf)
            .system(on_seat)
            .system(on_pointer)
            .system(on_touch)
            .system(on_keyboard)
            .system(on_repeat_timer)
            .system(on_xdg_surface)
            .system(on_toplevel)
            .system(on_layer_surface)
            .system(on_shell_surface)
            .system(on_settle)
            .system(on_surface)
            .system(on_frame_requested)
            .system(on_atlas_changed)
            .system(on_scale_changed)
            .system(on_callback)
            .system(on_buffer)
            .system(on_removed)
            .system(on_post_tick)
            .system(on_drained)
            .system(on_frame);
    }
}

/// The compositor's layouts for XRGB8888 and ARGB8888, in the order
/// advertised; the implicit modifier is not a layout. Any mention of
/// ARGB8888 says it is imported.
fn on_dmabuf(app: &mut App, e: &ZwpLinuxDmabufV1Event) {
    let (format, m) = match e {
        ZwpLinuxDmabufV1Event::Format { format, .. } => (*format, None),
        ZwpLinuxDmabufV1Event::Modifier {
            format,
            modifier_hi,
            modifier_lo,
            ..
        } => (
            *format,
            Some(((*modifier_hi as u64) << 32) | *modifier_lo as u64),
        ),
    };
    let formats = &mut app.resource_mut::<Surfaces>().formats;
    formats.listed = true;
    let list = match format {
        gles::XRGB8888 => &mut formats.xrgb,
        gles::ARGB8888 => formats.argb.get_or_insert_default(),
        _ => return,
    };
    if let Some(m) = m.filter(|&m| m != MOD_INVALID) {
        list.push(m);
    }
}

fn px_or_zero(v: Val) -> u32 {
    match v {
        Val::Px(p) => p.max(0.0) as u32,
        _ => 0,
    }
}

/// A window (its `InWindow` is itself) gets a surface, its role objects
/// and the initial commit with no buffer.
fn on_spawned(app: &mut App, s: &Spawned) {
    let is_window = app
        .component::<InWindow>(s.id)
        .is_some_and(|w| w.0 == Some(s.id));
    if !is_window {
        return;
    }
    let role = app.component::<Role>(s.id).cloned().unwrap_or_default();
    let (title, transparent) = app
        .widget::<Window>(s.id)
        .map(|w| (w.title.clone(), w.clear().is_transparent()))
        .unwrap_or_default();
    let requested = {
        let style = app
            .component::<LayoutStyle>(s.id)
            .expect("a window has a style");
        (px_or_zero(style.width), px_or_zero(style.height))
    };
    let compositor = *app.resource::<WlCompositor>();
    let wm_base = *app.resource::<XdgWmBase>();
    let session_lock = app.resource::<SessionLock>().object();

    let (mut surfaces, mut wl) = app.query::<(ResMut<Surfaces>, ResMut<Wayland>)>();
    let surface = compositor.create_surface(&mut wl);
    let Pending {
        hidden: pending_hidden,
        layer: wanted_layer,
        showing_home: pending_showing_home,
        scrim: pending_scrim,
    } = surfaces.pending.remove(&s.id).unwrap_or_default();
    let layer = match &role {
        Role::Layer(l) => {
            let mut l = l.clone();
            if let Some(wanted) = wanted_layer {
                l.layer = wanted;
            }
            Some((l, requested))
        }
        Role::Toplevel | Role::Lock(_) => None,
    };
    let hidden = pending_hidden && matches!(role, Role::Layer(_));
    let mut in_place = None;
    let shell = match role {
        Role::Toplevel => {
            let xdg = wm_base.get_xdg_surface(&mut wl, surface);
            let toplevel = xdg.get_toplevel(&mut wl);
            toplevel.set_title(&mut wl, &title);
            toplevel.set_app_id(&mut wl, &surfaces.app_id);
            surfaces.owner.insert(xdg.id(), s.id);
            surfaces.owner.insert(toplevel.id(), s.id);
            Shell::Toplevel { xdg, toplevel }
        }
        Role::Layer(_) => {
            let l = &layer.as_ref().expect("a layer role has layer state").0;
            let shell = surfaces.layer_shell.expect(
                "presentation: a Role::Layer window needs zwlr_layer_shell_v1, which the compositor does not offer",
            );
            let ls = shell.get_layer_surface(&mut wl, surface, None, l.layer, &l.namespace);
            // Every layer window gets one, with or without a role: it is
            // also how the window hides in place. Both apply on the
            // initial commit below.
            if let Some(mgr) = surfaces.shell_surface_mgr {
                let role = l.shell_role.unwrap_or(ShellRole::None);
                let shell_surface = mgr.get_shell_surface(&mut wl, ls, role);
                if hidden {
                    shell_surface.set_hidden(&mut wl, 1);
                }
                let showing_home = pending_showing_home;
                if showing_home {
                    shell_surface.set_showing_home(&mut wl, 1);
                }
                if let Some((r, g, b, a)) = pending_scrim {
                    shell_surface.set_scrim(&mut wl, r, g, b, a);
                }
                surfaces.owner.insert(shell_surface.id(), s.id);
                in_place = Some(InPlace {
                    shell_surface,
                    show_pending: false,
                    showing_home,
                    scrim: pending_scrim,
                });
            }
            ls.set_anchor(&mut wl, l.anchor);
            ls.set_exclusive_zone(&mut wl, l.exclusive_zone);
            ls.set_keyboard_interactivity(&mut wl, l.keyboard_interactivity);
            ls.set_size(&mut wl, requested.0, requested.1);
            surfaces.owner.insert(ls.id(), s.id);
            Shell::Layer(ls)
        }
        Role::Lock(output) => {
            let lock = session_lock.expect(
                "presentation: a Role::Lock window needs the session lock: call SessionLock::lock first",
            );
            let ls = lock.get_lock_surface(&mut wl, surface, output);
            surfaces.owner.insert(ls.id(), s.id);
            Shell::Lock(ls)
        }
    };
    // The initial commit asks an xdg or layer surface's first configure.
    // A lock surface is configured as soon as it is made, and committing
    // before acking that configure is a protocol error.
    if !matches!(shell, Shell::Lock(_)) {
        surface.commit(&mut wl);
    }
    surfaces.owner.insert(surface.id(), s.id);
    surfaces.entries.insert(
        s.id,
        Entry {
            surface,
            shell,
            proposed: (0, 0),
            size: Size::ZERO,
            scale: 1,
            scale_sent: 1,
            configured: false,
            callback: None,
            wanting: false,
            slots: None,
            frames: 0,
            hidden,
            layer,
            transparent,
            commit_wanted: false,
            configure: None,
            attached: false,
            unmapped: false,
            in_place,
            layer_held: false,
        },
    );
}

fn on_wm_base(app: &mut App, e: &XdgWmBaseEvent) {
    let XdgWmBaseEvent::Ping { wm_base, serial } = e;
    wm_base.pong(&mut app.resource_mut::<Wayland>(), *serial);
}

fn device_size(size: Size, scale: i32) -> (u32, u32) {
    let s = scale.max(1) as f32;
    (
        ((size.width * s).round() as u32).max(1),
        ((size.height * s).round() as u32).max(1),
    )
}

/// Forget both buffers' owner rows, then destroy the buffers and targets.
fn teardown_slots(
    slots: Slots,
    owner: &mut HashMap<ObjectId, NodeId>,
    device: &mut Device,
    wl: &mut Wayland,
) {
    for s in &slots.slots {
        owner.remove(&s.buffer.id());
    }
    slots.destroy(device, wl);
}

/// Drop the slots, if any, and make new ones at the entry's size and
/// scale, owned by `w`.
fn replace_slots(
    entry: &mut Entry,
    owner: &mut HashMap<ObjectId, NodeId>,
    device: &mut Device,
    dmabuf: ZwpLinuxDmabufV1,
    formats: &Formats,
    wl: &mut Wayland,
    w: NodeId,
) {
    if let Some(old) = entry.slots.take() {
        teardown_slots(old, owner, device, wl);
    }
    let (dw, dh) = device_size(entry.size, entry.scale);
    let (alpha, modifiers) = formats.pick(entry.transparent);
    let slots = Slots::create(device, wl, dmabuf, alpha, modifiers, dw, dh);
    for s in &slots.slots {
        owner.insert(s.buffer.id(), w);
    }
    entry.slots = Some(slots);
}

/// The shell configured `w`: settle the size, make slots if the device
/// size changed, report `Resized`, and have a frame follow.
///
/// A new device size also drops the outstanding frame callback: the
/// configure must be answered with a buffer of the new size, and a
/// compositor may never answer the callback of a surface it does not
/// show (one occluded, or on an output that is off), which would leave
/// the window drawn, and hit-tested, at its old size forever. A dropped
/// callback that fires after all has no owner and is ignored.
///
/// A frame always follows, and only one. A new size relayouts, and that
/// relayout's own `RequestFrame` asks for the frame, after everything the
/// layout change set off has run; an unchanged size asks for it here.
/// `window` swallows every `RequestFrame` while one is pending, and a
/// window often is (the request it raised for its own content comes
/// before its first configure): its pending bit is cleared, as `wanting`
/// already holds that request, so the next one gets through.
fn settle(app: &mut App, w: NodeId, proposed: (i32, i32)) {
    let layout = app
        .component::<ComputedLayout>(w)
        .map(|l| l.rect.size)
        .unwrap_or(Size::ZERO);
    let pick = |p: i32, l: f32, d: f32| {
        if p > 0 {
            p as f32
        } else if l > 0.0 {
            l
        } else {
            d
        }
    };
    let size = Size::new(
        pick(proposed.0, layout.width, DEFAULT_SIZE.width),
        pick(proposed.1, layout.height, DEFAULT_SIZE.height),
    );
    let hidden = {
        let (mut surfaces, mut wl) = app.query::<(ResMut<Surfaces>, ResMut<Wayland>)>();
        let s = &mut *surfaces;
        let Some(entry) = s.entries.get_mut(&w) else {
            return;
        };
        entry.size = size;
        entry.configured = true;
        if entry.hidden {
            // Hidden windows defer slot allocation and resize until shown so
            // reconfigures (such as keyboard zone changes) don't churn DMABUFs
            // for invisible surfaces.
            true
        } else {
            settle_slots(s, w, &mut wl);
            false
        }
    };
    app.emit(Resized { size }, w);
    if hidden {
        return;
    }
    // Its standing request is wanted already; the frame is asked for below.
    if let Some(window) = app.widget_mut::<Window>(w) {
        window.reopen();
    }
    if size == layout {
        app.signal(RequestFrame(w));
    }
}

/// A rendered window's slots for its settled size: new ones if the device
/// size changed, dropping the outstanding callback; a frame wanted either
/// way.
fn settle_slots(s: &mut Surfaces, w: NodeId, wl: &mut Wayland) {
    let Some(entry) = s.entries.get_mut(&w) else {
        return;
    };
    let (dw, dh) = device_size(entry.size, entry.scale);
    let stale = entry
        .slots
        .as_ref()
        .is_none_or(|b| (b.width, b.height) != (dw, dh));
    if stale {
        entry.drop_callback(&mut s.owner);
        replace_slots(
            entry,
            &mut s.owner,
            &mut s.device,
            s.dmabuf,
            &s.formats,
            wl,
            w,
        );
    }
    entry.wanting = true;
}

/// The one decision: configured, not hidden, no callback outstanding, a
/// slot free and wanting gives `Frame(w)`. Otherwise the next request,
/// `done`, `release` or show kicks again.
fn kick(app: &mut App, w: NodeId) {
    let ready = app.resource::<Surfaces>().entries.get(&w).is_some_and(|e| {
        e.configured
            && !e.hidden
            && e.callback.is_none()
            && e.wanting
            && e.slots.as_ref().is_some_and(|b| {
                (b.width, b.height) == device_size(e.size, e.scale) && b.free_slot().is_some()
            })
    });
    if ready {
        app.resource_mut::<Surfaces>()
            .entries
            .get_mut(&w)
            .unwrap()
            .wanting = false;
        app.signal(Frame(w));
    }
}

fn on_toplevel(app: &mut App, e: &XdgToplevelEvent) {
    match e {
        XdgToplevelEvent::Configure {
            toplevel,
            width,
            height,
            ..
        } => {
            if let Some((_, entry)) = app.resource_mut::<Surfaces>().entry_of(toplevel.id()) {
                entry.proposed = (*width, *height);
            }
        }
        XdgToplevelEvent::Close { toplevel } => {
            if let Some(w) = app
                .resource::<Surfaces>()
                .owner
                .get(&toplevel.id())
                .copied()
            {
                app.emit(CloseRequested, w);
            }
        }
        _ => {}
    }
}

fn on_xdg_surface(app: &mut App, e: &XdgSurfaceEvent) {
    let XdgSurfaceEvent::Configure { surface, serial } = e;
    hold(app, surface.id(), *serial, None);
}

/// Hold a configure of ours for the next `Tick`, over any held. `None` is
/// a toplevel's: its size came in the `xdg_toplevel.configure` before.
fn hold(app: &mut App, role: ObjectId, serial: u32, size: Option<(u32, u32)>) {
    let mut surfaces = app.resource_mut::<Surfaces>();
    if let Some((_, entry)) = surfaces.entry_of(role) {
        let size = size.map_or(entry.proposed, |(w, h)| (w as i32, h as i32));
        entry.configure = Some(Configure { serial, size });
    }
}

/// Ack and settle every held configure. Every shell protocol here lets a
/// client ack only the latest of several. At `Tick`, before `PostTick`'s
/// layout, so the frame a settle asks for draws the new layout.
fn on_settle(app: &mut App, _: &Tick) {
    let mut held = Vec::new();
    {
        let (mut surfaces, mut wl) = app.query::<(ResMut<Surfaces>, ResMut<Wayland>)>();
        for (&w, entry) in &mut surfaces.entries {
            let Some(Configure { serial, size }) = entry.configure.take() else {
                continue;
            };
            match &entry.shell {
                Shell::Toplevel { xdg, .. } => xdg.ack_configure(&mut wl, serial),
                Shell::Layer(ls) => ls.ack_configure(&mut wl, serial),
                Shell::Lock(ls) => ls.ack_configure(&mut wl, serial),
            }
            held.push((w, size));
        }
    }
    for (w, size) in held {
        settle(app, w, size);
    }
}

fn on_layer_surface(app: &mut App, e: &ZwlrLayerSurfaceV1Event) {
    match e {
        ZwlrLayerSurfaceV1Event::Configure {
            layer_surface,
            serial,
            width,
            height,
        } => hold(app, layer_surface.id(), *serial, Some((*width, *height))),
        // FIXME: the compositor closes a layer surface when its output goes
        // away, or when there is none. Most windows ignore `CloseRequested`,
        // so they stay without a surface. Drop the dead surface but keep the
        // window, and give it a new one when an output appears.
        ZwlrLayerSurfaceV1Event::Closed { layer_surface } => {
            if let Some(w) = app
                .resource::<Surfaces>()
                .owner
                .get(&layer_surface.id())
                .copied()
            {
                app.emit(CloseRequested, w);
            }
        }
    }
}

/// The compositor says whether a window's output shows home: kept, and
/// emitted at the window as [`ShowingHome`].
fn on_shell_surface(app: &mut App, e: &MxShellSurfaceV1Event) {
    let MxShellSurfaceV1Event::ShowingHome {
        shell_surface,
        showing,
    } = e;
    let showing = *showing != 0;
    let window = {
        let mut surfaces = app.resource_mut::<Surfaces>();
        let Some(w) = surfaces.owner.get(&shell_surface.id()).copied() else {
            return;
        };
        if let Some(in_place) = surfaces
            .entries
            .get_mut(&w)
            .and_then(|e| e.in_place.as_mut())
        {
            in_place.showing_home = showing;
        }
        w
    };
    app.emit(ShowingHome { showing }, window);
}

fn on_lock_surface(app: &mut App, e: &ExtSessionLockSurfaceV1Event) {
    let ExtSessionLockSurfaceV1Event::Configure {
        session_lock_surface,
        serial,
        width,
        height,
    } = e;
    hold(
        app,
        session_lock_surface.id(),
        *serial,
        Some((*width, *height)),
    );
}

fn on_frame_requested(app: &mut App, r: &FrameRequested) {
    if let Some(entry) = app.resource_mut::<Surfaces>().entries.get_mut(&r.0) {
        entry.wanting = true;
    }
    kick(app, r.0);
}

/// The atlas changed this tick: upload before any frame the same tick's
/// changes request. `OnChanged<Atlas>` is queued by the core at
/// `PostTick`, ahead of the `RequestFrame` that render's own `OnChanged`
/// handlers raise, so a page always has its texture before a command
/// samples it.
fn on_atlas_changed(app: &mut App, _: &OnChanged<Atlas>) {
    let (mut surfaces, atlas) = app.query::<(ResMut<Surfaces>, Res<Atlas>)>();
    surfaces.device.upload(atlas);
}

/// The atlas rasterizes at the largest scale any live window reports
/// (`1.0` for one that has not reported), so no window samples tiles
/// finer than it can show. A rebuild invalidates every tile a widget
/// kept, so `Rescaled` goes to each window and all its descendants. This
/// signal is queued after the window's own `on_scale_factor_changed` ran
/// (an `Emitted` follows its event's handlers), so `Window::scale` is
/// already the new value here.
fn on_scale_changed(app: &mut App, _: &Emitted<ScaleFactorChanged>) {
    let windows: Vec<(NodeId, f32)> = app
        .widgets::<Window>()
        .map(|(id, w)| (id, w.scale()))
        .collect();
    let Some(max) = windows.iter().map(|&(_, s)| s).reduce(f32::max) else {
        return;
    };
    if !app.resource_mut::<Atlas>().set_scale(max) {
        return;
    }
    app.resource_mut::<Surfaces>().rescale = Rescale::Pending;
    let mut targets = Vec::new();
    for (id, _) in windows {
        targets.push(id);
        targets.extend(app.descendants(id));
    }
    app.emit(Rescaled, targets);
}

/// The paint the last rebuild caused is displayed now: every window may
/// draw again. A rebuild since the drain was queued leaves it pending.
fn on_drained(app: &mut App, _: &Emitted<Drained>) {
    let windows: Vec<NodeId> = {
        let mut surfaces = app.resource_mut::<Surfaces>();
        if surfaces.rescale != Rescale::Draining {
            return;
        }
        surfaces.rescale = Rescale::Settled;
        surfaces.entries.keys().copied().collect()
    };
    for w in windows {
        kick(app, w);
    }
}

/// The drawer and the commit: the last `Frame` system to run.
fn on_frame(app: &mut App, f: &Frame) {
    let w = f.0;
    let (mut surfaces, mut wl, mut scenes, atlas) = app.query::<(
        ResMut<Surfaces>,
        ResMut<Wayland>,
        ResMut<Scenes>,
        Res<Atlas>,
    )>();
    let s = &mut *surfaces;
    let Some(entry) = s.entries.get_mut(&w) else {
        return;
    };
    if !entry.configured || entry.hidden {
        return;
    }
    if entry.callback.is_some() {
        entry.wanting = true;
        return;
    }
    let Some(slots) = entry.slots.as_mut() else {
        return;
    };
    if s.rescale != Rescale::Settled {
        // The atlas is newer than the paint render just walked. Render
        // kept this walk's damage, which no slot will hold, so every
        // slot redraws whole; `on_drained` kicks.
        for slot in &mut slots.slots {
            slot.drawn = None;
        }
        entry.wanting = true;
        return;
    }
    let Some(i) = slots.free_slot() else {
        entry.wanting = true;
        return;
    };
    let age = slots.slots[i]
        .drawn
        .map(|d| (entry.frames - d) as usize)
        .unwrap_or(0);
    // Only a scroll moved since the frame in the other slot: copy that
    // frame shifted and draw the strip it leaves.
    let drawn = slots.slots.each_ref().map(|s| s.drawn);
    let shifted =
        slots::previous(&drawn, i, entry.frames).and_then(|j| scenes.shift(w).map(|sh| (sh, j)));
    let queue = match shifted {
        Some((sh, _)) => scenes.queue_shifted(w, sh, age),
        None => scenes.queue(w, age),
    };
    let Some(queue) = queue.filter(|q| !q.scissor.is_empty()) else {
        // Nothing to draw. The commit goes out bare: the current buffer
        // stays, and the compositor applies what was pending. It still asks
        // for the next refresh, so a window that keeps wanting frames (a
        // transition on something that draws nothing) waits for it rather
        // than running again at once. With no buffer at the compositor
        // there is no refresh to wait for: only a requested commit goes.
        let wanted = std::mem::take(&mut entry.commit_wanted);
        if entry.attached {
            let callback = entry.surface.frame(&mut wl);
            s.owner.insert(callback.id(), w);
            entry.callback = Some(callback);
        } else if !wanted {
            return;
        }
        if let Some(in_place) = &mut entry.in_place {
            in_place.send_pending_show(&mut wl);
        }
        entry.surface.commit(&mut wl);
        return;
    };
    // Two roundings of the same size must agree: the slots' came from
    // `device_size`, which rounds the logical size times the scale, and
    // the queue's is what `render` walked at. Round here too — truncating
    // would make a fractional device size differ from the slots' forever,
    // and every frame would decline and want again.
    let want = (
        queue.size.width.round() as u32,
        queue.size.height.round() as u32,
    );
    if want != (slots.width, slots.height) {
        // A frame between a configure and the layout that follows it:
        // the layout's change requests the frame that fits. A widget must
        // preserve the compositor-configured window size when editing other
        // style fields: an arbitrary size change has no matching configure
        // to update the slots and can leave the window without a callback.
        entry.wanting = true;
        return;
    }
    // Spike: `MECHA_FRAME_STATS=1` logs each drawn frame (upload + shift + draw, CPU side;
    // etna2d's draw includes its wait for the 2D core, gles only queues).
    let t0 = std::time::Instant::now();
    s.device.upload(atlas);
    if let Some((sh, j)) = shifted {
        s.device.shift(
            &slots.slots[j].target,
            &slots.slots[i].target,
            sh,
            &queue.copy,
        );
    }
    let slot = &mut slots.slots[i];
    s.device.draw(&slot.target, queue);
    // Read once: the gles path must not pay an environment lookup on every frame.
    static FRAME_STATS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *FRAME_STATS.get_or_init(|| std::env::var_os("MECHA_FRAME_STATS").is_some()) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        eprintln!(
            "MWFRAME {:.3} {} us",
            now.as_secs_f64(),
            t0.elapsed().as_micros()
        );
    }
    if entry.scale != entry.scale_sent {
        entry.surface.set_buffer_scale(&mut wl, entry.scale);
        entry.scale_sent = entry.scale;
    }
    entry.surface.attach(&mut wl, Some(slot.buffer), 0, 0);
    entry.attached = true;
    // A shift moved everything in its area; a redraw changed its scissor.
    let shifted_area = shifted.map(|(sh, _)| [sh.area]);
    for &r in shifted_area.as_ref().map_or(&queue.scissor[..], |a| &a[..]) {
        let (x, y, dw, dh) = outward(r);
        entry.surface.damage_buffer(&mut wl, x, y, dw, dh);
    }
    let callback = entry.surface.frame(&mut wl);
    s.owner.insert(callback.id(), w);
    entry.callback = Some(callback);
    // A show goes with the buffer it shows.
    if let Some(in_place) = &mut entry.in_place {
        in_place.send_pending_show(&mut wl);
    }
    entry.surface.commit(&mut wl);
    entry.commit_wanted = false;
    slot.held = true;
    slot.drawn = Some(entry.frames);
    entry.frames += 1;
    scenes.presented(w);
}

/// A device-pixel rect rounded outward: `(x, y, width, height)` as
/// `damage_buffer` takes them.
fn outward(r: Rect) -> (i32, i32, i32, i32) {
    let x0 = r.x().floor() as i32;
    let y0 = r.y().floor() as i32;
    let x1 = r.right().ceil() as i32;
    let y1 = r.bottom().ceil() as i32;
    (x0, y0, x1 - x0, y1 - y0)
}

fn on_callback(app: &mut App, e: &WlCallbackEvent) {
    let WlCallbackEvent::Done { callback, .. } = e;
    let w = {
        let mut surfaces = app.resource_mut::<Surfaces>();
        let Some(w) = surfaces.owner.remove(&callback.id()) else {
            return;
        };
        if let Some(entry) = surfaces.entries.get_mut(&w)
            && entry.callback == Some(*callback)
        {
            entry.callback = None;
        }
        w
    };
    kick(app, w);
}

/// Ask frames for the windows `set_hidden` showed while they were still
/// configured (allocating or resizing their slots now if deferred while
/// hidden), and after a rebuild queue [`Drained`] behind paint's drain.
fn on_post_tick(app: &mut App, _: &PostTick) {
    let (windows, drain) = {
        let (mut surfaces, mut wl) = app.query::<(ResMut<Surfaces>, ResMut<Wayland>)>();
        let s = &mut *surfaces;
        let drain = s.rescale == Rescale::Pending;
        if drain {
            s.rescale = Rescale::Draining;
        }
        let mut windows = Vec::new();
        for w in std::mem::take(&mut s.to_kick) {
            let Some(entry) = s.entries.get(&w) else {
                continue;
            };
            if entry.hidden {
                continue;
            }
            if entry.configured {
                settle_slots(s, w, &mut wl);
            }
            windows.push(w);
        }
        (windows, drain)
    };
    // Asked for, not kicked: a `Frame` signalled here would run before the
    // signals this tick's changes raise (animation's `Layout` copy among
    // them), and draw what they have yet to update. A request takes the
    // way every frame does, after them. `window` lets it through though
    // one is out, as `wanting` holds that one.
    for w in windows {
        if let Some(window) = app.widget_mut::<Window>(w) {
            window.reopen();
        }
        app.signal(RequestFrame(w));
    }
    if drain {
        app.emit(Drained, Vec::new());
    }
}

fn on_buffer(app: &mut App, e: &WlBufferEvent) {
    let WlBufferEvent::Release { buffer } = e;
    let w = {
        let mut surfaces = app.resource_mut::<Surfaces>();
        let Some((w, entry)) = surfaces.entry_of(buffer.id()) else {
            return;
        };
        if let Some(b) = entry.slots.as_mut()
            && let Some(slot) = b.slots.iter_mut().find(|s| s.buffer == *buffer)
        {
            slot.held = false;
        }
        w
    };
    kick(app, w);
}

/// A new preferred scale: report it, and if configured rescale the
/// slots and want a frame. The same scale again does nothing.
fn on_surface(app: &mut App, e: &WlSurfaceEvent) {
    let WlSurfaceEvent::PreferredBufferScale { surface, factor } = e else {
        return;
    };
    let changed = {
        let (mut surfaces, mut wl) = app.query::<(ResMut<Surfaces>, ResMut<Wayland>)>();
        let s = &mut *surfaces;
        let Some(w) = s.owner.get(&surface.id()).copied() else {
            return;
        };
        let entry = s.entries.get_mut(&w).expect("owned objects have entries");
        if entry.scale == *factor {
            None
        } else {
            entry.scale = *factor;
            // A hidden window rescales its slots when shown. Keep any
            // outstanding callback: dropping it here would let `kick` draw
            // before `on_scale_changed` rebuilds the atlas.
            if entry.configured && !entry.hidden {
                replace_slots(
                    entry,
                    &mut s.owner,
                    &mut s.device,
                    s.dmabuf,
                    &s.formats,
                    &mut wl,
                    w,
                );
                entry.wanting = true;
            }
            Some(w)
        }
    };
    if let Some(w) = changed {
        app.emit(
            ScaleFactorChanged {
                scale: *factor as f32,
            },
            w,
        );
        kick(app, w);
    }
}

/// Every entry whose window is gone is torn down: the role objects, the
/// slots and their targets, then the surface. A late event for any of
/// them finds no owner and is skipped.
fn on_removed(app: &mut App, _: &Removed) {
    seat::drop_removed_windows(app);
    // What was asked for windows removed before they had an entry.
    let dead: Vec<NodeId> = {
        let surfaces = app.resource::<Surfaces>();
        surfaces
            .pending
            .keys()
            .copied()
            .filter(|&w| !app.is_live(w))
            .collect()
    };
    {
        let mut surfaces = app.resource_mut::<Surfaces>();
        for w in dead {
            surfaces.pending.remove(&w);
        }
    }
    let gone: Vec<NodeId> = {
        let surfaces = app.resource::<Surfaces>();
        surfaces
            .entries
            .keys()
            .copied()
            .filter(|&w| !app.is_live(w))
            .collect()
    };
    if gone.is_empty() {
        return;
    }
    let (mut surfaces, mut wl) = app.query::<(ResMut<Surfaces>, ResMut<Wayland>)>();
    let s = &mut *surfaces;
    for w in gone {
        let mut entry = s.entries.remove(&w).unwrap();
        entry.drop_callback(&mut s.owner);
        match entry.shell {
            Shell::Toplevel { xdg, toplevel } => {
                toplevel.destroy(&mut wl);
                xdg.destroy(&mut wl);
                s.owner.remove(&toplevel.id());
                s.owner.remove(&xdg.id());
            }
            Shell::Layer(ls) => {
                // Its add-on goes first.
                if let Some(in_place) = &entry.in_place {
                    in_place.shell_surface.destroy(&mut wl);
                    s.owner.remove(&in_place.shell_surface.id());
                }
                ls.destroy(&mut wl);
                s.owner.remove(&ls.id());
            }
            Shell::Lock(ls) => {
                ls.destroy(&mut wl);
                s.owner.remove(&ls.id());
            }
        }
        if let Some(slots) = entry.slots {
            teardown_slots(slots, &mut s.owner, &mut s.device, &mut wl);
        }
        entry.surface.destroy(&mut wl);
        s.owner.remove(&entry.surface.id());
    }
}
