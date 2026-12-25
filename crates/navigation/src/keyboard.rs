//! Keys to intents.

use app::App;
use interactivity::{KeyMeaning, KeyState, KeyboardInput};

use crate::field;
use crate::focus::NavFocus;
use crate::intent::{NavDirection, NavIntent};
use crate::ring;

pub(crate) fn on_key(app: &mut App, key: &KeyboardInput) {
    let editing = field::edited(app).is_some();
    if let Some(intent) = intent(key, editing) {
        app.signal(intent);
    } else if !editing && types(key) {
        // Typing isn't navigating: the focus hides, as on a press.
        app.resource_mut::<NavFocus>().visible = false;
        ring::sync(app);
    }
}

/// Whether `key` puts a character in. Not a space, which activates: held, it
/// repeats without an intent.
fn types(key: &KeyboardInput) -> bool {
    let m = key.modifiers;
    key.state != KeyState::Released
        && !(m.ctrl || m.alt || m.logo)
        && matches!(&key.meaning, KeyMeaning::Text(t) if t != " " && !t.chars().any(char::is_control))
}

/// What `key` asks for. While `editing`, the field has the keys that mean
/// something in text. A held key repeats only what moves.
fn intent(key: &KeyboardInput, editing: bool) -> Option<NavIntent> {
    let m = key.modifiers;
    if key.state == KeyState::Released || m.ctrl || m.alt || m.logo {
        return None;
    }
    let intent = match &key.meaning {
        KeyMeaning::Up => NavIntent::Move(NavDirection::Up),
        KeyMeaning::Down => NavIntent::Move(NavDirection::Down),
        KeyMeaning::Left if !editing => NavIntent::Move(NavDirection::Left),
        KeyMeaning::Right if !editing => NavIntent::Move(NavDirection::Right),
        KeyMeaning::Tab if m.shift => NavIntent::PreviousGroup,
        KeyMeaning::Tab => NavIntent::NextGroup,
        KeyMeaning::Enter if !editing => NavIntent::Activate,
        KeyMeaning::Text(text) if !editing && text == " " => NavIntent::Activate,
        KeyMeaning::Escape => NavIntent::Back,
        KeyMeaning::Menu => NavIntent::Menu,
        _ => return None,
    };
    let repeats = matches!(
        intent,
        NavIntent::Move(_) | NavIntent::NextGroup | NavIntent::PreviousGroup
    );
    (repeats || key.state == KeyState::Pressed).then_some(intent)
}

#[cfg(test)]
mod tests {
    use interactivity::Modifiers;

    use super::*;

    fn key(meaning: KeyMeaning, state: KeyState, modifiers: Modifiers) -> KeyboardInput {
        KeyboardInput {
            meaning,
            state,
            modifiers,
        }
    }

    fn pressed(meaning: KeyMeaning, editing: bool) -> Option<NavIntent> {
        intent(
            &key(meaning, KeyState::Pressed, Modifiers::default()),
            editing,
        )
    }

    #[test]
    fn a_field_keeps_the_keys_that_mean_something_in_text() {
        let space = || KeyMeaning::Text(" ".into());
        for meaning in [
            KeyMeaning::Left,
            KeyMeaning::Right,
            KeyMeaning::Enter,
            space(),
        ] {
            assert!(pressed(meaning.clone(), false).is_some(), "{meaning:?}");
            assert_eq!(pressed(meaning.clone(), true), None, "{meaning:?}");
        }
        for meaning in [
            KeyMeaning::Up,
            KeyMeaning::Down,
            KeyMeaning::Tab,
            KeyMeaning::Escape,
        ] {
            assert!(pressed(meaning.clone(), true).is_some(), "{meaning:?}");
        }
        assert_eq!(pressed(KeyMeaning::Text("a".into()), false), None);
    }

    #[test]
    fn shift_reverses_tab_and_other_modifiers_are_shortcuts() {
        let none = Modifiers::default();
        let with = |modifiers| intent(&key(KeyMeaning::Tab, KeyState::Pressed, modifiers), false);
        assert_eq!(with(none), Some(NavIntent::NextGroup));
        let shift = Modifiers {
            shift: true,
            ..none
        };
        assert_eq!(with(shift), Some(NavIntent::PreviousGroup));
        assert_eq!(with(Modifiers { alt: true, ..none }), None);
        let locks = Modifiers {
            caps_lock: true,
            num_lock: true,
            ..none
        };
        assert_eq!(with(locks), Some(NavIntent::NextGroup));
    }

    #[test]
    fn only_moves_repeat() {
        let held = |meaning| {
            intent(
                &key(meaning, KeyState::Repeated, Modifiers::default()),
                false,
            )
        };
        assert!(held(KeyMeaning::Down).is_some());
        assert_eq!(held(KeyMeaning::Enter), None);
        assert_eq!(held(KeyMeaning::Escape), None);
    }
}
