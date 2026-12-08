//! Each output's power, through wlr-output-power-management, once
//! [`OutputPowerModule`] is installed.
//!
//! - Each output gets a power control as it appears. The compositor reports
//!   its mode at once and on every change, whoever made it:
//!   [`OutputPower::is_on`], and [`OutputPowerChanged`] whenever an
//!   output's mode differs from what the compositor last said of it.
//! - [`set_output_power`] turns one output on or off. A control the
//!   compositor gave up on (`failed`) is forgotten, its output's mode
//!   unknown, and made again the next time that output's power is set.
//!
//! What a set of outputs being off means (the screen, for a phone) is the
//! app's to decide. Without the global, no output's mode is known and
//! setting does nothing.

use app::prelude::*;

use crate::outputs::{OutputAdded, OutputRemoved, Outputs, OutputsModule};
use crate::{
    Globals, Wayland, WlOutput, ZwlrOutputPowerManagerV1, ZwlrOutputPowerV1,
    ZwlrOutputPowerV1Event, ZwlrOutputPowerV1Mode,
};

/// `output` went on or off, as the compositor reported: its first report
/// too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputPowerChanged {
    pub output: WlOutput,
    pub on: bool,
}
impl Signal for OutputPowerChanged {}

/// The outputs' power controls, and what the compositor last reported.
pub struct OutputPower {
    manager: Option<ZwlrOutputPowerManagerV1>,
    controls: Vec<Control>,
}
impl Resource for OutputPower {}

impl OutputPower {
    /// The compositor offers output power management.
    pub fn is_available(&self) -> bool {
        self.manager.is_some()
    }

    /// Whether `output` is on, as the compositor last reported; `None`
    /// until it has, or with no control for it.
    pub fn is_on(&self, output: WlOutput) -> Option<bool> {
        self.controls
            .iter()
            .find(|c| c.output == output)
            .and_then(|c| c.on)
    }
}

struct Control {
    output: WlOutput,
    power: ZwlrOutputPowerV1,
    /// The output's mode, once the compositor said.
    on: Option<bool>,
}

/// Inserts [`OutputPower`], with a control for every output. Installs
/// after [`WaylandModule`](crate::WaylandModule); brings in
/// [`OutputsModule`].
pub struct OutputPowerModule;

impl Module for OutputPowerModule {
    fn install(self, app: &mut App) {
        if app.has_resource::<OutputPower>() {
            return;
        }
        app.add_module(OutputsModule);
        let manager = {
            let (globals, mut wl) = app.query::<(Res<Globals>, ResMut<Wayland>)>();
            globals.bind_if_offered::<ZwlrOutputPowerManagerV1>(&mut wl, 1)
        };
        app.insert_resource(OutputPower {
            manager,
            controls: Vec::new(),
        });
        let outputs: Vec<WlOutput> = app.resource::<Outputs>().iter().collect();
        for o in outputs {
            add(app, o);
        }
        app.system(|app, e: &OutputAdded| add(app, e.0))
            .system(on_output_removed)
            .system(on_power);
    }
}

/// Turn `output` on (`true`) or off. The change arrives as
/// [`OutputPowerChanged`] once the compositor reports it.
pub fn set_output_power(app: &mut App, output: WlOutput, on: bool) {
    let has_control = {
        let power = app.resource::<OutputPower>();
        if power.manager.is_none() {
            return;
        }
        power.controls.iter().any(|c| c.output == output)
    };
    if !has_control {
        add(app, output);
    }
    let mode = if on {
        ZwlrOutputPowerV1Mode::On
    } else {
        ZwlrOutputPowerV1Mode::Off
    };
    let (power, mut wl) = app.query::<(Res<OutputPower>, ResMut<Wayland>)>();
    if let Some(c) = power.controls.iter().find(|c| c.output == output) {
        c.power.set_mode(&mut wl, mode);
    }
}

fn add(app: &mut App, output: WlOutput) {
    let (mut power, mut wl) = app.query::<(ResMut<OutputPower>, ResMut<Wayland>)>();
    let Some(manager) = power.manager else {
        return;
    };
    let control = manager.get_output_power(&mut wl, output);
    power.controls.push(Control {
        output,
        power: control,
        on: None,
    });
}

fn on_output_removed(app: &mut App, e: &OutputRemoved) {
    let (mut power, mut wl) = app.query::<(ResMut<OutputPower>, ResMut<Wayland>)>();
    if let Some(i) = power.controls.iter().position(|c| c.output == e.0) {
        power.controls.remove(i).power.destroy(&mut wl);
    }
}

fn on_power(app: &mut App, e: &ZwlrOutputPowerV1Event) {
    let changed = {
        let (mut power, mut wl) = app.query::<(ResMut<OutputPower>, ResMut<Wayland>)>();
        match e {
            ZwlrOutputPowerV1Event::Mode { output_power, mode } => {
                let on = *mode == ZwlrOutputPowerV1Mode::On;
                power
                    .controls
                    .iter_mut()
                    .find(|c| c.power == *output_power)
                    .filter(|c| c.on != Some(on))
                    .map(|c| {
                        c.on = Some(on);
                        OutputPowerChanged {
                            output: c.output,
                            on,
                        }
                    })
            }
            ZwlrOutputPowerV1Event::Failed { output_power } => {
                if let Some(i) = power.controls.iter().position(|c| c.power == *output_power) {
                    power.controls.remove(i).power.destroy(&mut wl);
                }
                None
            }
        }
    };
    if let Some(changed) = changed {
        app.signal(changed);
    }
}
