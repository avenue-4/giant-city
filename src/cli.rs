//! The command line: `avenue mod run giant_city convert <REGION> ...` converts a block of a region's cities into
//! one giant city.
//!
//! ```text
//! convert <REGION> [--size WxH | --full-region] [--origin X,Y] [--name NAME] [--out DIR] [--keep-others]
//!         [--allow-empty]
//! ```
//!
//! * The block is the classic 8×8 region units by default, `--size WxH` units (up to
//!   [`MAX_REGION_UNITS`](crate::region::MAX_REGION_UNITS) a side), or the whole region with `--full-region` (its
//!   `config.bmp` gives the size).
//! * Without `--origin`, the block must be the only one of its size the region's cities cover exactly.
//! * The converted region goes to `--out` (default: the folder `<REGION> Giant` next to the region), alone or, with
//!   `--keep-others`, next to a copy of the region's other cities.
//!
//! The older spellings `--giant-origin`, `--giant-name`, `--giant-out`, `--giant-keep-others`,
//! `--giant-allow-empty` and `--headless` are accepted too. The request is checked here and run as a long job
//! ([`crate::job`]); the command exits with [`EXIT_OK`] once the job is started and [`EXIT_FAILED`] on a usage error
//! or when the job cannot start.

use avenue_mod_api::SimHost;

use crate::convert::fs::RegionArchive;
use crate::job::{CONVERT, INPUT_BYTES, JobInput};
use crate::region::{BlockChoice, ConvertRequest, DEFAULT_NAME, MAX_REGION_UNITS, check_request};

/// The exit code of a conversion that was started, or of `help`.
pub const EXIT_OK: i32 = 0;

/// The exit code of a usage error or a conversion that could not start.
pub const EXIT_FAILED: i32 = 2;

/// The command's usage.
pub const USAGE: &str = "usage: avenue mod run giant_city convert <REGION> [--size WxH | --full-region] \
                         [--origin X,Y] [--name NAME] [--out DIR] [--keep-others] [--allow-empty]";

/// What the command line asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliCommand {
    /// Print the usage.
    Help,
    /// Convert a region.
    Convert {
        /// The region folder.
        region: String,
        /// Where the converted region goes; `None` for the default.
        out: Option<String>,
        /// What to convert and how.
        request: ConvertRequest,
    },
}

/// Parses `WxH` (or `WXH`) into two sides of 1 to [`MAX_REGION_UNITS`] region units.
fn parse_size(flag: &str, value: &str) -> Result<(i32, i32), String> {
    let bad = || format!("{flag} {value:?}: expected WxH region units, each 1 to {MAX_REGION_UNITS}");
    let (w, h) = value.split_once(['x', 'X']).ok_or_else(bad)?;
    let (w, h) = (w.trim().parse::<i32>().map_err(|_| bad())?, h.trim().parse::<i32>().map_err(|_| bad())?);
    if !((1..=MAX_REGION_UNITS).contains(&w) && (1..=MAX_REGION_UNITS).contains(&h)) {
        return Err(bad());
    }
    Ok((w, h))
}

/// Parses `X,Y` into a region unit that is not negative.
fn parse_origin(flag: &str, value: &str) -> Result<(i32, i32), String> {
    let bad = || format!("{flag} {value:?}: expected X,Y region units, each 0 or more");
    let (x, y) = value.split_once(',').ok_or_else(bad)?;
    let (x, y) = (x.trim().parse::<i32>().map_err(|_| bad())?, y.trim().parse::<i32>().map_err(|_| bad())?);
    if x < 0 || y < 0 {
        return Err(bad());
    }
    Ok((x, y))
}

/// Parses the command's arguments (after `avenue mod run giant_city`).
///
/// # Errors
/// The usage error, for the player.
pub fn parse(args: &[String]) -> Result<CliCommand, String> {
    let mut it = args.iter();
    match it.next().map(String::as_str) {
        Some("convert") => {}
        Some("help" | "--help" | "-h") => return Ok(CliCommand::Help),
        Some(other) => return Err(format!("unknown command {other:?}")),
        None => return Err("a command is needed".to_owned()),
    }
    let mut region: Option<String> = None;
    let (mut origin, mut size, mut full_region) = (None, None, false);
    let (mut name, mut out): (Option<String>, Option<String>) = (None, None);
    let (mut keep_others, mut allow_empty) = (false, false);
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| -> Result<String, String> {
            it.next().filter(|v| !v.starts_with("--")).cloned().ok_or_else(|| format!("{flag} needs a value"))
        };
        let once = |set: bool, flag: &str| if set { Err(format!("{flag} is given twice")) } else { Ok(()) };
        match arg.as_str() {
            "--size" => {
                once(size.is_some(), arg)?;
                size = Some(parse_size(arg, &value(arg)?)?);
            }
            "--full-region" => {
                once(full_region, arg)?;
                full_region = true;
            }
            "--origin" | "--giant-origin" => {
                once(origin.is_some(), arg)?;
                origin = Some(parse_origin(arg, &value(arg)?)?);
            }
            "--name" | "--giant-name" => {
                once(name.is_some(), arg)?;
                name = Some(value(arg)?);
            }
            "--out" | "--giant-out" => {
                once(out.is_some(), arg)?;
                out = Some(value(arg)?);
            }
            "--keep-others" | "--giant-keep-others" => keep_others = true,
            "--allow-empty" | "--giant-allow-empty" => allow_empty = true,
            // The conversion never opens a window; the flag is accepted for scripts that always pass it.
            "--headless" => {}
            flag if flag.starts_with("--") => return Err(format!("unknown argument {flag:?}")),
            folder => {
                once(region.is_some(), "the region folder")?;
                region = Some(folder.to_owned());
            }
        }
    }
    let block = match (size, full_region) {
        (Some(_), true) => return Err("--size and --full-region exclude each other".to_owned()),
        (Some((width, height)), false) => BlockChoice::Units { width, height },
        (None, true) => BlockChoice::FullRegion,
        (None, false) => BlockChoice::Classic,
    };
    let region = region.ok_or("convert needs a region folder")?;
    let name = name.unwrap_or_else(|| DEFAULT_NAME.to_owned());
    let request = ConvertRequest { origin, block, name, keep_others, allow_empty };
    check_request(&request).map_err(|e| e.to_string())?;
    Ok(CliCommand::Convert { region, out, request })
}

/// Runs the command line: starts the conversion job, or explains why it cannot. The answer is the exit code.
pub fn run(host: &mut dyn SimHost, args: &[String]) -> i32 {
    match parse(args) {
        Ok(CliCommand::Help) => {
            host.log(USAGE);
            EXIT_OK
        }
        Ok(CliCommand::Convert { region, out, request }) => {
            let input = JobInput {
                request,
                source: region.clone(),
                out: out.unwrap_or_default(),
                cells: Vec::new(),
                region: RegionArchive::default(),
            };
            let bytes = input.encode();
            if bytes.len() > INPUT_BYTES {
                host.log(&format!("giant_city: the request takes {} bytes, more than a job takes", bytes.len()));
                return EXIT_FAILED;
            }
            let job = host.spawn_job(CONVERT, &bytes, 0);
            if job.0 == 0 {
                host.log("giant_city: the conversion job could not start");
                return EXIT_FAILED;
            }
            host.log(&format!("giant_city: converting {region:?} as job {}", job.0));
            EXIT_OK
        }
        Err(e) => {
            host.log(&format!("giant_city: {e}\n{USAGE}"));
            EXIT_FAILED
        }
    }
}

#[cfg(test)]
mod tests;
