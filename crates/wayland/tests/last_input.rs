//! `LastInput` against the fake compositor.

use wayland::fake::Fake;
use wayland::prelude::*;

const GLOBALS: &[(&str, u32)] = &[("wl_compositor", 6), ("wl_seat", 9)];

mod ev {
    pub const DELETE_ID: u16 = 1;
    pub const POINTER_ENTER: u16 = 0;
    pub const POINTER_LEAVE: u16 = 1;
    pub const POINTER_BUTTON: u16 = 3;
    pub const TOUCH_DOWN: u16 = 0;
    pub const TOUCH_UP: u16 = 1;
    pub const TOUCH_CANCEL: u16 = 4;
    pub const KEYBOARD_ENTER: u16 = 1;
    pub const KEYBOARD_LEAVE: u16 = 2;
    pub const KEYBOARD_KEY: u16 = 3;
}

fn fake() -> (Fake, WlSeat, WlSurface) {
    let mut f = Fake::new(GLOBALS, |m| m.bind::<WlCompositor>().bind::<WlSeat>());
    let seat = *f.app.resource::<WlSeat>();
    let compositor = *f.app.resource::<WlCompositor>();
    let surface = compositor.create_surface(&mut f.app.resource_mut::<Wayland>());
    f.turn();
    f.requests();
    (f, seat, surface)
}

fn last(f: &Fake) -> Option<(WlSeat, u32, WlSurface)> {
    f.app
        .resource::<LastInput>()
        .get(f.app.resource::<Wayland>())
}

#[test]
fn records_pointer_touch_and_keyboard_serials() {
    let (mut f, seat, surface) = fake();
    assert_eq!(last(&f), None);

    let (pointer, touch, keyboard) = {
        let mut wl = f.app.resource_mut::<Wayland>();
        (
            seat.get_pointer(&mut wl),
            seat.get_touch(&mut wl),
            seat.get_keyboard(&mut wl),
        )
    };
    f.turn();
    f.requests();

    // Pointer enter sets focus without recording; button records; leave drops focus.
    f.send(pointer.id().0, ev::POINTER_ENTER, |w| {
        w.uint(10);
        w.object(surface.id());
        w.fixed(5.0);
        w.fixed(5.0);
    });
    f.turn();
    assert_eq!(last(&f), None);

    f.send(pointer.id().0, ev::POINTER_BUTTON, |w| {
        w.uint(11);
        w.uint(100);
        w.uint(272);
        w.uint(WlPointerButtonState::Pressed as u32);
    });
    f.turn();
    assert_eq!(last(&f), Some((seat, 11, surface)));

    f.send(pointer.id().0, ev::POINTER_LEAVE, |w| {
        w.uint(12);
        w.object(surface.id());
    });
    f.send(pointer.id().0, ev::POINTER_BUTTON, |w| {
        w.uint(13);
        w.uint(110);
        w.uint(272);
        w.uint(WlPointerButtonState::Released as u32);
    });
    f.turn();
    assert_eq!(
        last(&f),
        Some((seat, 11, surface)),
        "button after leave is ignored"
    );

    // Touch down and up update it; cancel drops active touches.
    f.send(touch.id().0, ev::TOUCH_DOWN, |w| {
        w.uint(20);
        w.uint(200);
        w.object(surface.id());
        w.int(0);
        w.fixed(5.0);
        w.fixed(5.0);
    });
    f.turn();
    assert_eq!(last(&f), Some((seat, 20, surface)));

    f.send(touch.id().0, ev::TOUCH_UP, |w| {
        w.uint(21);
        w.uint(210);
        w.int(0);
    });
    f.turn();
    assert_eq!(last(&f), Some((seat, 21, surface)));

    f.send(touch.id().0, ev::TOUCH_DOWN, |w| {
        w.uint(22);
        w.uint(220);
        w.object(surface.id());
        w.int(1);
        w.fixed(5.0);
        w.fixed(5.0);
    });
    f.send(touch.id().0, ev::TOUCH_CANCEL, |_| {});
    f.send(touch.id().0, ev::TOUCH_UP, |w| {
        w.uint(23);
        w.uint(230);
        w.int(1);
    });
    f.turn();
    assert_eq!(
        last(&f),
        Some((seat, 22, surface)),
        "up after cancel is ignored"
    );

    // Keyboard enter + key updates it; leave drops focus.
    f.send(keyboard.id().0, ev::KEYBOARD_ENTER, |w| {
        w.uint(30);
        w.object(surface.id());
        w.array(&[]);
    });
    f.send(keyboard.id().0, ev::KEYBOARD_KEY, |w| {
        w.uint(31);
        w.uint(300);
        w.uint(28);
        w.uint(WlKeyboardKeyState::Pressed as u32);
    });
    f.turn();
    assert_eq!(last(&f), Some((seat, 31, surface)));

    f.send(keyboard.id().0, ev::KEYBOARD_LEAVE, |w| {
        w.uint(32);
        w.object(surface.id());
    });
    f.send(keyboard.id().0, ev::KEYBOARD_KEY, |w| {
        w.uint(33);
        w.uint(310);
        w.uint(28);
        w.uint(WlKeyboardKeyState::Released as u32);
    });
    f.turn();
    assert_eq!(last(&f), Some((seat, 31, surface)));
}

#[test]
fn clears_on_surface_destroy_and_survives_id_reuse() {
    let (mut f, seat, surface) = fake();
    let touch = seat.get_touch(&mut f.app.resource_mut::<Wayland>());
    f.turn();
    f.requests();

    f.send(touch.id().0, ev::TOUCH_DOWN, |w| {
        w.uint(40);
        w.uint(400);
        w.object(surface.id());
        w.int(0);
        w.fixed(5.0);
        w.fixed(5.0);
    });
    f.turn();
    assert_eq!(last(&f), Some((seat, 40, surface)));

    // Destroying the surface hides it immediately, before delete_id arrives.
    surface.destroy(&mut f.app.resource_mut::<Wayland>());
    assert_eq!(last(&f), None);

    // Once delete_id arrives and the id is reused for a new surface, the old
    // entry stays gone rather than aliasing the new surface.
    let old_id = surface.id();
    f.send(wayland::DISPLAY.0, ev::DELETE_ID, |w| w.uint(old_id.0));
    f.turn();
    let compositor = *f.app.resource::<WlCompositor>();
    let reused = compositor.create_surface(&mut f.app.resource_mut::<Wayland>());
    assert_eq!(reused.id(), old_id);
    assert_eq!(last(&f), None);
}
