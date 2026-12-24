//! Text fields: an item that is a `widgets::Input` is edited while it has
//! the focus.

use app::{App, NodeId};
use interactivity::{Focusable, KeyboardFocus};
use widgets::{Input, InputFocus};

/// Whether `id` is a text field that takes typing. A disabled one isn't
/// `Focusable`.
pub(crate) fn is_field(app: &App, id: NodeId) -> bool {
    app.widget::<Input>(id).is_some() && app.component::<Focusable>(id).is_some_and(|f| f.0)
}

/// The text field typing goes to, in whichever window.
pub(crate) fn edited(app: &App) -> Option<NodeId> {
    app.resource::<KeyboardFocus>()
        .focused()
        .filter(|&id| is_field(app, id))
}

/// Type into `field`. Its `InputFocus` shows the caret, and has
/// `text-input` tell the input method.
pub(crate) fn edit(app: &mut App, field: NodeId) {
    if edited(app) == Some(field) {
        return;
    }
    leave(app);
    app.resource_mut::<KeyboardFocus>().focus(field);
    app.emit(InputFocus { focused: true }, field);
}

/// Stop typing into the field being edited, if any.
pub(crate) fn leave(app: &mut App) {
    if let Some(field) = edited(app) {
        app.resource_mut::<KeyboardFocus>().blur();
        app.emit(InputFocus { focused: false }, field);
    }
}
