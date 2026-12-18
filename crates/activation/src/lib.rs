#![forbid(unsafe_code)]
//! `xdg_activation_v1`: tokens that let a window we start take focus.
//!
//! A launcher asks for a token before starting an app and hands it to the
//! app (`XDG_ACTIVATION_TOKEN`, or D-Bus activation's platform data). The
//! app passes it back to the compositor with its first window, which may
//! then be focused.
//!
//! [`ActivationModule`] binds the global, when offered, into an
//! [`Activation`] resource. Install after `WaylandModule`.
//! [`request_activation_token`] asks for a token, and every request gets
//! exactly one [`ActivationToken`] back: the token, or `None` when the
//! compositor offers no tokens or hasn't answered within [`TOKEN_WAIT`].

use std::time::Duration;

use app::prelude::*;
use ring::{IoEvent, Ring, Token};
use wayland::prelude::*;

pub mod prelude {
    pub use crate::{
        Activation, ActivationModule, ActivationToken, TokenRequest, request_activation_token,
    };
}

/// How long a request waits for the compositor before it is answered
/// without a token. Only with a [`Ring`]; without one, the compositor's
/// answer is waited for.
pub const TOKEN_WAIT: Duration = Duration::from_millis(500);

/// A token asked for with [`request_activation_token`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct TokenRequest(u64);

/// The answer to a [`TokenRequest`]: the token, or `None` when there is
/// none to have (see the module docs).
#[derive(Clone, Debug)]
pub struct ActivationToken {
    pub request: TokenRequest,
    pub token: Option<String>,
}
impl Signal for ActivationToken {}

/// A token object not yet `done`.
struct Pending {
    object: XdgActivationTokenV1,
    /// `None` once answered without it: its `done` is only cleaned up.
    request: Option<TokenRequest>,
    timeout: Option<Token>,
}

/// The `xdg_activation_v1` global, when offered, and the requests in
/// flight. Without [`ActivationModule`], the first request inserts one
/// with no global, so every answer is `None`.
#[derive(Default)]
pub struct Activation {
    global: Option<XdgActivationV1>,
    pending: Vec<Pending>,
    /// The last [`TokenRequest`] handed out.
    last: u64,
}
impl Resource for Activation {}

impl Activation {
    /// Whether the compositor offers `xdg_activation_v1`.
    pub fn available(&self) -> bool {
        self.global.is_some()
    }
}

/// Binds `xdg_activation_v1` if the compositor advertises it.
pub struct ActivationModule;

impl Module for ActivationModule {
    fn install(self, app: &mut App) {
        if app.has_resource::<Activation>() {
            return;
        }
        let global: Option<XdgActivationV1> = {
            let (globals, mut wl) = app.query::<(Res<Globals>, ResMut<Wayland>)>();
            globals.bind_if_offered(&mut wl, 1)
        };
        app.insert_resource(Activation {
            global,
            ..Activation::default()
        });
        app.system(on_done).system(on_timeout);
    }
}

/// Ask for a token for starting the app `app_id`. Its answer arrives as
/// one [`ActivationToken`] for the returned request, never at once: a
/// caller files the request before it can come.
///
/// When [`LastInput`] has a live triggering `(seat, serial, surface)`,
/// `set_serial` and `set_surface` are sent before `commit` so compositors
/// can validate the request.
pub fn request_activation_token(app: &mut App, app_id: &str) -> TokenRequest {
    if !app.has_resource::<Activation>() {
        app.init_resource::<Activation>();
    }
    let (request, global) = {
        let mut activation = app.resource_mut::<Activation>();
        activation.last += 1;
        (TokenRequest(activation.last), activation.global)
    };
    let global = global.filter(|_| app.has_resource::<Wayland>());
    let Some(global) = global else {
        app.signal(ActivationToken {
            request,
            token: None,
        });
        return request;
    };
    let input = app
        .has_resource::<LastInput>()
        .then(|| {
            let (last, wl) = app.query::<(Res<LastInput>, Res<Wayland>)>();
            last.get(wl)
        })
        .flatten();
    let object = {
        let mut wl = app.resource_mut::<Wayland>();
        let object = global.get_activation_token(&mut wl);
        if let Some((seat, serial, surface)) = input {
            object.set_serial(&mut wl, serial, seat);
            object.set_surface(&mut wl, surface);
        }
        object.set_app_id(&mut wl, app_id);
        object.commit(&mut wl);
        object
    };
    let timeout = app
        .has_resource::<Ring>()
        .then(|| app.resource_mut::<Ring>().timeout(TOKEN_WAIT));
    app.resource_mut::<Activation>().pending.push(Pending {
        object,
        request: Some(request),
        timeout,
    });
    request
}

/// A token is ready: its object is done with, and the answer goes out
/// unless the wait already ran out.
fn on_done(app: &mut App, e: &XdgActivationTokenV1Event) {
    let XdgActivationTokenV1Event::Done {
        activation_token,
        token,
    } = e;
    let pending = {
        let mut activation = app.resource_mut::<Activation>();
        let Some(at) = activation
            .pending
            .iter()
            .position(|p| p.object == *activation_token)
        else {
            return;
        };
        activation.pending.swap_remove(at)
    };
    activation_token.destroy(&mut app.resource_mut::<Wayland>());
    if let Some(timeout) = pending.timeout {
        app.resource_mut::<Ring>().abandon(timeout);
    }
    if let Some(request) = pending.request {
        app.signal(ActivationToken {
            request,
            token: Some(token.clone()).filter(|t| !t.is_empty()),
        });
    }
}

/// The compositor is late: the request is answered without a token.
fn on_timeout(app: &mut App, e: &IoEvent) {
    let request = {
        let mut activation = app.resource_mut::<Activation>();
        let Some(pending) = activation
            .pending
            .iter_mut()
            .find(|p| p.timeout == Some(e.token))
        else {
            return;
        };
        pending.timeout = None;
        pending.request.take()
    };
    let _ = app.resource_mut::<Ring>().finish(e.token);
    if let Some(request) = request {
        app.signal(ActivationToken {
            request,
            token: None,
        });
    }
}
