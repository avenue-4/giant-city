//! The region view's Mega City button: turns the open region into one mega city.
//!
//! The button is offered while the region holds more than one city and no conversion runs. Pressing it asks the
//! player once ([`CONFIRM`]); a yes starts the conversion job ([`crate::job`]) over the whole region, keeping its
//! other files, with the region itself as the output: the host backs the region up, packs it into the job's input,
//! and swaps the converted region in once the job hands it back. The region view shows the task's progress
//! ([`TASK`]) until the job is done.

use std::sync::atomic::{AtomicU32, Ordering};

use avenue_mod_api::{
    Command, ConfirmAnsweredEvent, JobDoneEvent, Query, QueryReply, RegionButtonEvent, SimHost, SimView, UiCommand,
};

use crate::convert::fs::RegionArchive;
use crate::job::{CONVERT, JobInput, JobOutput};
use crate::region::{BlockChoice, ConvertRequest};

/// The button's id.
pub const BUTTON: &str = "mega_city";

/// The question's id.
pub const CONFIRM: &str = "mega_city_confirm";

/// The region task's id.
pub const TASK: &str = "mega_city";

/// The mega city's name (and file name).
pub const CITY_NAME: &str = "Mega City";

/// The locale key of the button's label.
pub const LABEL_KEY: &str = "mega_city.button";
/// The locale key of the question.
pub const CONFIRM_KEY: &str = "mega_city.confirm";

const LABEL: &str = "Mega City";
const QUESTION: &str = "Turn every city of this region into one mega city? The region is backed up first.";

/// The conversion that runs, if any.
#[derive(Debug, Default)]
pub struct MegaCity {
    /// The running job's number; 0 when none runs.
    running: AtomicU32,
}

/// The open region's name, when it holds more than one city.
fn convertible(view: &dyn SimView) -> Option<String> {
    match view.query(&Query::RegionInfo) {
        QueryReply::Region(region) if region.cities.len() > 1 => Some(region.name),
        _ => None,
    }
}

fn text(view: &dyn SimView, key: &str, fallback: &str) -> String {
    view.text(key).unwrap_or_else(|| fallback.to_owned())
}

impl MegaCity {
    /// Whether a conversion runs.
    pub fn running(&self) -> bool {
        self.running.load(Ordering::Relaxed) != 0
    }

    /// Offers the button, enabled when the region can be converted now.
    pub fn offer_button(&self, host: &mut dyn SimHost) {
        let enabled = !self.running() && convertible(host).is_some();
        let label = text(host, LABEL_KEY, LABEL);
        host.command(Command::Ui(UiCommand::RegisterRegionButton { id: BUTTON.to_owned(), label, enabled }));
    }

    /// The player pressed a button of the mod: the Mega City button asks before anything happens.
    pub fn button_pressed(&self, host: &mut dyn SimHost, e: &RegionButtonEvent) {
        if e.id != BUTTON || self.running() || convertible(host).is_none() {
            return;
        }
        let text = text(host, CONFIRM_KEY, QUESTION);
        host.command(Command::Ui(UiCommand::ShowConfirm { id: CONFIRM.to_owned(), text }));
    }

    /// The player answered a question of the mod: a yes to the Mega City question starts the conversion.
    pub fn confirm_answered(&self, host: &mut dyn SimHost, e: &ConfirmAnsweredEvent) {
        if e.id != CONFIRM || !e.yes || self.running() {
            return;
        }
        let Some(region) = convertible(host) else { return };
        let request = ConvertRequest {
            block: BlockChoice::FullRegion,
            name: CITY_NAME.to_owned(),
            keep_others: true,
            ..ConvertRequest::default()
        };
        let input = JobInput {
            request,
            source: region.clone(),
            out: region,
            cells: Vec::new(),
            region: RegionArchive::default(),
        };
        let job = host.spawn_job(CONVERT, &input.encode(), 0);
        if job.0 == 0 {
            host.log("giant_city: the mega city conversion could not start");
            return;
        }
        self.running.store(job.0, Ordering::Relaxed);
        host.command(Command::Ui(UiCommand::SetRegionProgress { id: TASK.to_owned(), done: 0, total: 1 }));
        self.offer_button(host);
    }

    /// A job of the mod finished; `true` when it was the running conversion.
    pub fn job_done(&self, host: &mut dyn SimHost, e: &JobDoneEvent) -> bool {
        if e.kind != CONVERT || e.job.0 == 0 || e.job.0 != self.running.load(Ordering::Relaxed) {
            return false;
        }
        self.running.store(0, Ordering::Relaxed);
        host.command(Command::Ui(UiCommand::SetRegionProgress { id: TASK.to_owned(), done: 1, total: 1 }));
        match JobOutput::decode(&e.output) {
            Ok(JobOutput::Converted { report, .. }) => host.log(&format!("giant_city: mega city written\n{report}")),
            Ok(JobOutput::Failed { message }) => host.log(&format!("giant_city: the mega city failed: {message}")),
            Err(error) => host.log(&format!("giant_city: the mega city job handed back damaged bytes: {error}")),
        }
        self.offer_button(host);
        true
    }
}

#[cfg(test)]
mod tests;
