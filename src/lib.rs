//! The `mecha-wayland` facade: one crate to depend on, one prelude to import.
//! Each member crate's prelude is folded into [`prelude`] as it is rewritten
//! against the new `app` core.

/// The path `#[derive(Resource)]` writes for a crate that depends only on
/// the facade.
#[doc(hidden)]
pub use app as __app;
pub use config;
pub use dbus;
/// Not in [`prelude`]: its signals' names are logind's, and plain.
pub use logind;

pub mod prelude {
    pub use app::prelude::*;
    pub use config::prelude::*;
    pub use dbus::prelude::*;
    pub use geometry::prelude::*;
    pub use ring::prelude::*;
    pub use toplevels::prelude::*;
    pub use wayland::prelude::*;
}
