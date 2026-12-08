//! `OutputPowerModule` against the fake compositor.

use app::prelude::*;
use wayland::fake::Fake;
use wayland::prelude::*;

/// One output, then the power manager: registry names 1 and 2.
const GLOBALS: &[(&str, u32)] = &[("wl_output", 4), ("zwlr_output_power_manager_v1", 1)];
const REGISTRY: u32 = 2;

mod op {
    pub const REGISTRY_BIND: u16 = 0;
    pub const MANAGER_GET_OUTPUT_POWER: u16 = 0;
    pub const POWER_SET_MODE: u16 = 0;
}
mod ev {
    pub const OUTPUT_DONE: u16 = 2;
    pub const POWER_MODE: u16 = 0;
    pub const POWER_FAILED: u16 = 1;
}
const OFF: u32 = 0;
const ON: u32 = 1;

#[derive(Default)]
struct Log(Vec<bool>);
impl Resource for Log {}

/// The fake with `OutputPowerModule` installed and the output announced:
/// the manager's id, and the output's power control's.
fn fake() -> (Fake, u32, u32) {
    let mut f = Fake::new(GLOBALS, |m| m);
    f.app
        .init_resource::<Log>()
        .system(|app, e: &OutputPowerChanged| app.resource_mut::<Log>().0.push(e.on))
        .add_module(OutputPowerModule);
    f.turn();
    let output = bound_id(&mut f);
    let manager = bound_id(&mut f);
    f.send(output, ev::OUTPUT_DONE, |_| {});
    f.turn();
    let control = new_control(&mut f, manager);
    (f, manager, control)
}

/// The id of the next `wl_registry.bind`.
fn bound_id(f: &mut Fake) -> u32 {
    let bind = f.expect(REGISTRY, op::REGISTRY_BIND);
    let mut r = bind.reader();
    r.uint();
    r.string();
    r.uint();
    r.object().unwrap().0
}

/// The id of the next power control made.
fn new_control(f: &mut Fake, manager: u32) -> u32 {
    let get = f.expect(manager, op::MANAGER_GET_OUTPUT_POWER);
    // A new_id is an object id on the wire.
    get.reader().object().unwrap().0
}

fn report(f: &mut Fake, control: u32, mode: u32) {
    f.send(control, ev::POWER_MODE, |w| w.uint(mode));
    f.turn();
}

fn log(f: &mut Fake) -> Vec<bool> {
    std::mem::take(&mut f.app.resource_mut::<Log>().0)
}

fn the_output(f: &Fake) -> WlOutput {
    f.app.resource::<Outputs>().iter().next().unwrap()
}

#[test]
fn each_report_that_changes_the_mode_is_said() {
    let (mut f, _, control) = fake();
    report(&mut f, control, ON);
    assert_eq!(log(&mut f), [true], "the first report");
    report(&mut f, control, ON);
    assert!(log(&mut f).is_empty(), "on already");
    report(&mut f, control, OFF);
    assert_eq!(log(&mut f), [false]);
    let output = the_output(&f);
    assert_eq!(f.app.resource::<OutputPower>().is_on(output), Some(false));
}

#[test]
fn setting_an_outputs_power_sets_its_control() {
    let (mut f, _, control) = fake();
    let output = the_output(&f);
    set_output_power(&mut f.app, output, false);
    f.turn();
    let set = f.expect(control, op::POWER_SET_MODE);
    assert_eq!(set.reader().uint(), Some(OFF));
}

#[test]
fn a_failed_control_is_made_again_when_next_set() {
    let (mut f, manager, control) = fake();
    let output = the_output(&f);
    report(&mut f, control, OFF);
    f.send(control, ev::POWER_FAILED, |_| {});
    f.turn();
    assert_eq!(f.app.resource::<OutputPower>().is_on(output), None);
    set_output_power(&mut f.app, output, true);
    f.turn();
    let again = new_control(&mut f, manager);
    let set = f.expect(again, op::POWER_SET_MODE);
    assert_eq!(set.reader().uint(), Some(ON));
}
