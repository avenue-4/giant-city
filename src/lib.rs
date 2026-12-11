//! Giant City: cities larger than the original's 256x256 cells, and the converter that merges a block of a region's
//! cities into one giant city.
//!
//! * With the setting `large_city_tiles` on, the mod raises the game's limits to a city side of
//!   [`MAX_CITY_SIDE`] cells ([`MAX_REGION_UNITS`](region::MAX_REGION_UNITS) region units); off, the original
//!   limits hold.
//! * The converter ([`convert`], [`region`]) runs as a long job ([`job`]), started from the command line ([`cli`])
//!   or the region view's Mega City button ([`mega_city`]).
//! * A converted city carries what it had built as a plan ([`convert::compat::BUILD_PLAN`]); the first time the
//!   game opens it, the mod builds the plan again with the game's own tools ([`replay`]) and drops it.

use std::sync::atomic::{AtomicBool, Ordering};

use avenue_mod_api::{
    CliCommandEvent, Command, ConfirmAnsweredEvent, Holder, Hook, Hooks, JobDoneEvent, JobHost, JobKind,
    RegionButtonEvent, Registrar, Rule, RuleCommand, RuleKind, SettingKind, SettingSpec, SettingValue, SimHost,
    SimView,
};

use crate::convert::build_plan::BuildPlan;
use crate::convert::compat::BUILD_PLAN;
use crate::mega_city::MegaCity;

pub mod cli;
pub mod convert;
pub mod job;
pub mod mega_city;
pub mod region;
pub mod replay;

#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod tests;

/// The setting that allows cities beyond the original sizes.
pub const LARGE_CITY_TILES: &str = "large_city_tiles";

/// The widest city side the mod allows, in cells.
#[allow(clippy::cast_sign_loss)]
pub const MAX_CITY_SIDE: u32 = region::MAX_REGION_UNITS as u32 * 64;

/// The mod.
#[derive(Debug, Default)]
pub struct GiantCity {
    /// The open city's plan was looked at; reset when the city closes.
    replayed: AtomicBool,
    mega_city: MegaCity,
}

/// Whether the setting allows cities beyond the original sizes (on unless the player turned it off).
fn large_cities(view: &dyn SimView) -> bool {
    !matches!(view.setting(LARGE_CITY_TILES), Some(SettingValue::Bool(false)))
}

/// Raises the game's city limits, or gives the original ones back.
fn apply_rules(host: &mut dyn SimHost) {
    let max_units = MAX_CITY_SIDE / 64;
    let commands = if large_cities(host) {
        [RuleCommand::Set(Rule::MaxCitySide(MAX_CITY_SIDE)), RuleCommand::Set(Rule::MaxRegionUnits(max_units))]
    } else {
        [RuleCommand::Reset(RuleKind::MaxCitySide), RuleCommand::Reset(RuleKind::MaxRegionUnits)]
    };
    for command in commands {
        host.command(Command::Rules(command));
    }
}

impl GiantCity {
    /// Builds the open city's plan once, then drops it from the city.
    fn replay_plan(&self, host: &mut dyn SimHost) {
        if self.replayed.swap(true, Ordering::Relaxed) {
            return;
        }
        let Some(bytes) = BUILD_PLAN.get(host, Holder::City) else { return };
        let Some(plan) = BuildPlan::decode(&bytes) else {
            host.log("giant_city: the city's build plan is damaged; it is dropped");
            BUILD_PLAN.clear(host, Holder::City);
            return;
        };
        let replay = replay::replay_commands(&plan);
        for command in replay.commands {
            host.command(command);
        }
        BUILD_PLAN.clear(host, Holder::City);
        let s = replay.skipped;
        host.log(&format!(
            "giant_city: built the plan of {:?}: {} network drags, {} lots, {} zone areas ({} drags, {} lots and {} \
             zone areas left out)",
            plan.name, replay.networks, replay.lots, replay.zones, s.networks, s.lots, s.zones
        ));
    }
}

impl Hooks for GiantCity {
    fn register(&self, r: &mut dyn Registrar) {
        for hook in [
            Hook::Enabled,
            Hook::SettingsChanged,
            Hook::CityOpened,
            Hook::CityReady,
            Hook::CityClosed,
            Hook::RegionOpened,
            Hook::RegionButtonPressed,
            Hook::ConfirmAnswered,
            Hook::CliCommand,
            Hook::JobDone,
        ] {
            r.subscribe(hook);
        }
        r.setting(SettingSpec {
            key: LARGE_CITY_TILES,
            label: "Allow cities beyond 256x256 cells",
            kind: SettingKind::Bool { default: true },
        });
        BUILD_PLAN.register(r);
        r.job_kind(job::CONVERT);
    }

    fn enabled(&self, host: &mut dyn SimHost) {
        apply_rules(host);
    }

    fn settings_changed(&self, host: &mut dyn SimHost) {
        apply_rules(host);
    }

    fn city_opened(&self, host: &mut dyn SimHost) {
        apply_rules(host);
    }

    fn city_ready(&self, host: &mut dyn SimHost) {
        self.replay_plan(host);
    }

    fn city_closed(&self, _host: &mut dyn SimHost) {
        self.replayed.store(false, Ordering::Relaxed);
    }

    fn region_opened(&self, host: &mut dyn SimHost) {
        self.mega_city.offer_button(host);
    }

    fn region_button_pressed(&self, host: &mut dyn SimHost, e: &mut RegionButtonEvent) {
        self.mega_city.button_pressed(host, e);
    }

    fn confirm_answered(&self, host: &mut dyn SimHost, e: &mut ConfirmAnsweredEvent) {
        self.mega_city.confirm_answered(host, e);
    }

    fn cli_command(&self, host: &mut dyn SimHost, e: &CliCommandEvent) -> Option<i32> {
        Some(cli::run(host, &e.args))
    }

    fn job(&self, kind: JobKind, host: &mut dyn JobHost) {
        if kind == job::CONVERT {
            let output = job::run_job(host.input());
            host.output(&output);
        }
    }

    fn job_done(&self, host: &mut dyn SimHost, e: &mut JobDoneEvent) {
        if !self.mega_city.job_done(host, e) && e.kind == job::CONVERT {
            match job::JobOutput::decode(&e.output) {
                Ok(job::JobOutput::Converted { report, .. }) => host.log(&format!("giant_city: converted\n{report}")),
                Ok(job::JobOutput::Failed { message }) => {
                    host.log(&format!("giant_city: conversion failed: {message}"));
                }
                Err(error) => host.log(&format!("giant_city: the conversion job handed back damaged bytes: {error}")),
            }
        }
    }
}

avenue_mod_api::export!(GiantCity);
