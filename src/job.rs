//! The conversion job: what the sim hands a long job, what the job does with it, and what it hands back.
//!
//! The job is pure: its input carries the request, the region's files ([`RegionArchive`]) and the network cells the
//! host read from the city files; it converts the region in memory ([`HostFs`]) and hands back the converted region
//! as an archive, or why it failed.
//!
//! A guest cannot read the region folder itself, so the mod names it ([`JobInput::source`]) and the host packs it
//! into [`JobInput::region`] and [`JobInput::cells`] before the job runs, then publishes the handed-back region to
//! [`JobInput::out`].
//!
//! Input layout (mod-api wire encoding, little-endian): a `u8` version, the request (origin as an optional `(i32,
//! i32)`, a `u8` block tag with its `(i32, i32)` size, the name, two flags), the source and output folders, the
//! network cells as `(file name, [(x, z, (network, edges))])` and the region archive's bytes.

use std::path::Path;

use avenue_mod_api::{JobKind, Wire, WireError};

use crate::convert::fs::{HostFs, RegionArchive};
use crate::region::{self, BlockChoice, ConvertRequest, NetworkCell, NetworkCells};

/// The long job that converts a block of a region into one giant city.
pub const CONVERT: JobKind = JobKind(1);

/// The most bytes the host takes as a job's input.
pub const INPUT_BYTES: usize = 1 << 20;

/// The most bytes the host takes back from a job.
pub const OUTPUT_BYTES: usize = 16 << 20;

const INPUT_VERSION: u8 = 1;
const OUTPUT_VERSION: u8 = 1;

/// What a conversion job receives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobInput {
    /// What to convert and how.
    pub request: ConvertRequest,
    /// The region folder the host packs into `region` and `cells`.
    pub source: String,
    /// Where the host publishes the converted region; empty for the folder `<source> Giant` next to the source.
    pub out: String,
    /// The network cells the host read from the region's city files.
    pub cells: NetworkCells,
    /// The region's files.
    pub region: RegionArchive,
}

/// What a conversion job hands back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobOutput {
    /// The region was converted.
    Converted {
        /// The run's report, for the log.
        report: String,
        /// The giant city's file name.
        city: String,
        /// The converted region's files.
        region: RegionArchive,
    },
    /// The conversion failed; nothing was written.
    Failed {
        /// Why, for the player.
        message: String,
    },
}

fn block_tag(block: BlockChoice) -> (u8, (i32, i32)) {
    match block {
        BlockChoice::Classic => (0, (0, 0)),
        BlockChoice::Units { width, height } => (1, (width, height)),
        BlockChoice::FullRegion => (2, (0, 0)),
    }
}

fn block_of(tag: u8, (width, height): (i32, i32)) -> Result<BlockChoice, WireError> {
    match tag {
        0 => Ok(BlockChoice::Classic),
        1 => Ok(BlockChoice::Units { width, height }),
        2 => Ok(BlockChoice::FullRegion),
        _ => Err(WireError::BadTag(tag)),
    }
}

/// Network cells as the wire carries them: `(x, z, (network, edges))` per cell.
type WireCells = Vec<(String, Vec<(u32, u32, (u8, u8))>)>;

impl JobInput {
    /// The input's bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let r = &self.request;
        INPUT_VERSION.encode(&mut out);
        r.origin.encode(&mut out);
        let (tag, size) = block_tag(r.block);
        tag.encode(&mut out);
        size.encode(&mut out);
        r.name.encode(&mut out);
        r.keep_others.encode(&mut out);
        r.allow_empty.encode(&mut out);
        self.source.encode(&mut out);
        self.out.encode(&mut out);
        let cells: WireCells = self
            .cells
            .iter()
            .map(|(file, cells)| (file.clone(), cells.iter().map(|c| (c.x, c.z, (c.network, c.edges))).collect()))
            .collect();
        cells.encode(&mut out);
        self.region.encode().encode(&mut out);
        out
    }

    /// Reads an input.
    ///
    /// # Errors
    /// For damaged bytes, another version, trailing bytes or a damaged region archive.
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let input = &mut &bytes[..];
        let version = u8::decode(input)?;
        if version != INPUT_VERSION {
            return Err(WireError::BadTag(version));
        }
        let origin = Option::<(i32, i32)>::decode(input)?;
        let tag = u8::decode(input)?;
        let block = block_of(tag, <(i32, i32)>::decode(input)?)?;
        let name = String::decode(input)?;
        let keep_others = bool::decode(input)?;
        let allow_empty = bool::decode(input)?;
        let source = String::decode(input)?;
        let out = String::decode(input)?;
        let cells = WireCells::decode(input)?
            .into_iter()
            .map(|(file, cells)| {
                let cells = cells.into_iter().map(|(x, z, (network, edges))| NetworkCell { x, z, network, edges });
                (file, cells.collect())
            })
            .collect();
        let region = RegionArchive::decode(&Vec::<u8>::decode(input)?).ok_or(WireError::TooLarge)?;
        if !input.is_empty() {
            return Err(WireError::Trailing);
        }
        let request = ConvertRequest { origin, block, name, keep_others, allow_empty };
        Ok(Self { request, source, out, cells, region })
    }
}

impl JobOutput {
    /// The output's bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        OUTPUT_VERSION.encode(&mut out);
        match self {
            JobOutput::Converted { report, city, region } => {
                0u8.encode(&mut out);
                report.encode(&mut out);
                city.encode(&mut out);
                region.encode().encode(&mut out);
            }
            JobOutput::Failed { message } => {
                1u8.encode(&mut out);
                message.encode(&mut out);
            }
        }
        out
    }

    /// Reads an output.
    ///
    /// # Errors
    /// For damaged bytes, another version, trailing bytes or a damaged region archive.
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let input = &mut &bytes[..];
        let version = u8::decode(input)?;
        if version != OUTPUT_VERSION {
            return Err(WireError::BadTag(version));
        }
        let output = match u8::decode(input)? {
            0 => {
                let report = String::decode(input)?;
                let city = String::decode(input)?;
                let region = RegionArchive::decode(&Vec::<u8>::decode(input)?).ok_or(WireError::TooLarge)?;
                JobOutput::Converted { report, city, region }
            }
            1 => JobOutput::Failed { message: String::decode(input)? },
            tag => return Err(WireError::BadTag(tag)),
        };
        if !input.is_empty() {
            return Err(WireError::Trailing);
        }
        Ok(output)
    }
}

/// Runs a conversion job over its input's bytes: converts the region it carries and hands back the bytes of a
/// [`JobOutput`], the converted region or why it could not be converted.
pub fn run_job(input: &[u8]) -> Vec<u8> {
    let bytes = convert(input).encode();
    if bytes.len() <= OUTPUT_BYTES {
        return bytes;
    }
    let message =
        format!("the converted region takes {} bytes, more than the {OUTPUT_BYTES} a job may hand back", bytes.len());
    JobOutput::Failed { message }.encode()
}

fn convert(input: &[u8]) -> JobOutput {
    let failed = |message: String| JobOutput::Failed { message };
    let input = match JobInput::decode(input) {
        Ok(input) => input,
        Err(e) => return failed(format!("the conversion job's input is damaged: {e}")),
    };
    let fs = match HostFs::of_region(&input.region) {
        Ok(fs) => fs,
        Err(e) => return failed(format!("the region the conversion job received cannot be unpacked: {e}")),
    };
    let version = concat!("giant_city ", env!("CARGO_PKG_VERSION"));
    let run = region::run(
        &fs,
        Path::new(HostFs::REGION),
        Path::new(HostFs::OUTPUT),
        &input.request,
        &input.cells,
        0,
        version,
    );
    match run {
        Ok(report) => {
            let city = report.output.tile_path.file_name().map(|n| n.to_string_lossy().into_owned());
            JobOutput::Converted { report: report.to_string(), city: city.unwrap_or_default(), region: fs.output() }
        }
        Err(e) => failed(e.to_string()),
    }
}

#[cfg(test)]
mod tests;
