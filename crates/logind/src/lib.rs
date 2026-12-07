//! This process's logind session, on the system bus, once
//! [`SessionModule`] is installed.
//!
//! - The session is `XDG_SESSION_ID`'s, which the session exports to the
//!   user manager; without it, logind's `auto`, the user's display session.
//!   User services run outside the session's scope, so `GetSessionByPID`
//!   would find none.
//! - It is used only once it checks out as this user's Wayland session, not
//!   closing: a stale or wrong id leaves this process without a session
//!   (logged), rather than locking, hinting or answering for someone
//!   else's.
//! - Its end, logind's `SessionRemoved` or no such session to begin with,
//!   arrives once as [`SessionEnded`]. Not for a session never ours, nor
//!   for `auto` finding none.
//! - Its `Lock` and `Unlock` arrive as [`LockRequested`] and
//!   [`UnlockRequested`], its `LockedHint` as [`LockedHintChanged`] (and
//!   [`Session::locked`]), and logind's `PrepareForSleep` as
//!   [`PrepareForSleep`].
//! - [`SetLockedHint`], [`SetIdleHint`] and [`LockSession`] go to the
//!   session once it is known to be ours; the latest hint of each waits
//!   until then. [`Suspend`] asks logind to suspend.
//! - [`TakeInhibitor`] takes an inhibitor and keeps its fd;
//!   [`ReleaseInhibitor`] closes it. One per kind ([`Inhibitor`]) at a
//!   time. A take that fails leaves it released, to be taken again.
//!
//! Everything is best effort: a call that fails is logged, and the app
//! keeps working without logind.

use std::os::fd::OwnedFd;

use app::prelude::*;
use dbus::prelude::*;

const LOGIND: &str = "org.freedesktop.login1";
const MANAGER_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
const NO_SUCH_SESSION: &str = "org.freedesktop.login1.NoSuchSession";

/// The session is gone. Raised once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionEnded;
impl Signal for SessionEnded {}

/// logind asked the session to lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockRequested;
impl Signal for LockRequested {}

/// logind asked the session to unlock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnlockRequested;
impl Signal for UnlockRequested {}

/// The session's `LockedHint` changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockedHintChanged(pub bool);
impl Signal for LockedHintChanged {}

/// The system is about to sleep (`true`) or has woken (`false`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrepareForSleep(pub bool);
impl Signal for PrepareForSleep {}

/// Set the session's `LockedHint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetLockedHint(pub bool);
impl Signal for SetLockedHint {}

/// Set the session's `IdleHint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetIdleHint(pub bool);
impl Signal for SetIdleHint {}

/// Ask logind to lock the session (`Session.Lock`): its lock screen
/// answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockSession;
impl Signal for LockSession {}

/// Ask logind to suspend the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Suspend;
impl Signal for Suspend {}

/// Take an inhibitor, unless one of its kind is held or asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakeInhibitor(pub Inhibitor);
impl Signal for TakeInhibitor {}

/// Release the inhibitor of this one's kind. One still asked for is
/// dropped as its reply comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseInhibitor(pub Inhibitor);
impl Signal for ReleaseInhibitor {}

/// An inhibitor: what it inhibits, how, and why, as logind's `Inhibit`
/// takes them. Its kind is `what` and `mode`: one of each at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inhibitor {
    pub what: Inhibit,
    pub mode: InhibitMode,
    pub why: &'static str,
}

impl Inhibitor {
    fn same_kind(&self, other: &Inhibitor) -> bool {
        self.what == other.what && self.mode == other.mode
    }
}

/// What an inhibitor holds off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inhibit {
    Shutdown,
    Sleep,
    Idle,
    HandlePowerKey,
    HandleSuspendKey,
    HandleHibernateKey,
    HandleLidSwitch,
    HandleRebootKey,
}

impl Inhibit {
    /// As logind names it.
    fn as_str(self) -> &'static str {
        match self {
            Inhibit::Shutdown => "shutdown",
            Inhibit::Sleep => "sleep",
            Inhibit::Idle => "idle",
            Inhibit::HandlePowerKey => "handle-power-key",
            Inhibit::HandleSuspendKey => "handle-suspend-key",
            Inhibit::HandleHibernateKey => "handle-hibernate-key",
            Inhibit::HandleLidSwitch => "handle-lid-switch",
            Inhibit::HandleRebootKey => "handle-reboot-key",
        }
    }
}

/// How an inhibitor holds it off: for good, or only until the app is
/// ready (logind waits for its release, up to its delay limit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InhibitMode {
    Block,
    Delay,
}

impl InhibitMode {
    /// As logind names it.
    fn as_str(self) -> &'static str {
        match self {
            InhibitMode::Block => "block",
            InhibitMode::Delay => "delay",
        }
    }
}

/// Who an inhibitor is from, as logind lists it.
const WHO: &str = "Mechanix";

#[derive(Debug)]
enum Hold {
    /// Asked for; the reply is in flight.
    Asking,
    /// Kept for its fd: dropping it releases the inhibitor.
    Held { _fd: OwnedFd },
}

/// A call in flight, by what its reply is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    GetSession,
    /// The session's properties, for [`check`].
    Check,
    Inhibit(Inhibitor),
    Hint,
}

/// What the session is to this process, by its properties (see [`check`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Standing {
    /// Not known yet: `GetSession` or its check is in flight.
    Asking,
    /// This user's Wayland session, followed through `signals` (`Lock`,
    /// `Unlock`) and `properties` (`LockedHint`).
    Ours {
        signals: MatchId,
        properties: MatchId,
    },
    /// Ours, but closing: left alone, though its end is still ours.
    Closing,
    /// Not this user's Wayland session, for the reason given: left alone,
    /// its end too.
    Foreign(String),
    /// Ended.
    Gone,
}

/// The session as logind last said.
pub struct Session {
    bus: BusId,
    /// What `GetSession` was asked for: `XDG_SESSION_ID`, or `auto`.
    id: String,
    /// The session's object path, once `GetSession` answered.
    path: Option<ObjectPath>,
    standing: Standing,
    sleep_match: MatchId,
    removed_match: MatchId,
    locked: bool,
    /// The hints asked for before the session was known.
    queued_locked: Option<bool>,
    queued_idle: Option<bool>,
    inhibitors: Vec<(Inhibitor, Hold)>,
    calls: Vec<(CallId, Pending)>,
}
impl Resource for Session {}

impl Session {
    /// The session checked out as ours, and has not ended.
    pub fn is_ours(&self) -> bool {
        matches!(self.standing, Standing::Ours { .. })
    }

    /// Its `LockedHint`, as logind last said.
    pub fn locked(&self) -> bool {
        self.locked
    }
}

/// Inserts [`Session`]. Installs after `RingModule` and a `DBusModule`
/// with `bus`.
pub struct SessionModule {
    /// logind's bus: the system bus, but for tests.
    pub bus: BusId,
    /// The session to ask for; `None` is `XDG_SESSION_ID`, else `auto`.
    pub id: Option<String>,
}

impl Default for SessionModule {
    fn default() -> Self {
        SessionModule {
            bus: BusId::System,
            id: None,
        }
    }
}

impl Module for SessionModule {
    fn install(self, app: &mut App) {
        if app.has_resource::<Session>() {
            return;
        }
        let id = self.id.unwrap_or_else(|| {
            let id = std::env::var("XDG_SESSION_ID")
                .ok()
                .filter(|id| !id.is_empty());
            if id.is_none() {
                eprintln!("[logind] XDG_SESSION_ID is not set: using logind's display session");
            }
            id.unwrap_or_else(|| "auto".into())
        });
        let (get, sleep_match, removed_match) = {
            let mut dbus = app.resource_mut::<DBus>();
            let Some(mut bus) = dbus.bus(self.bus) else {
                panic!("logind: {:?} was not requested from DBusModule", self.bus);
            };
            let manager = || {
                MatchRule::signal()
                    .sender(LOGIND)
                    .path(MANAGER_PATH)
                    .interface(MANAGER)
            };
            // The matches first, so no removal goes unseen once the path is
            // known.
            let sleep_match = bus.add_match(manager().member("PrepareForSleep"));
            let removed_match = bus.add_match(manager().member("SessionRemoved"));
            let get = bus
                .object(LOGIND, MANAGER_PATH)
                .call(MANAGER, "GetSession", &(id.as_str(),));
            (get, sleep_match, removed_match)
        };
        app.insert_resource(Session {
            bus: self.bus,
            id,
            path: None,
            standing: Standing::Asking,
            sleep_match,
            removed_match,
            locked: false,
            queued_locked: None,
            queued_idle: None,
            inhibitors: Vec::new(),
            calls: vec![(get, Pending::GetSession)],
        });
        app.system(on_reply)
            .system(on_signal)
            .system(on_disconnect)
            .system(|app, e: &SetLockedHint| hint(app, "SetLockedHint", e.0))
            .system(|app, e: &SetIdleHint| hint(app, "SetIdleHint", e.0))
            .system(|app, e: &TakeInhibitor| take_inhibitor(app, e.0))
            .system(|app, e: &ReleaseInhibitor| release_inhibitor(app, e.0))
            .system(|app, _: &LockSession| {
                let Some((bus, path)) = ours(app) else {
                    eprintln!("[logind] no session to lock");
                    return;
                };
                let call = MethodCall::new(LOGIND, path, SESSION, "Lock");
                if let Some(mut bus) = app.resource_mut::<DBus>().bus(bus) {
                    bus.send_no_reply(call);
                }
            })
            .system(|app, _: &Suspend| {
                let bus = app.resource::<Session>().bus;
                let call =
                    MethodCall::new(LOGIND, MANAGER_PATH, MANAGER, "Suspend").body(&(false,));
                if let Some(mut bus) = app.resource_mut::<DBus>().bus(bus) {
                    bus.send_no_reply(call);
                }
            });
    }
}

fn take_inhibitor(app: &mut App, inhibitor: Inhibitor) {
    let bus = {
        let mut session = app.resource_mut::<Session>();
        if session
            .inhibitors
            .iter()
            .any(|(i, _)| i.same_kind(&inhibitor))
        {
            return;
        }
        session.inhibitors.push((inhibitor, Hold::Asking));
        session.bus
    };
    let call = app.resource_mut::<DBus>().bus(bus).map(|bus| {
        bus.object(LOGIND, MANAGER_PATH).call(
            MANAGER,
            "Inhibit",
            &(
                inhibitor.what.as_str(),
                WHO,
                inhibitor.why,
                inhibitor.mode.as_str(),
            ),
        )
    });
    if let Some(call) = call {
        app.resource_mut::<Session>()
            .calls
            .push((call, Pending::Inhibit(inhibitor)));
    }
}

/// Closing its fd releases it.
fn release_inhibitor(app: &mut App, inhibitor: Inhibitor) {
    app.resource_mut::<Session>()
        .inhibitors
        .retain(|(i, _)| !i.same_kind(&inhibitor));
}

/// The bus and the session's path, once it is ours.
fn ours(app: &App) -> Option<(BusId, ObjectPath)> {
    let session = app.resource::<Session>();
    session
        .path
        .clone()
        .filter(|_| session.is_ours())
        .map(|p| (session.bus, p))
}

/// Whether the session's properties (`GetAll`) make it `uid`'s Wayland
/// session, not closing; if not, what it is instead.
fn check(props: &PropMap, uid: u32) -> Result<(), Standing> {
    let foreign = Standing::Foreign;
    match props.get_as::<(u32, ObjectPath)>("User") {
        Some(Ok((user, _))) if user == uid => {}
        Some(Ok((user, _))) => return Err(foreign(format!("it is user {user}'s"))),
        _ => return Err(foreign("its user is unknown".into())),
    }
    match props.get_as::<String>("Type") {
        Some(Ok(kind)) if kind == "wayland" => {}
        Some(Ok(kind)) => return Err(foreign(format!("it is a {kind} session, not wayland"))),
        _ => return Err(foreign("its type is unknown".into())),
    }
    match props.get_as::<String>("State") {
        Some(Ok(state)) if state == "closing" => Err(Standing::Closing),
        Some(Ok(_)) => Ok(()),
        _ => Err(foreign("its state is unknown".into())),
    }
}

/// This process's (real) uid: whose session is ours.
fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}

/// The session is gone. Not for a session never ours, nor twice.
fn ended(app: &mut App) {
    let was = {
        let mut session = app.resource_mut::<Session>();
        if matches!(session.standing, Standing::Foreign(_) | Standing::Gone) {
            return;
        }
        std::mem::replace(&mut session.standing, Standing::Gone)
    };
    eprintln!("[logind] the session is gone");
    if let Standing::Ours {
        signals,
        properties,
    } = was
    {
        let bus = app.resource::<Session>().bus;
        if let Some(mut bus) = app.resource_mut::<DBus>().bus(bus) {
            bus.remove_match(signals);
            bus.remove_match(properties);
        }
    }
    app.signal(SessionEnded);
}

/// Set a hint, `member` being its setter, once the session is ours; the
/// latest waits until then.
fn hint(app: &mut App, member: &'static str, on: bool) {
    let Some((bus, path)) = ours(app) else {
        let mut session = app.resource_mut::<Session>();
        match member {
            "SetLockedHint" => session.queued_locked = Some(on),
            _ => session.queued_idle = Some(on),
        }
        return;
    };
    let call = app
        .resource_mut::<DBus>()
        .bus(bus)
        .map(|bus| bus.object(LOGIND, path).call(SESSION, member, &(on,)));
    if let Some(call) = call {
        app.resource_mut::<Session>()
            .calls
            .push((call, Pending::Hint));
    }
}

/// The session's `LockedHint` is `locked`: say so if that changed.
fn set_locked(app: &mut App, locked: bool) {
    if std::mem::replace(&mut app.resource_mut::<Session>().locked, locked) != locked {
        app.signal(LockedHintChanged(locked));
    }
}

fn on_reply(app: &mut App, e: &MethodReply) {
    let pending = {
        let mut session = app.resource_mut::<Session>();
        let Some(i) = session.calls.iter().position(|(c, _)| *c == e.call) else {
            return;
        };
        session.calls.swap_remove(i).1
    };
    let msg = match &e.result {
        Ok(msg) => msg,
        Err(error) => {
            eprintln!("[logind] {pending:?} failed: {error:?}");
            match pending {
                // Taken again by the next `TakeInhibitor`.
                Pending::Inhibit(i) => release_inhibitor(app, i),
                // The session named is gone already. (`auto` finding none
                // is no session to end.)
                Pending::GetSession
                    if error.is(NO_SUCH_SESSION) && app.resource::<Session>().id != "auto" =>
                {
                    ended(app)
                }
                _ => {}
            }
            return;
        }
    };
    match pending {
        Pending::GetSession => {
            let Ok((path,)) = msg.body::<(ObjectPath,)>() else {
                eprintln!("[logind] GetSession: unexpected reply");
                return;
            };
            let bus = app.resource::<Session>().bus;
            let call = app
                .resource_mut::<DBus>()
                .bus(bus)
                .map(|bus| bus.object(LOGIND, path.clone()).get_all(SESSION));
            let mut session = app.resource_mut::<Session>();
            session.path = Some(path);
            if let Some(call) = call {
                session.calls.push((call, Pending::Check));
            }
        }
        Pending::Check => {
            let Ok((props,)) = msg.body::<(PropMap,)>() else {
                eprintln!("[logind] the session's properties: unexpected reply");
                return;
            };
            let locked = props.get_as::<bool>("LockedHint").and_then(Result::ok);
            on_check(app, check(&props, uid()), locked);
        }
        Pending::Inhibit(inhibitor) => {
            let fd = match msg.body::<(UnixFd,)>().map(|(fd,)| fd.try_clone_owned()) {
                Ok(Ok(fd)) => Some(fd),
                Ok(Err(error)) => {
                    let what = inhibitor.what.as_str();
                    eprintln!("[logind] the {what} inhibitor: {error}");
                    None
                }
                Err(_) => {
                    let what = inhibitor.what.as_str();
                    eprintln!("[logind] the {what} inhibitor: unexpected reply");
                    None
                }
            };
            let mut session = app.resource_mut::<Session>();
            let entry = session
                .inhibitors
                .iter()
                .position(|(i, h)| i.same_kind(&inhibitor) && matches!(h, Hold::Asking));
            match (entry, fd) {
                (Some(i), Some(fd)) => session.inhibitors[i].1 = Hold::Held { _fd: fd },
                (Some(i), None) => {
                    session.inhibitors.remove(i);
                }
                // Released while the call was out: the fd drops here.
                (None, _) => {}
            }
        }
        Pending::Hint => {}
    }
}

/// The session's check came back: [`check`]'s answer, and its
/// `LockedHint`.
fn on_check(app: &mut App, checked: Result<(), Standing>, locked: Option<bool>) {
    let (bus, path) = {
        let session = app.resource::<Session>();
        // Ended while the check was out.
        if session.standing == Standing::Gone {
            return;
        }
        let Some(path) = session.path.clone() else {
            return;
        };
        (session.bus, path)
    };
    let standing = match checked {
        Ok(()) => {
            let mut dbus = app.resource_mut::<DBus>();
            let Some(mut bus) = dbus.bus(bus) else {
                return;
            };
            let signals = bus.add_match(
                MatchRule::signal()
                    .sender(LOGIND)
                    .path(path.clone())
                    .interface(SESSION),
            );
            let properties = bus.watch_properties(LOGIND, path, SESSION);
            Standing::Ours {
                signals,
                properties,
            }
        }
        Err(standing) => {
            match &standing {
                Standing::Closing => eprintln!("[logind] {path} is closing: not using it"),
                Standing::Foreign(why) => eprintln!("[logind] not using {path}: {why}"),
                _ => {}
            }
            standing
        }
    };
    let ours = matches!(standing, Standing::Ours { .. });
    let (queued_locked, queued_idle) = {
        let mut session = app.resource_mut::<Session>();
        session.standing = standing;
        if ours {
            (session.queued_locked.take(), session.queued_idle.take())
        } else {
            (None, None)
        }
    };
    if !ours {
        return;
    }
    if let Some(locked) = locked {
        set_locked(app, locked);
    }
    if let Some(on) = queued_locked {
        hint(app, "SetLockedHint", on);
    }
    if let Some(on) = queued_idle {
        hint(app, "SetIdleHint", on);
    }
}

fn on_signal(app: &mut App, e: &SignalReceived) {
    let (ours, sleep_match, removed_match) = {
        let session = app.resource::<Session>();
        if e.bus != session.bus {
            return;
        }
        let ours = match session.standing {
            Standing::Ours {
                signals,
                properties,
            } => Some((signals, properties)),
            _ => None,
        };
        (ours, session.sleep_match, session.removed_match)
    };
    if e.matches.contains(&removed_match) {
        let mine = e
            .msg
            .body::<(String, ObjectPath)>()
            .is_ok_and(|(_, path)| app.resource::<Session>().path.as_ref() == Some(&path));
        if mine {
            ended(app);
        }
        return;
    }
    if e.matches.contains(&sleep_match) {
        if let Ok((start,)) = e.msg.body::<(bool,)>() {
            app.signal(PrepareForSleep(start));
        }
        return;
    }
    let Some((signals, properties)) = ours else {
        return;
    };
    if e.matches.contains(&properties) {
        if let Ok((_, changed, _)) = PropertiesChanged::parse(&e.msg)
            && let Some(Ok(locked)) = changed.get_as::<bool>("LockedHint")
        {
            set_locked(app, locked);
        }
        return;
    }
    if e.matches.contains(&signals) {
        match e.msg.member().map(MemberName::as_str) {
            Some("Lock") => app.signal(LockRequested),
            Some("Unlock") => app.signal(UnlockRequested),
            _ => {}
        }
    }
}

fn on_disconnect(app: &mut App, e: &BusDisconnected) {
    let mut session = app.resource_mut::<Session>();
    if e.bus == session.bus {
        session.calls.clear();
        session.inhibitors.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(uid: u32, kind: &str, state: &str) -> PropMap {
        let user = Value::Struct(vec![
            Value::U32(uid),
            Value::ObjectPath("/org/freedesktop/login1/user/_1000".into()),
        ]);
        [
            ("User".to_string(), user),
            ("Type".to_string(), Value::Str(kind.into())),
            ("State".to_string(), Value::Str(state.into())),
        ]
        .into_iter()
        .collect()
    }

    #[test]
    fn only_this_users_open_wayland_session_is_ours() {
        let to_1000 = |uid, kind, state| check(&props(uid, kind, state), 1000);
        assert_eq!(to_1000(1000, "wayland", "active"), Ok(()));
        assert_eq!(to_1000(1000, "wayland", "online"), Ok(()));
        assert_eq!(to_1000(1000, "wayland", "closing"), Err(Standing::Closing));
        let foreign = |s| matches!(s, Err(Standing::Foreign(_)));
        assert!(foreign(to_1000(1001, "wayland", "active")));
        assert!(foreign(to_1000(1000, "tty", "active")));
        assert!(foreign(check(&PropMap::new(), 1000)));
    }
}
