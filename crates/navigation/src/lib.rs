#![forbid(unsafe_code)]
//! Focus navigation: using an app without a pointer.
//!
//! One item per window has the focus. A [`NavIntent`] moves or activates
//! it, whatever the input was: the module turns keys into intents, and
//! another source, such as a gamepad, only has to signal them.
//!
//! There is no focus tree to keep in step with the UI. Items and groups are
//! components on ordinary nodes, read from the node tree when needed; all
//! that is stored is the focused item of each window and what each group
//! remembers.
//!
//! # Model
//!
//! - A node with [`NavItem`]`(true)` can have the focus. Its descendants
//!   are not searched for more items. Themed buttons and sliders and text
//!   fields are items unless disabled; `interactivity`'s `clickable` makes
//!   another node one.
//! - A node with a [`NavGroup`] arranges the items and groups nearest
//!   under it. A window without one is a geometric group. A
//!   [`NavIntent::Move`] goes to the neighbour in the innermost group that
//!   has one that way, so what a group can't answer its parent does.
//! - Moves go by where the members were laid out. Their order in the tree
//!   only decides what is first, and the order of the groups.
//! - A row answers Left and Right, a column Up and Down. A grid answers all
//!   four, but Left and Right stop at the ends of a row. A geometric group
//!   goes to the nearest box that way, level ones first.
//! - Tab goes through the groups in tree order, whatever their
//!   [`NavEntry`], to what each remembers or else its first item.
//! - Each group remembers which of its members last had the focus, and by
//!   default gets it back there; [`NavEntry`] says otherwise.
//! - While a [`NavGroup::modal`] group has items, the focus stays inside
//!   it. When it goes, the focus returns to where it was.
//! - Nothing in a [`NavGroup::inert`] group can have the focus.
//! - An item that is removed, hidden or no longer a `NavItem` passes the
//!   focus to the member that took its place, else the one before it. This
//!   and everything else that depends on layout happens on `LayoutDone`.
//!   An item with an empty box is hidden.
//! - Intents go to the window in `interactivity::KeyboardWindow`, and are
//!   dropped while there is none. The other windows keep their focus for
//!   when they are next used.
//! - The focus shows, as a [`FocusRing`], after an intent, and hides on a
//!   press, or when a character is typed outside a text field. While hidden,
//!   the first intent only shows it, so nothing the user can't see is moved
//!   or activated. Pressing an item focuses it.
//! - Focusing an item scrolls it into view.
//!
//! # What an intent does
//!
//! - [`NavIntent::Move`] to the Left or Right emits [`NavAdjust`] at an item
//!   that listens for it, such as a slider, or at the first listener under
//!   the item. Any other move goes on to the neighbour. With none, it signals
//!   [`MoveUnhandled`].
//! - [`NavIntent::Activate`] emits `interactivity::Clicked` at the item,
//!   and at nothing else. The click has no contact, and the centre of
//!   the item for a position.
//! - [`NavIntent::Back`] and [`NavIntent::Menu`] emit [`NavBack`] and
//!   [`NavMenu`] at the nearest listener from the item up to the window.
//!   With none, `Back` signals [`BackUnhandled`].
//!
//! # From a key to the focus
//!
//! ```text
//! KeyboardInput ─► NavIntent ─► settle ─► target ─► place ─► present
//!                     ▲            ▲
//!   another input ────┘            └──── LayoutDone
//! ```
//!
//! 1. The key becomes a `NavIntent`, unless the text field being edited
//!    keeps it.
//! 2. *Settle*: the window's focus is checked against the tree, and
//!    replaced if its item is gone. Each layout does this too.
//! 3. *Target*: a hidden focus is only shown. Otherwise a move asks the
//!    groups around the item, innermost first, and going into a group picks
//!    the item inside. `Activate`, `Back` and `Menu` act here and move
//!    nothing.
//! 4. *Place*: the item is stored as the window's focus, and every group
//!    around it remembers the way there.
//! 5. *Present*: typing leaves any other field, and, if the focus shows, the
//!    item is scrolled into view, edited if it is a field, and ringed.
//!
//! # Text fields
//!
//! The navigation focus is where the user is; `KeyboardFocus` is where
//! typing goes. They meet only on a text field.
//!
//! A `widgets::Input` that is an item is edited once the focus shows on it: it
//! holds `KeyboardFocus`, and keeps Left, Right, Enter and Space. Up, Down
//! and Tab leave it. `Back` stops the editing and `Activate` resumes it. A
//! field given the keyboard by a press, or by its owner, takes the focus.
//!
//! `KeyboardFocus` on any other node is left alone: that node still gets
//! every key as well as the intent the key stands for.
//!
//! # Quick start
//!
//! ```
//! use animation::AnimationModule;
//! use app::prelude::*;
//! use interactivity::prelude::*;
//! use layout::prelude::*;
//! use navigation::prelude::*;
//! use paint::prelude::*;
//! use scroll::prelude::*;
//! use widgets::prelude::*;
//! use window::prelude::*;
//!
//! let mut app = App::new();
//! app.add_module(LayoutModule)
//!     .add_module(PaintModule)
//!     .add_module(WindowModule)
//!     .add_module(InteractivityModule)
//!     .add_module(AnimationModule)
//!     .add_module(ScrollModule)
//!     .add_module(NavigationModule);
//!
//! let win = app.spawn(app.root(), window());
//! let row = app.spawn_with(
//!     win,
//!     div().style(LayoutStyle::default().row()),
//!     (NavGroup::row(),),
//! );
//! let mut item = || {
//!     let style = LayoutStyle::default().size(px(40.0), px(40.0));
//!     app.spawn_with(row, div().style(style), (NavItem(true),)).id()
//! };
//! let (first, second) = (item(), item());
//! app.tick();
//!
//! // `presentation` keeps this; a test sets it.
//! app.resource_mut::<KeyboardWindow>().0 = Some(win.id());
//! app.signal(NavIntent::Move(NavDirection::Right));
//! app.flush();
//! assert_eq!(app.resource::<NavFocus>().focused(win), Some(first));
//! app.signal(NavIntent::Move(NavDirection::Right));
//! app.flush();
//! assert_eq!(app.resource::<NavFocus>().focused(win), Some(second));
//! ```

mod field;
mod focus;
mod geometric;
mod group;
mod intent;
mod keyboard;
mod module;
mod ring;
mod tree;

pub use focus::{FocusItem, NavFocus};
pub use group::{NavEntry, NavGroup, NavItem};
pub use intent::{
    BackUnhandled, MoveUnhandled, NavAdjust, NavBack, NavDirection, NavIntent, NavMenu,
};
pub use module::NavigationModule;
pub use ring::FocusRing;

pub mod prelude {
    pub use crate::{
        BackUnhandled, FocusItem, FocusRing, MoveUnhandled, NavAdjust, NavBack, NavDirection,
        NavEntry, NavFocus, NavGroup, NavIntent, NavItem, NavMenu, NavigationModule,
    };
}
