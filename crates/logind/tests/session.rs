//! `SessionModule` against the fake bus, standing in for logind.

use app::prelude::*;
use dbus::fake::FakeBus;
use dbus::prelude::*;
use logind::*;

const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_UNIQUE: &str = ":1.9";
const MANAGER_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
const PATH: &str = "/org/freedesktop/login1/session/_31";

#[derive(Default)]
struct Log(Vec<String>);
impl Resource for Log {}

fn log(f: &mut FakeBus) -> Vec<String> {
    std::mem::take(&mut f.app.resource_mut::<Log>().0)
}

fn note(app: &mut App, s: &str) {
    app.resource_mut::<Log>().0.push(s.into());
}

fn fake(id: &str) -> FakeBus {
    let mut f = FakeBus::new();
    f.owners.insert(LOGIND.into(), LOGIND_UNIQUE.into());
    f.app
        .init_resource::<Log>()
        .system(|app, _: &SessionEnded| note(app, "ended"))
        .system(|app, _: &LockRequested| note(app, "lock"))
        .system(|app, _: &UnlockRequested| note(app, "unlock"))
        .system(|app, e: &LockedHintChanged| note(app, &format!("locked {}", e.0)))
        .system(|app, e: &PrepareForSleep| note(app, &format!("sleep {}", e.0)))
        .add_module(SessionModule {
            bus: BusId::Session,
            id: Some(id.into()),
        });
    f.turn();
    f
}

fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}

fn props(uid: u32, kind: &str, state: &str, locked: bool) -> PropMap {
    let user = Value::Struct(vec![
        Value::U32(uid),
        Value::ObjectPath("/org/freedesktop/login1/user/_1000".into()),
    ]);
    [
        ("User".to_string(), user),
        ("Type".to_string(), Value::Str(kind.into())),
        ("State".to_string(), Value::Str(state.into())),
        ("LockedHint".to_string(), Value::Bool(locked)),
    ]
    .into_iter()
    .collect()
}

/// Answer `GetSession` with [`PATH`].
fn get_session(f: &mut FakeBus) {
    let call = f.expect_call("GetSession");
    f.reply(&call, &(ObjectPath::from(PATH),));
    f.turn();
}

/// Answer the check with `props`.
fn check(f: &mut FakeBus, props: PropMap) {
    let call = f.expect_call("GetAll");
    f.reply(&call, &(props,));
    f.turn();
}

fn ours(f: &mut FakeBus) {
    get_session(f);
    check(f, props(uid(), "wayland", "active", false));
}

fn calls(f: &mut FakeBus, member: &str) -> usize {
    f.received()
        .iter()
        .filter(|m| m.member().is_some_and(|n| n.as_str() == member))
        .count()
}

fn from_logind(path: &'static str, iface: &'static str, member: &'static str) -> Message {
    Message::signal(path, iface, member).with_sender(LOGIND_UNIQUE)
}

fn removed(f: &mut FakeBus, path: &'static str) {
    f.send(
        from_logind(MANAGER_PATH, MANAGER, "SessionRemoved")
            .with_body(&("31", ObjectPath::from(path))),
    );
    f.turn();
}

#[test]
fn hints_wait_for_the_check_and_go_to_our_session() {
    let mut f = fake("31");
    f.app.signal(SetLockedHint(true));
    f.app.signal(SetIdleHint(true));
    f.turn();
    get_session(&mut f);
    let get_all = f.expect_call("GetAll");
    assert_eq!(calls(&mut f, "SetLockedHint"), 0, "not checked yet");
    f.reply(&get_all, &(props(uid(), "wayland", "active", false),));
    f.turn();
    assert!(f.app.resource::<Session>().is_ours());
    f.expect_call("SetLockedHint");
    f.expect_call("SetIdleHint");
}

#[test]
fn a_session_not_ours_is_left_alone() {
    let mut f = fake("31");
    f.app.signal(SetLockedHint(true));
    get_session(&mut f);
    check(&mut f, props(uid(), "tty", "active", false));
    assert!(!f.app.resource::<Session>().is_ours());
    assert_eq!(calls(&mut f, "SetLockedHint"), 0);
    removed(&mut f, PATH);
    assert!(log(&mut f).is_empty(), "its end is not ours");
}

#[test]
fn our_session_removed_ends_once() {
    let mut f = fake("31");
    ours(&mut f);
    removed(&mut f, "/org/freedesktop/login1/session/_32");
    assert!(log(&mut f).is_empty(), "another session");
    removed(&mut f, PATH);
    assert_eq!(log(&mut f), ["ended"]);
    f.app.signal(SetLockedHint(true));
    f.turn();
    assert_eq!(calls(&mut f, "SetLockedHint"), 0, "gone");
    removed(&mut f, PATH);
    assert!(log(&mut f).is_empty(), "once");
}

#[test]
fn a_closing_session_is_not_used_but_its_end_is_ours() {
    let mut f = fake("31");
    get_session(&mut f);
    check(&mut f, props(uid(), "wayland", "closing", false));
    assert!(!f.app.resource::<Session>().is_ours());
    removed(&mut f, PATH);
    assert_eq!(log(&mut f), ["ended"]);
}

#[test]
fn removed_while_checking_stays_ended() {
    let mut f = fake("31");
    get_session(&mut f);
    removed(&mut f, PATH);
    assert_eq!(log(&mut f), ["ended"]);
    check(&mut f, props(uid(), "wayland", "active", false));
    assert!(!f.app.resource::<Session>().is_ours());
}

#[test]
fn a_named_session_already_gone_ends_but_no_display_session_does_not() {
    for (id, ends) in [("31", true), ("auto", false)] {
        let mut f = fake(id);
        let call = f.expect_call("GetSession");
        f.error(
            &call,
            "org.freedesktop.login1.NoSuchSession",
            "No session known",
        );
        f.turn();
        assert_eq!(log(&mut f).contains(&"ended".to_string()), ends, "{id}");
    }
}

#[test]
fn the_session_says_lock_unlock_its_hint_and_sleep() {
    let mut f = fake("31");
    get_session(&mut f);
    check(&mut f, props(uid(), "wayland", "active", true));
    assert_eq!(log(&mut f), ["locked true"]);
    assert!(f.app.resource::<Session>().locked());

    f.send(from_logind(PATH, SESSION, "Lock"));
    f.send(from_logind(PATH, SESSION, "Unlock"));
    let mut changed = PropMap::new();
    changed.insert("LockedHint".into(), Value::Bool(false));
    f.send(
        from_logind(PATH, "org.freedesktop.DBus.Properties", "PropertiesChanged").with_body(&(
            SESSION,
            changed,
            Vec::<String>::new(),
        )),
    );
    f.send(from_logind(MANAGER_PATH, MANAGER, "PrepareForSleep").with_body(&(true,)));
    f.turn();
    assert_eq!(
        log(&mut f),
        ["lock", "unlock", "locked false", "sleep true"]
    );
}

#[test]
fn lock_session_and_suspend_go_to_logind() {
    let mut f = fake("31");
    f.app.signal(LockSession);
    f.turn();
    ours(&mut f);
    assert_eq!(calls(&mut f, "Lock"), 0, "no session to lock yet");
    f.app.signal(LockSession);
    f.app.signal(Suspend);
    f.turn();
    let sent: Vec<String> = f
        .received()
        .iter()
        .filter_map(|m| m.member().map(|n| n.as_str().to_owned()))
        .collect();
    assert_eq!(sent, ["Lock", "Suspend"]);
}

const SLEEP: Inhibitor = Inhibitor {
    what: Inhibit::Sleep,
    mode: InhibitMode::Delay,
    why: "Lock the screen before sleep",
};

#[test]
fn an_inhibitor_is_taken_once_and_released() {
    let mut f = fake("31");
    f.app.signal(TakeInhibitor(SLEEP));
    f.app.signal(TakeInhibitor(SLEEP));
    f.turn();
    let call = f.expect_call("Inhibit");
    assert_eq!(
        call.body::<(String, String, String, String)>().unwrap(),
        (
            "sleep".into(),
            "Mechanix".into(),
            SLEEP.why.into(),
            "delay".into()
        )
    );
    assert_eq!(calls(&mut f, "Inhibit"), 0, "once");
    let (pipe, _keep) = std::io::pipe().unwrap();
    f.send_with_fds(
        Message::method_return(call.serial())
            .with_destination(dbus::fake::UNIQUE)
            .with_sender(LOGIND_UNIQUE)
            .with_body(&(UnixFd::new(std::os::fd::OwnedFd::from(pipe)),)),
    );
    f.turn();
    f.app.signal(ReleaseInhibitor(SLEEP));
    f.app.signal(TakeInhibitor(SLEEP));
    f.turn();
    assert_eq!(calls(&mut f, "Inhibit"), 1, "taken again once released");
}

#[test]
fn a_failed_inhibitor_can_be_taken_again() {
    let mut f = fake("31");
    f.app.signal(TakeInhibitor(SLEEP));
    f.turn();
    let call = f.expect_call("Inhibit");
    f.error(&call, "org.freedesktop.DBus.Error.AccessDenied", "no");
    f.turn();
    f.app.signal(TakeInhibitor(SLEEP));
    f.turn();
    assert_eq!(calls(&mut f, "Inhibit"), 1);
}
