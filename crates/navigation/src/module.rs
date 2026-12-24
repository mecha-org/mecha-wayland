use app::{App, Module};
use interactivity::Contacts;
use scroll::ScrollClock;

use crate::focus::{self, NavFocus};
use crate::group::{NavGroup, NavItem, Remembered};
use crate::intent;
use crate::keyboard;
use crate::ring::{self, FocusRing, RingNode};

/// Registers [`NavItem`] and [`NavGroup`], inserts [`NavFocus`], and
/// [`FocusRing`] unless one is present, and attaches the systems. Installs
/// after `InteractivityModule` and `ScrollModule`.
pub struct NavigationModule;

impl Module for NavigationModule {
    fn install(self, app: &mut App) {
        assert!(
            app.has_resource::<Contacts>(),
            "NavigationModule installs after InteractivityModule"
        );
        assert!(
            app.has_resource::<ScrollClock>(),
            "NavigationModule installs after ScrollModule"
        );
        app.register_component::<NavItem>()
            .register_component::<NavGroup>()
            .register_component::<Remembered>()
            .init_resource::<NavFocus>()
            .init_resource::<FocusRing>()
            .init_resource::<RingNode>()
            .system(keyboard::on_key)
            .system(intent::on_intent)
            .system(focus::on_focus_item)
            .system(focus::on_press)
            .system(focus::on_layout_done)
            .system(ring::on_keyboard_window)
            .system(ring::on_style)
            // A request waits for a layout pass, which needs a tick.
            .pending_check(|app| app.resource::<NavFocus>().has_request());
    }
}
