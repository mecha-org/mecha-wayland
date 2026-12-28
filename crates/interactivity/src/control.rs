//! What makes a node a control, rather than something that hears a tap.

use app::{Component, Context, NodeId, Spawner, Widget};

use crate::events::Clicked;

/// A node with `NavItem(true)` can have the navigation focus. Not the same
/// as [`Focusable`](crate::Focusable), which is about where typing goes.
///
/// It is here, and not in `navigation`, so the widgets that `navigation`
/// builds on can set it. A widget that sets it does so as it is built, after
/// the components given to `spawn_with`: write it after the spawn to
/// override one.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NavItem(pub bool);
impl Component for NavItem {}

/// Making a node a control while building.
pub trait SpawnerClickableExt<W: Widget> {
    /// Make `target` a control: `handler` runs on a tap, and `target` can
    /// have the navigation focus and be activated from there. A bare
    /// `on::<Clicked>` only hears taps, as a backdrop does.
    fn clickable(
        &mut self,
        target: impl Into<NodeId>,
        handler: impl FnMut(&mut Context<'_, W>, &Clicked) + 'static,
    ) -> &mut Self;
}

impl<W: Widget> SpawnerClickableExt<W> for Spawner<'_, W> {
    fn clickable(
        &mut self,
        target: impl Into<NodeId>,
        handler: impl FnMut(&mut Context<'_, W>, &Clicked) + 'static,
    ) -> &mut Self {
        let target = target.into();
        if let Some(mut item) = self.component_mut::<NavItem>(target) {
            *item = NavItem(true);
        }
        self.on::<Clicked>(target, handler)
    }
}
