//! The latest user input event that carried a Wayland serial, installed by
//! [`WaylandModule`](crate::WaylandModule).
//!
//! Tracks `wl_pointer`, `wl_touch` and `wl_keyboard` focus directly from
//! the wire events and records the latest `(seat, serial, surface)` from
//! pointer button, touch down/up and keyboard key events, for requests
//! such as `xdg_activation_token_v1.set_serial` and `set_surface`.
//!
//! [`LastInput::get`] checks [`Wayland::is_live`] on both the seat and the
//! surface, so callers never name a destroyed `wl_surface` before
//! `wl_display.delete_id` arrives; `delete_id` forgets the id before it
//! can be reused.

use app::prelude::*;

use crate::{
    Interface, ObjectId, Wayland, WlDisplayEvent, WlKeyboard, WlKeyboardEvent, WlPointer,
    WlPointerEvent, WlSeat, WlSurface, WlTouch, WlTouchEvent,
};

/// The latest pointer button, touch or key event's `(seat, serial, surface)`.
#[derive(Default)]
pub struct LastInput {
    pointer_focus: Vec<(WlPointer, WlSurface)>,
    keyboard_focus: Vec<(WlKeyboard, WlSurface)>,
    touches: Vec<(WlTouch, i32, WlSurface)>,
    last: Option<(WlSeat, u32, WlSurface)>,
}
impl Resource for LastInput {}

impl LastInput {
    /// The latest recorded `(seat, serial, surface)` whose seat and surface
    /// are still live on `wl`.
    pub fn get(&self, wl: &Wayland) -> Option<(WlSeat, u32, WlSurface)> {
        let (seat, serial, surface) = self.last?;
        (wl.is_live(seat) && wl.is_live(surface)).then_some((seat, serial, surface))
    }
}

pub(crate) fn install(app: &mut App) {
    app.init_resource::<LastInput>()
        .system(on_pointer)
        .system(on_touch)
        .system(on_keyboard)
        .system(on_display);
}

fn record(app: &mut App, surface: WlSurface, serial: u32) {
    if !app.has_resource::<WlSeat>() {
        return;
    }
    let seat = *app.resource::<WlSeat>();
    let live = {
        let wl = app.resource::<Wayland>();
        wl.is_live(seat) && wl.is_live(surface)
    };
    if live {
        app.resource_mut::<LastInput>().last = Some((seat, serial, surface));
    }
}

fn set_focus<T: PartialEq>(list: &mut Vec<(T, WlSurface)>, device: T, surface: WlSurface) {
    if let Some((_, s)) = list.iter_mut().find(|(d, _)| *d == device) {
        *s = surface;
    } else {
        list.push((device, surface));
    }
}

fn on_pointer(app: &mut App, e: &WlPointerEvent) {
    match e {
        WlPointerEvent::Enter {
            pointer, surface, ..
        } => {
            set_focus(
                &mut app.resource_mut::<LastInput>().pointer_focus,
                *pointer,
                *surface,
            );
        }
        WlPointerEvent::Leave { pointer, .. } => {
            let has = app
                .resource::<LastInput>()
                .pointer_focus
                .iter()
                .any(|(p, _)| *p == *pointer);
            if has {
                app.resource_mut::<LastInput>()
                    .pointer_focus
                    .retain(|(p, _)| *p != *pointer);
            }
        }
        WlPointerEvent::Button {
            pointer, serial, ..
        } => {
            let surface = app
                .resource::<LastInput>()
                .pointer_focus
                .iter()
                .find(|(p, _)| *p == *pointer)
                .map(|(_, s)| *s);
            if let Some(surface) = surface {
                record(app, surface, *serial);
            }
        }
        _ => {}
    }
}

fn on_touch(app: &mut App, e: &WlTouchEvent) {
    match e {
        WlTouchEvent::Down {
            touch,
            serial,
            surface,
            id,
            ..
        } => {
            {
                let touches = &mut app.resource_mut::<LastInput>().touches;
                if let Some((_, _, s)) = touches.iter_mut().find(|(t, i, _)| t == touch && i == id)
                {
                    *s = *surface;
                } else {
                    touches.push((*touch, *id, *surface));
                }
            }
            record(app, *surface, *serial);
        }
        WlTouchEvent::Up {
            touch, serial, id, ..
        } => {
            let pos = app
                .resource::<LastInput>()
                .touches
                .iter()
                .position(|(t, i, _)| t == touch && i == id);
            if let Some(pos) = pos {
                let (_, _, surface) = app.resource_mut::<LastInput>().touches.swap_remove(pos);
                record(app, surface, *serial);
            }
        }
        WlTouchEvent::Cancel { touch } => {
            let has = app
                .resource::<LastInput>()
                .touches
                .iter()
                .any(|(t, _, _)| t == touch);
            if has {
                app.resource_mut::<LastInput>()
                    .touches
                    .retain(|(t, _, _)| t != touch);
            }
        }
        _ => {}
    }
}

fn on_keyboard(app: &mut App, e: &WlKeyboardEvent) {
    match e {
        WlKeyboardEvent::Enter {
            keyboard, surface, ..
        } => {
            set_focus(
                &mut app.resource_mut::<LastInput>().keyboard_focus,
                *keyboard,
                *surface,
            );
        }
        WlKeyboardEvent::Leave { keyboard, .. } => {
            let has = app
                .resource::<LastInput>()
                .keyboard_focus
                .iter()
                .any(|(k, _)| *k == *keyboard);
            if has {
                app.resource_mut::<LastInput>()
                    .keyboard_focus
                    .retain(|(k, _)| *k != *keyboard);
            }
        }
        WlKeyboardEvent::Key {
            keyboard, serial, ..
        } => {
            let surface = app
                .resource::<LastInput>()
                .keyboard_focus
                .iter()
                .find(|(k, _)| *k == *keyboard)
                .map(|(_, s)| *s);
            if let Some(surface) = surface {
                record(app, surface, *serial);
            }
        }
        _ => {}
    }
}

fn on_display(app: &mut App, e: &WlDisplayEvent) {
    let WlDisplayEvent::DeleteId { id, .. } = e else {
        return;
    };
    let id = ObjectId(*id);
    let hits = {
        let input = app.resource::<LastInput>();
        input
            .pointer_focus
            .iter()
            .any(|(p, s)| p.id() == id || s.id() == id)
            || input
                .keyboard_focus
                .iter()
                .any(|(k, s)| k.id() == id || s.id() == id)
            || input
                .touches
                .iter()
                .any(|(t, _, s)| t.id() == id || s.id() == id)
            || input
                .last
                .is_some_and(|(seat, _, surface)| seat.id() == id || surface.id() == id)
    };
    if !hits {
        return;
    }
    let mut input = app.resource_mut::<LastInput>();
    input
        .pointer_focus
        .retain(|(p, s)| p.id() != id && s.id() != id);
    input
        .keyboard_focus
        .retain(|(k, s)| k.id() != id && s.id() != id);
    input
        .touches
        .retain(|(t, _, s)| t.id() != id && s.id() != id);
    if input
        .last
        .is_some_and(|(seat, _, surface)| seat.id() == id || surface.id() == id)
    {
        input.last = None;
    }
}
