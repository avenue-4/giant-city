//! The conversion pipeline: from a planned block of source cities to a giant city on disk and the plans the engine
//! applies to it.
//!
//! [`convert`] runs the stages that need no engine, in order:
//!
//! 1. stitch the terrain and water into one vertex grid of the block's size, 513×513 for the classic 8×8 block and
//!    `64 · w + 1` × `64 · h + 1` for any `w` × `h` block up to the whole region ([`stitch::stitch`]), then soften
//!    the cliffs left where neighbouring cities never agreed on their shared edge ([`feather::feather_seams`]); the
//!    ground under a founded city's lots and networks stays where it was, since the game builds them again on it;
//! 2. move every source city's trees to their place in the giant city, on the new ground
//!    ([`flora::transplant_flora`]);
//! 3. write the unfounded tile, with the trees, and the `config.bmp` that places it, either alone in a new region
//!    folder or next to a copy of the region's other cities ([`OutputMode`]);
//! 4. build the [`TransplantPlan`]: the shift of every source city and the class policy that guards what is created;
//! 5. plan the network drags along the inner seams ([`seam::plan_seam_actions`]);
//! 6. merge the city-wide state ([`MergedCityState`]);
//! 7. model the converted city and check its invariants ([`verify::verify_giant_city`]).
//!
//! [`convert_verified`] adds an eighth stage: the written city is loaded by a [`CityReloader`] and what the engine
//! reports is compared with the model, so a conversion cannot pass by checking its own plan against itself.
//!
//! The same function backs the `--giant-city` mode of the application and the end-to-end tests.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::convert::cells_to_meters;

use crate::convert::build_plan::{BUILD_PLAN_TGI, BuildPlan};
use crate::convert::compat::{BUILD_PLAN, build_plan_record};
use crate::convert::config_bmp::{BmpError, region_size_of_file, write_giant_config_bmp};
use crate::convert::feather::feather_seams;
use crate::convert::flora::{
    FloraSummary, FloraTree, MAX_OBLITERATED_TREES, obliterated_flora_records, transplant_flora,
};
use crate::convert::founded::LotBuild;
use crate::convert::fs::{EntryKind, RegionFs};
use crate::convert::policy::{ClassPolicy, POLICY_TABLE, PolicyEntry, UnknownClasses};
use crate::convert::scan::{BlockPlan, BlockSize, CELLS_PER_REGION_CELL};
use crate::convert::seam::{Cell, EdgeMask, NetType, NetworkCells, SeamAction, SeamLayout, plan_seam_actions};
use crate::convert::state::{MergedCityState, SourceCityState, StateError};
use crate::convert::stitch::{
    EstablishedCity, GiantTileMeta, LOCKED_FLAG, OBJECT_COVER_FLAGS, SeamConflict, StitchError, StitchedTerrain,
    TileTerrain, copy_region_keeping_others, kept_region_entries, stitch, write_unfounded_tile_file_with_records,
};
use crate::convert::thumbnail::{SourcePictures, read_city_pictures};
use crate::convert::verify::{
    CityReloader, Difference, GiantCitySnapshot, InvariantViolation, LotRect, ReloadError, TerrainSummary,
    check_terrain, diff_snapshots, verify_giant_city,
};

/// The placed objects and grids of one source city, in the city's own cell coordinates.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TileContent {
    /// Lots, with ids that are only unique inside this city.
    pub lots: Vec<LotRect>,
    /// `(x, z, zone type)` of every zoned cell.
    pub zone_cells: Vec<(u16, u16, u8)>,
    /// `(type, x, z, connected sides)` of every cell that holds a network piece.
    pub network_cells: Vec<(NetType, u16, u16, EdgeMask)>,
    /// Cells where the city connects to a neighbouring city.
    pub neighbor_connections: Vec<Cell>,
    /// What rebuilds each lot of a city the game founded, in the order of [`Self::lots`]; empty for a city whose
    /// lots are only known by their cells.
    pub lot_builds: Vec<LotBuild>,
    /// Every class the city's save holds objects of, with how many; empty for a save that lists none.
    pub classes: BTreeMap<u32, u32>,
}

impl TileContent {
    /// Whether the city holds no lots, zones or network pieces.
    pub fn is_empty(&self) -> bool {
        self.lots.is_empty() && self.zone_cells.is_empty() && self.network_cells.is_empty()
    }
}

impl SourceTile {
    /// Whether the city was founded: it has a serial number, or content of its own.
    pub fn is_founded(&self) -> bool {
        self.state.city_serial_number != 0 || !self.content.is_empty()
    }
}

/// Everything read from one source city.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceTile {
    /// The city's terrain and water.
    pub terrain: TileTerrain,
    /// The city-wide state.
    pub state: SourceCityState,
    /// The city's lots, zones and network pieces.
    pub content: TileContent,
    /// The city's trees, at their places in the city's own world coordinates.
    pub flora: Vec<FloraTree>,
}

/// What to convert.
///
/// The block, and with it the giant city's size, is `plan.spec`: [`BlockSpec::classic`](crate::convert::scan::BlockSpec)
/// for 512×512 cells, [`BlockSpec::new`](crate::convert::scan::BlockSpec::new) for any `w` × `h` units, or
/// [`BlockSpec::full_region`](crate::convert::scan::BlockSpec::full_region) for the whole region.
#[derive(Clone, Debug)]
pub struct ConversionRequest {
    /// The block and the source cities that cover it.
    pub plan: BlockPlan,
    /// One entry per city of `plan.tiles`, in the same order.
    pub sources: Vec<SourceTile>,
    /// Name of the giant city; also the file name of its tile.
    pub name: String,
    /// What the transplant does with classes a plugin added to a source save.
    pub unknown_classes: UnknownClasses,
    /// Version of the application the giant city is written for, which its compatibility stamp names; empty means
    /// this crate's version.
    pub host_version: String,
    /// A number that tells concurrent conversions apart (the mod job's id); it names the building folder.
    pub job: u32,
}

impl ConversionRequest {
    /// A request that skips the classes no table lists ([`UnknownClasses::Drop`]), so modded cities convert.
    pub fn new(plan: BlockPlan, sources: Vec<SourceTile>, name: impl Into<String>) -> Self {
        Self {
            plan,
            sources,
            name: name.into(),
            unknown_classes: UnknownClasses::default(),
            host_version: String::new(),
            job: 0,
        }
    }

    /// The same request, run as the job `job`.
    #[must_use]
    pub fn with_job(mut self, job: u32) -> Self {
        self.job = job;
        self
    }

    /// The same request, stamped for the application of `version`.
    pub fn with_host_version(mut self, version: &str) -> Self {
        version.clone_into(&mut self.host_version);
        self
    }

    /// The size of the giant city, in region units.
    pub fn size(&self) -> BlockSize {
        self.plan.spec.size
    }
}

/// Where the giant city is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputMode {
    /// A region folder holding only the giant city.
    Isolated,
    /// A copy of the region at `source_region` with the block's cities replaced by the giant city.
    KeepOthers {
        /// The region folder to copy.
        source_region: PathBuf,
    },
}

/// Where one source city lands.
#[derive(Clone, Debug, PartialEq)]
pub struct TileTransplant {
    /// The source city's name.
    pub name: String,
    /// The source city's save file.
    pub source_path: PathBuf,
    /// Shift of the city's cell (0, 0) in cells.
    pub offset_cells: (i32, i32),
    /// The same shift in metres, which is what world positions are shifted by.
    pub offset_metres: (f32, f32),
}

/// How the engine transplants the source cities into the founded giant city.
#[derive(Clone, Debug, PartialEq)]
pub struct TransplantPlan {
    /// One entry per source city.
    pub tiles: Vec<TileTransplant>,
    /// What happens to every listed class.
    pub policies: &'static [PolicyEntry],
    /// What happens to a class that is not listed.
    pub unknown_classes: UnknownClasses,
}

impl TransplantPlan {
    /// The policy resolver the engine's transplant serializer uses.
    pub fn resolver(&self) -> fn(u32) -> Option<ClassPolicy> {
        self.unknown_classes.resolver()
    }
}

/// Everything [`convert`] produces.
#[derive(Clone, Debug)]
pub struct ConversionOutput {
    /// The giant city's save file.
    pub tile_path: PathBuf,
    /// The output region's `config.bmp`.
    pub config_path: PathBuf,
    /// Files copied from the source region (always 0 for [`OutputMode::Isolated`]).
    pub copied_files: usize,
    /// The giant city's terrain and water.
    pub stitched: StitchedTerrain,
    /// Vertices the seam feathering moved; 0 when every city agreed with its neighbours.
    pub feathered_vertices: usize,
    /// The trees written into the giant city, in giant-city world coordinates.
    pub flora: Vec<FloraTree>,
    /// How the engine transplants the source cities.
    pub transplant: TransplantPlan,
    /// What the network tool must do at the seams.
    pub seam_actions: Vec<SeamAction>,
    /// The giant city's city-wide state.
    pub state: MergedCityState,
    /// What the game builds when the giant city is first opened; the tile carries it when a source city was
    /// founded, and it is empty otherwise.
    pub build_plan: BuildPlan,
    /// The converted city as the verifier saw it.
    pub snapshot: GiantCitySnapshot,
    /// Where the city the engine reloaded differs from `snapshot`. Always empty: [`convert_verified`] refuses a
    /// city whose read-back differs ([`ConversionError::ReloadDifferences`]) instead of publishing it.
    pub reload_differences: Vec<Difference>,
}

/// Why a conversion failed.
#[derive(Debug)]
pub enum ConversionError {
    /// The number of source cities differs from the number of planned cities.
    SourceCountMismatch {
        /// Source cities given.
        sources: usize,
        /// Cities in the plan.
        tiles: usize,
    },
    /// The giant city's name is not usable as a file name.
    InvalidName(String),
    /// A source city holds an object outside its own cells.
    OutsideCity {
        /// The city's name.
        city: String,
        /// What the object is.
        what: &'static str,
        /// The object's cell, along x.
        x: u16,
        /// The object's cell, along z.
        z: u16,
    },
    /// The terrain could not be stitched.
    Stitch(StitchError),
    /// The city-wide states could not be merged.
    State(StateError),
    /// A file could not be read or written.
    Io(io::Error),
    /// The converted city breaks invariants.
    Invariants(Vec<InvariantViolation>),
    /// Cities lock seam vertices at different altitudes.
    SeamConflicts(Vec<SeamConflict>),
    /// The giant city's name is that of a kept city of the region.
    NameCollision(String),
    /// The converted city could not be read back.
    Reload(ReloadError),
    /// The block does not fit the region.
    OutsideRegion {
        /// Region unit of the block's top-left corner, along x.
        x: i32,
        /// Region unit of the block's top-left corner, along y.
        y: i32,
        /// The block's width in region units.
        block_width: i32,
        /// The block's height in region units.
        block_height: i32,
        /// The region's width in region units.
        region_width: i32,
        /// The region's height in region units.
        region_height: i32,
    },
    /// The region's `config.bmp` cannot be used.
    ConfigBitmap(BmpError),
    /// The source cities hold more trees than a giant city can carry.
    TooManyTrees(usize),
    /// A source city holds objects of an unlisted class while unknown classes are refused.
    RefusedClass {
        /// The city's name.
        city: String,
        /// The class id.
        class: u32,
    },
    /// The output folder already holds files.
    OutputNotEmpty(PathBuf),
    /// The output folder lies inside the source region.
    OutputInsideSource(PathBuf),
    /// The city read back differs from the one written.
    ReloadDifferences(Vec<Difference>),
    /// The build plan does not fit the giant city's record of the mod.
    BuildPlanTooLarge {
        /// The plan's encoded size.
        bytes: usize,
        /// The most the record holds.
        capacity: usize,
    },
}

impl fmt::Display for ConversionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceCountMismatch { sources, tiles } => {
                write!(f, "{sources} source cities were given for {tiles} planned cities")
            }
            Self::InvalidName(inner) => write!(f, "{inner:?} is not usable as a city file name"),
            Self::OutsideCity { city, what, x, z } => {
                write!(f, "city {city} has a {what} at ({x}, {z}), outside the city")
            }
            Self::Stitch(inner) => fmt::Display::fmt(inner, f),
            Self::State(inner) => fmt::Display::fmt(inner, f),
            Self::Io(inner) => write!(f, "I/O error: {inner}"),
            Self::Invariants(inner) => {
                write!(f, "the converted city breaks {} invariant(s), the first: {}", inner.len(), inner[0])
            }
            Self::SeamConflicts(inner) => write!(
                f,
                "{} seam vertices are locked by several cities that disagree, the first at ({}, {})",
                inner.len(),
                inner[0].x,
                inner[0].z
            ),
            Self::NameCollision(inner) => {
                write!(
                    f,
                    "{inner:?} is the name of a city of the region that is kept; the giant city would overwrite it"
                )
            }
            Self::Reload(inner) => fmt::Display::fmt(inner, f),
            Self::OutsideRegion { x, y, block_width, block_height, region_width, region_height } => write!(
                f,
                "the block of {block_width}x{block_height} units at ({x}, {y}) does not fit the region of {region_width}x{region_height} units"
            ),
            Self::ConfigBitmap(inner) => write!(f, "the region's config.bmp cannot be used: {inner}"),
            Self::TooManyTrees(inner) => write!(
                f,
                "the source cities hold {inner} trees, more than the {MAX_OBLITERATED_TREES} a giant city can carry"
            ),
            Self::RefusedClass { city, class } => write!(
                f,
                "city {city} holds objects of class {class:#010x}, which no policy lists and unknown classes are refused"
            ),
            Self::OutputNotEmpty(inner) => write!(
                f,
                "{} already holds files; the converted region is only written to a new or empty folder",
                inner.display()
            ),
            Self::OutputInsideSource(inner) => write!(f, "{} lies inside the region it copies", inner.display()),
            Self::BuildPlanTooLarge { bytes, capacity } => write!(
                f,
                "the build plan takes {bytes} bytes, more than the {capacity} the giant city's record of the mod holds"
            ),
            Self::ReloadDifferences(inner) => write!(
                f,
                "the city read back differs from the converter's model in {} way(s), the first: {:?}",
                inner.len(),
                inner[0]
            ),
        }
    }
}

impl std::error::Error for ConversionError {}

impl From<StitchError> for ConversionError {
    fn from(error: StitchError) -> Self {
        Self::Stitch(error)
    }
}

impl From<StateError> for ConversionError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}

impl From<io::Error> for ConversionError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ReloadError> for ConversionError {
    fn from(error: ReloadError) -> Self {
        Self::Reload(error)
    }
}

impl From<BmpError> for ConversionError {
    fn from(error: BmpError) -> Self {
        Self::ConfigBitmap(error)
    }
}

/// The shift of each source city of `plan`, with `unknown_classes` deciding what happens to unlisted classes.
pub fn transplant_plan(plan: &BlockPlan, unknown_classes: UnknownClasses) -> TransplantPlan {
    let tiles = plan
        .tiles
        .iter()
        .map(|t| TileTransplant {
            name: t.tile.name.clone(),
            source_path: t.tile.path.clone(),
            offset_cells: t.offset_cells,
            offset_metres: cells_to_meters(t.offset_cells.0, t.offset_cells.1),
        })
        .collect();
    TransplantPlan { tiles, policies: POLICY_TABLE, unknown_classes }
}

/// The file the game saves a city named `name` in. The converted city is written there, so the game's first save of
/// it replaces the converted file instead of adding a second copy of the city to the region.
pub fn city_file_name(name: &str) -> String {
    format!("City - {name}.sc4")
}

/// The longest file name, in bytes, the file systems the game runs on hold.
const MAX_FILE_NAME_BYTES: usize = 255;

/// Whether `name` can name the city's file on every system the game runs on and passes the game's own clean-up of
/// save names unchanged: no path separator or character Windows refuses, no control character, no leading,
/// trailing or doubled space, no trailing dot, no device name Windows reserves, and a file name that fits.
pub fn valid_city_name(name: &str) -> bool {
    const REFUSED: [char; 9] = ['/', '\\', ':', '*', '?', '"', '<', '>', '|'];
    !name.is_empty()
        && !name.chars().any(|c| c.is_control() || REFUSED.contains(&c))
        && name.trim() == name
        && !name.contains("  ")
        && !name.ends_with('.')
        && !is_reserved_device_name(name)
        && city_file_name(name).len() <= MAX_FILE_NAME_BYTES
}

/// Whether Windows reserves `name` for a device: `CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9` or `LPT1`-`LPT9`, in any
/// case, alone or before a dot.
fn is_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let b = stem.as_bytes();
    ["CON", "PRN", "AUX", "NUL"].iter().any(|r| stem.eq_ignore_ascii_case(r))
        || (b.len() == 4
            && (b[..3].eq_ignore_ascii_case(b"COM") || b[..3].eq_ignore_ascii_case(b"LPT"))
            && (b'1'..=b'9').contains(&b[3]))
}

/// `path` absolute, with the links of the part that exists resolved, and lowercase on Windows, whose file names
/// ignore case: two spellings of the same place compare equal.
fn resolved(fs: &dyn RegionFs, path: &Path) -> io::Result<PathBuf> {
    let path = fs.absolute(path)?;
    let mut missing = Vec::new();
    let mut existing = path.as_path();
    let real = loop {
        if let Ok(real) = fs.canonicalize(existing) {
            break missing.iter().rev().fold(real, |p: PathBuf, part| p.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(part)) => {
                missing.push(part.to_owned());
                existing = parent;
            }
            _ => break path.clone(),
        }
    };
    Ok(if cfg!(windows) { PathBuf::from(real.to_string_lossy().to_lowercase()) } else { real })
}

/// Whether `path` is `dir` or lies inside it, however either is spelled: links of the parts that exist are
/// resolved and `.`/`..` folded away.
pub fn lies_within(fs: &dyn RegionFs, path: &Path, dir: &Path) -> io::Result<bool> {
    Ok(resolved(fs, path)?.starts_with(resolved(fs, dir)?))
}

/// Refuses `dir` when it holds anything: a folder with entries, or a file.
fn refuse_unless_empty(fs: &dyn RegionFs, dir: &Path) -> Result<(), ConversionError> {
    match fs.kind(dir) {
        None => Ok(()),
        Some(EntryKind::Dir) if fs.list(dir)?.is_empty() => Ok(()),
        Some(_) => Err(ConversionError::OutputNotEmpty(dir.to_owned())),
    }
}

/// The folder a conversion builds the region in, next to the folder the region ends up in. The region is moved
/// into place only once it is complete; until then, and after any failure, the output folder is left as it was and
/// the building folder is removed.
struct Staging<'a> {
    fs: &'a dyn RegionFs,
    out_dir: PathBuf,
    dir: PathBuf,
}

impl<'a> Staging<'a> {
    /// Creates a new, empty building folder next to `out_dir`, which must be absent or empty; `job` tells
    /// concurrent conversions apart.
    fn next_to(fs: &'a dyn RegionFs, out_dir: PathBuf, job: u32) -> Result<Self, ConversionError> {
        refuse_unless_empty(fs, &out_dir)?;
        let (Some(parent), Some(name)) = (out_dir.parent(), out_dir.file_name()) else {
            return Err(ConversionError::OutputNotEmpty(out_dir));
        };
        fs.create_dir_all(parent)?;
        let name = name.to_string_lossy();
        for attempt in 0u32.. {
            let dir = parent.join(format!(".{name}.converting-{job}-{attempt}"));
            match fs.create_dir(&dir) {
                Ok(()) => return Ok(Self { fs, out_dir, dir }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(io::Error::from(io::ErrorKind::AlreadyExists).into())
    }

    /// Moves the region into place with one rename, replacing the output folder only if it is still empty.
    fn publish(self, out: &mut ConversionOutput) -> Result<(), ConversionError> {
        refuse_unless_empty(self.fs, &self.out_dir)?;
        if self.fs.kind(&self.out_dir).is_some() {
            self.fs.remove(&self.out_dir)?;
        }
        self.fs.rename(&self.dir, &self.out_dir)?;
        for path in [&mut out.tile_path, &mut out.config_path] {
            if let Ok(rest) = path.strip_prefix(&self.dir) {
                *path = self.out_dir.join(rest);
            }
        }
        Ok(())
    }
}

impl Drop for Staging<'_> {
    fn drop(&mut self) {
        // Already moved into place when the conversion succeeded; a failed conversion leaves nothing behind.
        if self.fs.kind(&self.dir).is_some() {
            let _ = self.fs.remove(&self.dir);
        }
    }
}

/// Models what the engine will hold after the transplant and the seam pass, from the source contents.
fn model_giant_city(
    req: &ConversionRequest,
) -> Result<(GiantCitySnapshot, Vec<LotBuild>, Vec<SeamAction>), ConversionError> {
    let layout = SeamLayout::from_plan(&req.plan);
    let mut snap = GiantCitySnapshot::empty(layout.clone());
    let mut network = NetworkCells::new();
    let (width, depth) = layout.cells();
    let (last_x, last_z) = ((width - 1) as u16, (depth - 1) as u16);
    let mut next_lot = 1u32;
    let mut builds = Vec::new();
    for (placed, source) in req.plan.tiles.iter().zip(&req.sources) {
        let (side_x, side_z) = (placed.tile.size_x * CELLS_PER_REGION_CELL, placed.tile.size_y * CELLS_PER_REGION_CELL);
        let (ox, oz) = placed.offset_cells;
        let city = &placed.tile.name;
        // The plan keeps every city inside the block, so a cell inside its city is inside the giant city too.
        let place = |x: u16, z: u16, what: &'static str| -> Result<Cell, ConversionError> {
            if i32::from(x) >= side_x || i32::from(z) >= side_z {
                return Err(ConversionError::OutsideCity { city: city.clone(), what, x, z });
            }
            Ok(((i32::from(x) + ox) as u16, (i32::from(z) + oz) as u16))
        };
        // The engine gives every transplanted lot a new id, so ids of different cities never collide.
        for (index, lot) in source.content.lots.iter().enumerate() {
            let (x, z) = place(lot.x, lot.z, "lot")?;
            place(
                lot.x.saturating_add(lot.width.saturating_sub(1)),
                lot.z.saturating_add(lot.depth.saturating_sub(1)),
                "lot",
            )?;
            let moved = LotRect { id: next_lot, x, z, ..*lot };
            next_lot += 1;
            // A lot only known by its cells is kept in the plan with no configuration, so it is checked but not built.
            let build = source.content.lot_builds.get(index).copied().unwrap_or(LotBuild {
                x: lot.x,
                z: lot.z,
                width: lot.width,
                depth: lot.depth,
                ..LotBuild::default()
            });
            builds.push(LotBuild { x, z, width: lot.width, depth: lot.depth, ..build });
            for cz in usize::from(z)..usize::from(z) + usize::from(lot.depth) {
                for cx in usize::from(x)..usize::from(x) + usize::from(lot.width) {
                    snap.lot_grid[cz * width + cx] = Some(moved.id);
                }
            }
            snap.lots.push(moved);
        }
        for &(x, z, zone) in &source.content.zone_cells {
            let (gx, gz) = place(x, z, "zone cell")?;
            snap.zone_grid[usize::from(gz) * width + usize::from(gx)] = zone;
        }
        for &(net, x, z, mask) in &source.content.network_cells {
            *network.entry((net, place(x, z, "network piece")?)).or_default() |= mask;
        }
        // Connections to neighbours survive only where the giant city itself has a neighbour.
        for &(x, z) in &source.content.neighbor_connections {
            let (gx, gz) = place(x, z, "neighbor connection")?;
            if gx == 0 || gz == 0 || gx == last_x || gz == last_z {
                snap.neighbor_connections.push((gx, gz));
            }
        }
    }
    for &zone in snap.zone_grid.iter().filter(|&&z| z != 0) {
        *snap.zone_counts.entry(zone).or_default() += 1;
    }
    debug_assert_eq!(snap.zone_grid.len(), snap.area());
    let actions = plan_seam_actions(&layout, &network);
    for action in &actions {
        if let SeamAction::CrossSeamDrag { net_type, from, to } = *action {
            snap.seam_links.insert((net_type, from, to));
        }
    }
    snap.network_cells = network;
    Ok((snap, builds, actions))
}

/// The build plan of the modelled giant city `snap`: its lots (`builds`, in the order of `snap.lots`), zoned cells,
/// network pieces and seam drags, with the merged state; empty when no source city was founded.
fn build_plan(
    req: &ConversionRequest,
    snap: &GiantCitySnapshot,
    builds: Vec<LotBuild>,
    actions: &[SeamAction],
    state: &MergedCityState,
) -> Result<BuildPlan, ConversionError> {
    let mut dropped = std::collections::BTreeSet::new();
    for (placed, source) in req.plan.tiles.iter().zip(&req.sources) {
        let resolve = req.unknown_classes.resolver();
        for (&class, &count) in &source.content.classes {
            match resolve(class) {
                None => return Err(ConversionError::RefusedClass { city: placed.tile.name.clone(), class }),
                Some(ClassPolicy::Drop) if count > 0 => {
                    dropped.insert(class);
                }
                Some(_) => {}
            }
        }
    }
    if !req.sources.iter().any(SourceTile::is_founded) {
        return Ok(BuildPlan::default());
    }
    let (width, _) = snap.cells();
    let zones = snap
        .zone_grid
        .iter()
        .enumerate()
        .filter(|&(_, &zone)| zone != 0)
        .map(|(i, &zone)| ((i % width) as u16, (i / width) as u16, zone))
        .collect();
    let seam_drags = actions
        .iter()
        .filter_map(|a| match *a {
            SeamAction::CrossSeamDrag { net_type, from, to } => Some((net_type, from, to)),
            SeamAction::DeadEndRedrag { .. } => None,
        })
        .collect();
    Ok(BuildPlan {
        name: req.name.clone(),
        funds: state.treasury,
        population: state.population,
        date: state.date,
        networks: snap.network_cells.iter().map(|(&(net, (x, z)), &mask)| (net, x, z, mask)).collect(),
        seam_drags,
        zones,
        lots: builds,
        dropped_classes: dropped.into_iter().collect(),
    })
}

/// Checks that the block of `req` lies inside the region at `source_region`, whose size its `config.bmp` gives. A
/// region without a `config.bmp` is not checked here; painting it later is what fails then.
fn check_fits_region(fs: &dyn RegionFs, req: &ConversionRequest, source_region: &Path) -> Result<(), ConversionError> {
    let config = source_region.join("config.bmp");
    if fs.kind(&config) != Some(EntryKind::File) {
        return Ok(());
    }
    let region = region_size_of_file(fs, &config)?;
    let spec = req.plan.spec;
    if spec.fits_region(region) {
        return Ok(());
    }
    Err(ConversionError::OutsideRegion {
        x: spec.origin_x,
        y: spec.origin_y,
        block_width: spec.size.width(),
        block_height: spec.size.height(),
        region_width: region.width(),
        region_height: region.height(),
    })
}

/// The terrain of `source` as the stitch sees it.
///
/// The ground under a founded city's lots and network pieces (every corner of every cell they cover) is held as if
/// locked, so neither the seam averaging nor the feathering moves it: the game builds them again on the ground they
/// stood on. The flags those objects set on the ground are cleared, because the giant city has none of them until
/// the game builds them again, and the game sets them as it builds.
fn stitch_terrain(source: &SourceTile) -> TileTerrain {
    let mut terrain = source.terrain.clone();
    for flags in &mut terrain.flags {
        *flags &= !OBJECT_COVER_FLAGS;
    }
    let (vx, vz) = terrain.vertices();
    let lot_cells = source.content.lots.iter().flat_map(|l| {
        (l.z..l.z.saturating_add(l.depth))
            .flat_map(move |z| (l.x..l.x.saturating_add(l.width)).map(move |x| (usize::from(x), usize::from(z))))
    });
    let network_cells = source.content.network_cells.iter().map(|&(_, x, z, _)| (usize::from(x), usize::from(z)));
    for (x, z) in lot_cells.chain(network_cells) {
        for (cx, cz) in [(x, z), (x + 1, z), (x, z + 1), (x + 1, z + 1)] {
            if cx < vx && cz < vz {
                terrain.flags[cz * vx + cx] |= LOCKED_FLAG;
            }
        }
    }
    terrain
}

/// How many source cities' saves lock each vertex of the giant city.
fn saved_locks(req: &ConversionRequest, giant: &StitchedTerrain) -> Vec<u8> {
    let mut locks = vec![0u8; giant.flags.len()];
    for (placed, source) in req.plan.tiles.iter().zip(&req.sources) {
        let (Ok(ox), Ok(oz)) = (usize::try_from(placed.offset_cells.0), usize::try_from(placed.offset_cells.1)) else {
            continue;
        };
        let (vx, _) = source.terrain.vertices();
        for (i, &flags) in source.terrain.flags.iter().enumerate() {
            let g = (oz + i / vx) * giant.vertices_x + ox + i % vx;
            if flags & LOCKED_FLAG != 0
                && let Some(n) = locks.get_mut(g)
            {
                *n = n.saturating_add(1);
            }
        }
    }
    locks
}

/// The region-view pictures every city of `plan` carries in its save, with where the city lies inside the block. A
/// city whose save has none is left out: the pictures drawn from the terrain show there.
fn source_pictures(fs: &dyn RegionFs, plan: &BlockPlan) -> Vec<SourcePictures> {
    plan.tiles
        .iter()
        .filter_map(|placed| {
            let tile = &placed.tile;
            Some(SourcePictures {
                unit: (tile.tile_x - plan.spec.origin_x, tile.tile_y - plan.spec.origin_y),
                extent: (tile.size_x, tile.size_y),
                pictures: read_city_pictures(fs, &tile.path)?,
            })
        })
        .collect()
}

/// Runs the offline stages and writes the giant city to `out_dir`, which must be absent or empty
/// ([`ConversionError::OutputNotEmpty`]). The region is built in a folder next to it and moved into place once
/// complete, so a failed conversion leaves no output.
pub fn convert(
    fs: &dyn RegionFs,
    req: &ConversionRequest,
    out_dir: &Path,
    mode: &OutputMode,
) -> Result<ConversionOutput, ConversionError> {
    convert_checked(fs, req, out_dir, mode, |_| Ok(()))
}

/// [`convert`], with `check` run on the complete region before it is moved into place; the region is only
/// published when `check` accepts it.
fn convert_checked(
    fs: &dyn RegionFs,
    req: &ConversionRequest,
    out_dir: &Path,
    mode: &OutputMode,
    check: impl FnOnce(&ConversionOutput) -> Result<(), ConversionError>,
) -> Result<ConversionOutput, ConversionError> {
    if req.sources.len() != req.plan.tiles.len() {
        return Err(ConversionError::SourceCountMismatch { sources: req.sources.len(), tiles: req.plan.tiles.len() });
    }
    if !valid_city_name(&req.name) {
        return Err(ConversionError::InvalidName(req.name.clone()));
    }
    let out_dir = fs.absolute(out_dir)?;
    refuse_unless_empty(fs, &out_dir)?;
    if let OutputMode::KeepOthers { source_region } = mode
        && lies_within(fs, &out_dir, source_region)?
    {
        return Err(ConversionError::OutputInsideSource(out_dir));
    }
    let terrains: Vec<TileTerrain> = req.sources.iter().map(stitch_terrain).collect();
    let mut stitched = stitch(&req.plan, &terrains)?;
    let transplant = transplant_plan(&req.plan, req.unknown_classes);
    let states: Vec<SourceCityState> = req.sources.iter().map(|s| s.state.clone()).collect();
    let state = MergedCityState::merge_named(&req.name, &states)?;
    // Averaging a vertex that several cities hold locked would move the ground under their lots and roads. Ground
    // held only because the converter rebuilds an object on it is averaged as before.
    let locks = saved_locks(req, &stitched);
    let giant_x = stitched.vertices_x;
    for c in &mut stitched.conflicts {
        c.both_locked &= locks[c.z * giant_x + c.x] > 1;
    }
    let locked: Vec<SeamConflict> = stitched.conflicts.iter().copied().filter(|c| c.both_locked).collect();
    if !locked.is_empty() {
        return Err(ConversionError::SeamConflicts(locked));
    }
    let feathered_vertices = feather_seams(&req.plan, &terrains, &mut stitched);
    // The hold lasts only while the ground is stitched: the giant city locks what its cities' saves locked.
    for (flags, &saved) in stitched.flags.iter_mut().zip(&locks) {
        if saved == 0 {
            *flags &= !LOCKED_FLAG;
        }
    }
    check_terrain(&stitched).map_err(ConversionError::Invariants)?;
    let flora: Vec<FloraTree> = req
        .plan
        .tiles
        .iter()
        .zip(&req.sources)
        .flat_map(|(placed, source)| transplant_flora(&source.flora, &source.terrain, placed.offset_cells, &stitched))
        .collect();
    if flora.len() > MAX_OBLITERATED_TREES {
        return Err(ConversionError::TooManyTrees(flora.len()));
    }
    let (mut snapshot, builds, seam_actions) = model_giant_city(req)?;
    let plan = build_plan(req, &snapshot, builds, &seam_actions, &state)?;
    snapshot.terrain = Some(TerrainSummary::of(&stitched));
    snapshot.state = Some(state.clone());
    snapshot.flora = Some(FloraSummary::of(&flora));
    verify_giant_city(&snapshot).map_err(ConversionError::Invariants)?;

    let file_name = city_file_name(&req.name);
    if let OutputMode::KeepOthers { source_region } = mode {
        check_fits_region(fs, req, source_region)?;
    }
    if let OutputMode::KeepOthers { source_region } = mode
        && kept_region_entries(fs, source_region, &req.plan)?
            .iter()
            .any(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(&file_name)))
    {
        return Err(ConversionError::NameCollision(file_name));
    }
    let staging = Staging::next_to(fs, out_dir, req.job)?;
    let tile_path = staging.dir.join(&file_name);
    let mut meta = GiantTileMeta::for_plan(&req.plan, &req.name).with_host_version(&req.host_version);
    let founded = req.sources.iter().any(SourceTile::is_founded);
    if founded {
        // The region shows the giant city as the founded city it becomes, with the population of its sources.
        meta = meta.established(EstablishedCity {
            population: u32::try_from(state.population).unwrap_or(u32::MAX),
            city_serial_number: state.city_serial_number,
            birth_date: state.birth_date,
        });
    }
    let pictures = source_pictures(fs, &req.plan);
    // The flora simulator plants these trees when the city is founded, as it does for any unfounded city.
    let mut trees = obliterated_flora_records(&flora);
    if founded {
        // The plan names the city and carries its treasury even when its sources hold nothing to build.
        let bytes = plan.encode();
        // The mod reads the plan back from its own record in game.
        let record = build_plan_record(&bytes)
            .ok_or(ConversionError::BuildPlanTooLarge { bytes: bytes.len(), capacity: BUILD_PLAN.capacity() })?;
        trees.push((BUILD_PLAN_TGI, bytes));
        trees.push(record);
    }
    let (copied_files, config_path) = match mode {
        OutputMode::Isolated => {
            // The new region holds only the giant city, so its config.bmp places it at the region's origin.
            write_unfounded_tile_file_with_records(
                fs,
                &tile_path,
                &meta.placed_at(0, 0),
                &stitched,
                &pictures,
                &trees,
            )?;
            let config = staging.dir.join("config.bmp");
            write_giant_config_bmp(fs, &config, req.size())?;
            (0, config)
        }
        OutputMode::KeepOthers { source_region } => {
            let staged = staging.dir.join(format!("{file_name}.staged"));
            write_unfounded_tile_file_with_records(fs, &staged, &meta, &stitched, &pictures, &trees)?;
            let copied = copy_region_keeping_others(fs, source_region, &staging.dir, &req.plan, &staged, &file_name);
            fs.remove(&staged)?;
            (copied?, staging.dir.join("config.bmp"))
        }
    };
    let mut out = ConversionOutput {
        tile_path,
        config_path,
        copied_files,
        stitched,
        feathered_vertices,
        flora,
        transplant,
        seam_actions,
        state,
        build_plan: plan,
        snapshot,
        reload_differences: Vec::new(),
    };
    check(&out)?;
    staging.publish(&mut out)?;
    Ok(out)
}

/// [`convert`], with the written city loaded by `reloader` before it is moved into place: a city whose read-back
/// differs from the model is refused ([`ConversionError::ReloadDifferences`]) and never published.
pub fn convert_verified(
    fs: &dyn RegionFs,
    req: &ConversionRequest,
    out_dir: &Path,
    mode: &OutputMode,
    reloader: &dyn CityReloader,
) -> Result<ConversionOutput, ConversionError> {
    convert_checked(fs, req, out_dir, mode, |out| {
        let actual = reloader.snapshot(fs, &out.tile_path, &out.transplant, &out.seam_actions)?;
        let differences = diff_snapshots(&out.snapshot, &actual);
        if differences.is_empty() { Ok(()) } else { Err(ConversionError::ReloadDifferences(differences)) }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io::Cursor;

    use avenue_dbpf::dbpf::DBPF;

    use super::*;
    use crate::convert::config_bmp::giant_config_bmp;
    use crate::convert::flora::{ground_altitude, read_flora_from};
    use crate::convert::fs::{EntryKind, StdFs};
    use crate::convert::scan::{BlockSpec, RegionTile, plan_block};
    use crate::convert::stitch::{compat_stamp_tgi, read_tile_terrain, read_tile_terrain_from};

    /// Vertices a side of the classic block.
    const GIANT_VERTICES: usize = 513;

    const ROAD: NetType = NetType(1);

    fn region_tile(name: &str, x: i32, y: i32, size: i32) -> RegionTile {
        RegionTile {
            path: PathBuf::from(format!("{name}.sc4")),
            name: name.to_owned(),
            tile_x: x,
            tile_y: y,
            size_x: size,
            size_y: size,
            established: true,
            base_elevation: 250.0,
            region: "Region".to_owned(),
        }
    }

    fn state(name: &str, serial: u32, funds: i64, bonds: i64, pop: u64, date: u32) -> SourceCityState {
        SourceCityState {
            name: name.to_owned(),
            city_serial_number: serial,
            funds,
            outstanding_bond_principal: bonds,
            date,
            birth_date: date / 2,
            population: pop,
            taxes: BTreeMap::from([(0, 7.0 + serial as f32)]),
            available_ordinances: BTreeSet::from([serial]),
            enacted_ordinances: BTreeSet::new(),
        }
    }

    /// Four large cities. Every city has the same local content: a road along row 10 that reaches both
    /// vertical edges, a road stub from the east edge at row 99, a lot, a zoned patch and neighbour connections.
    fn two_by_two() -> ConversionRequest {
        let tiles: Vec<RegionTile> = [(0, 0), (4, 0), (0, 4), (4, 4)]
            .iter()
            .enumerate()
            .map(|(i, &(x, y))| region_tile(&format!("c{i}"), x, y, 4))
            .collect();
        let plan = plan_block(&tiles, BlockSpec::classic(0, 0)).unwrap();
        let sources = (0..4)
            .map(|i| {
                let mut terrain = TileTerrain::flat(256, 100.0 + i as f32);
                terrain.set_flags(10, 10, 0x4000);
                let road: Vec<(NetType, u16, u16, EdgeMask)> = (0..256)
                    .map(|x| (ROAD, x, 10, EdgeMask::EAST | EdgeMask::WEST))
                    .chain([(ROAD, 255, 99, EdgeMask::EAST)])
                    .collect();
                SourceTile {
                    terrain,
                    state: state(
                        &format!("c{i}"),
                        i as u32 + 1,
                        100_000,
                        25_000,
                        1_000 * (i as u64 + 1),
                        1_000 + i as u32,
                    ),
                    content: TileContent {
                        lots: vec![LotRect { id: 1, x: 20, z: 20, width: 4, depth: 4 }],
                        zone_cells: (0..8).map(|k| (30 + k, 30, 3)).collect(),
                        network_cells: road,
                        neighbor_connections: vec![(0, 5), (255, 5), (100, 0), (100, 255)],
                        ..TileContent::default()
                    },
                    flora: Vec::new(),
                }
            })
            .collect();
        ConversionRequest::new(plan, sources, "Giant")
    }

    #[test]
    fn end_to_end_two_by_two_large_cities() {
        let dir = crate::convert::test_support::tempdir().unwrap();
        let req = two_by_two();
        let out = convert(&StdFs, &req, dir.path(), &OutputMode::Isolated).unwrap();

        // The tile is a valid DBPF holding the 513x513 terrain and the compat stamp.
        let bytes = std::fs::read(&out.tile_path).unwrap();
        assert_eq!(out.tile_path, dir.path().join("City - Giant.sc4"));
        let dbpf = DBPF::read(&mut Cursor::new(&bytes)).unwrap();
        assert!(dbpf.get_entry(&compat_stamp_tgi()).is_some());
        let back = read_tile_terrain_from(&mut Cursor::new(&bytes)).unwrap();
        assert_eq!(back.vertices(), (GIANT_VERTICES, GIANT_VERTICES));
        assert_eq!(out.stitched.altitudes.len(), GIANT_VERTICES * GIANT_VERTICES);
        // City 3 (south-east) owns the far corner.
        assert_eq!(back.altitudes[GIANT_VERTICES * GIANT_VERTICES - 1], 103.0);

        // config.bmp is the 8x8 white bitmap.
        assert_eq!(std::fs::read(&out.config_path).unwrap(), giant_config_bmp(BlockSize::CLASSIC));
        assert_eq!(out.copied_files, 0);

        // Transplant plan: offsets in cells and metres.
        let offsets: Vec<_> = out.transplant.tiles.iter().map(|t| (t.offset_cells, t.offset_metres)).collect();
        assert_eq!(
            offsets,
            vec![
                ((0, 0), (0.0, 0.0)),
                ((256, 0), (4096.0, 0.0)),
                ((0, 256), (0.0, 4096.0)),
                ((256, 256), (4096.0, 4096.0)),
            ]
        );
        assert_eq!(out.transplant.policies.len(), crate::convert::policy::policy_count());

        // Seams: the row-10 road crosses the x = 256 seam in the top and bottom halves; the stub at (255, 99)
        // meets nothing and is a dead end; roads at z = 10 never reach the z seam.
        let crosses: Vec<_> = out
            .seam_actions
            .iter()
            .filter_map(|a| match a {
                SeamAction::CrossSeamDrag { from, to, .. } => Some((*from, *to)),
                SeamAction::DeadEndRedrag { .. } => None,
            })
            .collect();
        assert_eq!(crosses, vec![((255, 10), (256, 10)), ((255, 266), (256, 266))]);
        assert!(out.seam_actions.contains(&SeamAction::DeadEndRedrag { net_type: ROAD, cell: (255, 99) }));
        // The plan the first opening builds joins exactly those two crossings, and the tile carries that plan.
        let joins = vec![(ROAD, (255, 10), (256, 10)), (ROAD, (255, 266), (256, 266))];
        assert_eq!(out.build_plan.seam_drags, joins);
        let saved = crate::convert::build_plan::read_build_plan(&StdFs, &out.tile_path)
            .unwrap()
            .expect("founded sources carry a plan");
        assert_eq!(saved, out.build_plan);
        // The tile also carries the plan as the mod's own record, which the mod reads back in game.
        assert_eq!(plan_attachment_of(&out.tile_path), Some(out.build_plan.encode()));

        // Merged state.
        assert_eq!(out.state.treasury, 4 * 75_000);
        assert_eq!(out.state.date, 1_003);
        assert_eq!(out.state.birth_date, 500);
        assert_eq!(out.state.population, 10_000);
        assert_eq!(out.state.available_ordinances, BTreeSet::from([1, 2, 3, 4]));
        assert_ne!(out.state.city_serial_number, 0);

        // Lots were renumbered and moved; zone counts and neighbour rules hold.
        let lots: Vec<_> = out.snapshot.lots.iter().map(|l| (l.id, l.x, l.z)).collect();
        assert_eq!(lots, vec![(1, 20, 20), (2, 276, 20), (3, 20, 276), (4, 276, 276)]);
        assert_eq!(out.snapshot.zone_counts[&3], 32);
        // Only connections on the giant border survive: 4 cities x 2 outer ones.
        assert_eq!(out.snapshot.neighbor_connections.len(), 8);
        assert!(out.snapshot.neighbor_connections.contains(&(0, 5)));
        assert!(!out.snapshot.neighbor_connections.contains(&(255, 5)));
        assert_eq!(verify_giant_city(&out.snapshot), Ok(()));
    }

    /// An isolated region holds only the giant city, whose `config.bmp` location is (0, 0); the tile's regional
    /// record must sit there too, or the region never matches the city to its location.
    #[test]
    fn an_isolated_giant_city_sits_at_the_origin_of_its_new_region() {
        let mut req = two_by_two();
        let shifted: Vec<RegionTile> = req
            .plan
            .tiles
            .iter()
            .map(|t| RegionTile { tile_x: t.tile.tile_x + 10, tile_y: t.tile.tile_y + 20, ..t.tile.clone() })
            .collect();
        req.plan = plan_block(&shifted, BlockSpec::classic(10, 20)).unwrap();
        let dir = crate::convert::test_support::tempdir().unwrap();
        let out = convert(&StdFs, &req, dir.path(), &OutputMode::Isolated).unwrap();
        let bytes = std::fs::read(&out.tile_path).unwrap();
        let rec = crate::convert::scan::read_regional_record_from(&mut Cursor::new(&bytes)).unwrap();
        assert_eq!((rec.tile_x, rec.tile_y), (0, 0));
    }

    #[test]
    fn sixteen_medium_cities_convert_too() {
        let tiles: Vec<RegionTile> =
            (0..16).map(|i| region_tile(&format!("m{i}"), (i % 4) * 2, (i / 4) * 2, 2)).collect();
        let plan = plan_block(&tiles, BlockSpec::classic(0, 0)).unwrap();
        let sources = (0..16)
            .map(|i| SourceTile {
                terrain: TileTerrain::flat(128, 50.0),
                state: state(&format!("m{i}"), i as u32 + 1, 1, 0, 1, 10),
                content: TileContent {
                    network_cells: vec![(ROAD, 127, 3, EdgeMask::ALL), (ROAD, 0, 3, EdgeMask::ALL)],
                    ..TileContent::default()
                },
                flora: Vec::new(),
            })
            .collect();
        let req = ConversionRequest::new(plan, sources, "Medium");
        let dir = crate::convert::test_support::tempdir().unwrap();
        let out = convert(&StdFs, &req, dir.path(), &OutputMode::Isolated).unwrap();
        // Three inner seams per row, four rows.
        let crosses = out.seam_actions.iter().filter(|a| matches!(a, SeamAction::CrossSeamDrag { .. })).count();
        assert_eq!(crosses, 12);
        assert_eq!(out.state.treasury, 16);
    }

    #[test]
    fn keep_others_copies_the_rest_of_the_region() {
        let src = crate::convert::test_support::tempdir().unwrap();
        std::fs::write(src.path().join("Other.sc4"), b"other city").unwrap();
        std::fs::write(src.path().join("c0.sc4"), b"replaced").unwrap();
        let mut req = two_by_two();
        for t in &mut req.plan.tiles {
            t.tile.path = src.path().join(format!("{}.sc4", t.tile.name));
        }
        std::fs::write(src.path().join("config.bmp"), giant_config_bmp(BlockSize::CLASSIC)).unwrap();
        let dst = crate::convert::test_support::tempdir().unwrap();
        let out = convert(&StdFs, &req, dst.path(), &OutputMode::KeepOthers { source_region: src.path().to_owned() })
            .unwrap();
        assert_eq!(std::fs::read(dst.path().join("Other.sc4")).unwrap(), b"other city");
        assert!(!dst.path().join("c0.sc4").exists());
        assert_eq!(out.tile_path, dst.path().join("City - Giant.sc4"));
        assert!(out.tile_path.is_file());
        assert_eq!(entries(dst.path()), ["City - Giant.sc4", "Other.sc4", "config.bmp"]);
        assert_eq!(out.copied_files, 2);
    }

    /// The sorted names in `dir`.
    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// The game saves a city named N in `City - N.sc4` and saves over that file only when it already holds the
    /// city; the converted tile takes that name, so the giant city's first save replaces it instead of leaving a
    /// second copy of the city in the region.
    #[test]
    fn the_giant_tile_is_named_as_the_game_saves_the_city() {
        let root = crate::convert::test_support::tempdir().unwrap();
        let out_dir = root.path().join("Out");
        let out = convert(&StdFs, &two_by_two(), &out_dir, &OutputMode::Isolated).unwrap();
        assert_eq!(out.tile_path, out_dir.join("City - Giant.sc4"));
        assert_eq!(out.config_path, out_dir.join("config.bmp"));
        assert_eq!(entries(&out_dir), ["City - Giant.sc4", "config.bmp"]);
        assert_eq!(entries(root.path()), ["Out"], "no staging folder is left next to the output");
    }

    /// A folder that already holds files may be a region the player plays; the converter never writes into it.
    #[test]
    fn an_output_folder_that_already_holds_files_is_refused_and_left_as_it_was() {
        let root = crate::convert::test_support::tempdir().unwrap();
        let out_dir = root.path().join("Out");
        std::fs::create_dir(&out_dir).unwrap();
        std::fs::write(out_dir.join("City - Giant.sc4"), b"a city the player saved").unwrap();
        let err = convert(&StdFs, &two_by_two(), &out_dir, &OutputMode::Isolated).unwrap_err();
        assert!(matches!(err, ConversionError::OutputNotEmpty(ref p) if *p == out_dir), "{err:?}");
        assert_eq!(entries(&out_dir), ["City - Giant.sc4"]);
        assert_eq!(std::fs::read(out_dir.join("City - Giant.sc4")).unwrap(), b"a city the player saved");
        assert_eq!(entries(root.path()), ["Out"]);
    }

    /// A reloader that cannot load anything.
    struct Broken;

    impl CityReloader for Broken {
        fn snapshot(
            &self,
            _: &dyn RegionFs,
            _: &Path,
            _: &TransplantPlan,
            _: &[SeamAction],
        ) -> Result<GiantCitySnapshot, ReloadError> {
            Err(ReloadError::Failed("no engine".to_owned()))
        }
    }

    /// The city is written aside and only moved into place once its read-back matches the model, so a city the
    /// game would load differently, or not at all, never shows up as a region the player can open.
    #[test]
    fn a_city_that_fails_its_verification_is_never_published() {
        let root = crate::convert::test_support::tempdir().unwrap();
        let out_dir = root.path().join("Out");
        let err = convert_verified(&StdFs, &two_by_two(), &out_dir, &OutputMode::Isolated, &Broken).unwrap_err();
        assert!(matches!(err, ConversionError::Reload(ReloadError::Failed(_))), "{err:?}");
        assert_eq!(entries(root.path()), Vec::<String>::new());

        let first = crate::convert::test_support::tempdir().unwrap();
        let mut reloaded = convert(&StdFs, &two_by_two(), first.path(), &OutputMode::Isolated).unwrap().snapshot;
        let dropped = *reloaded.seam_links.iter().next().unwrap();
        reloaded.seam_links.remove(&dropped);
        let err =
            convert_verified(&StdFs, &two_by_two(), &out_dir, &OutputMode::Isolated, &Fixed(reloaded)).unwrap_err();
        assert!(
            matches!(err, ConversionError::ReloadDifferences(ref d) if matches!(d[..], [Difference::SeamLink { .. }])),
            "{err:?}"
        );
        assert_eq!(entries(root.path()), Vec::<String>::new());
    }

    /// A region written inside the region it copies would be copied into itself by the next conversion and shows
    /// up in the source folder the game scans.
    #[test]
    fn a_kept_region_is_never_written_inside_its_source() {
        let src = crate::convert::test_support::tempdir().unwrap();
        std::fs::create_dir(src.path().join("sub")).unwrap();
        let mut req = two_by_two();
        for t in &mut req.plan.tiles {
            t.tile.path = src.path().join(format!("{}.sc4", t.tile.name));
        }
        let mode = OutputMode::KeepOthers { source_region: src.path().to_owned() };
        for out_dir in [src.path().join("Giant"), src.path().join("sub").join("..").join("Giant")] {
            let err = convert(&StdFs, &req, &out_dir, &mode).unwrap_err();
            assert!(matches!(err, ConversionError::OutputInsideSource(_)), "{}: {err:?}", out_dir.display());
        }
        assert_eq!(entries(src.path()), ["sub"]);
    }

    /// The city's name is its file's name on every system the game runs on, and the game saves the city back to
    /// the same file only when its own clean-up of the name leaves it as it is.
    #[test]
    fn names_a_city_file_cannot_carry_are_refused_before_anything_is_written() {
        let long = "x".repeat(245);
        let bad = [
            "",
            ".",
            "..",
            "CON",
            "nul",
            "Aux",
            "prn.txt",
            "COM1",
            "lpt9",
            "Com5 .x",
            "a?b",
            "a*b",
            "a<b",
            "a>b",
            "a|b",
            "a\"b",
            "a:b",
            "a/b",
            "a\\b",
            "tab\tname",
            "bell\u{7}",
            "del\u{7f}",
            "ends with a dot.",
            "ends with a space ",
            " starts with a space",
            "two  spaces",
            &long,
        ];
        for name in bad {
            let root = crate::convert::test_support::tempdir().unwrap();
            let mut req = two_by_two();
            req.name = name.to_owned();
            let err = convert(&StdFs, &req, &root.path().join("Out"), &OutputMode::Isolated).unwrap_err();
            assert!(matches!(err, ConversionError::InvalidName(ref n) if n == name), "{name:?}: {err:?}");
            assert_eq!(entries(root.path()), Vec::<String>::new(), "{name:?}");
        }
        for name in ["Giant City", "Console", "COM10", "Nulltown", "São Paulo", "St. Louis", &"x".repeat(244)] {
            assert!(valid_city_name(name), "{name:?}");
        }
    }

    #[test]
    fn mismatched_sources_and_bad_names_are_refused() {
        let dir = crate::convert::test_support::tempdir().unwrap();
        let mut req = two_by_two();
        req.sources.pop();
        assert!(matches!(
            convert(&StdFs, &req, dir.path(), &OutputMode::Isolated),
            Err(ConversionError::SourceCountMismatch { sources: 3, tiles: 4 })
        ));
        let mut req = two_by_two();
        req.name = "../escape".to_owned();
        assert!(matches!(
            convert(&StdFs, &req, dir.path(), &OutputMode::Isolated),
            Err(ConversionError::InvalidName(_))
        ));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn content_outside_its_city_is_refused() {
        let dir = crate::convert::test_support::tempdir().unwrap();
        let mut req = two_by_two();
        req.sources[1].content.network_cells.push((ROAD, 256, 0, EdgeMask::ALL));
        assert!(matches!(
            convert(&StdFs, &req, dir.path(), &OutputMode::Isolated),
            Err(ConversionError::OutsideCity { what: "network piece", x: 256, .. })
        ));
    }

    #[test]
    fn overlapping_lots_in_a_source_fail_verification_before_anything_is_written() {
        let dir = crate::convert::test_support::tempdir().unwrap();
        let mut req = two_by_two();
        req.sources[0].content.lots.push(LotRect { id: 2, x: 22, z: 22, width: 4, depth: 4 });
        let err = convert(&StdFs, &req, dir.path(), &OutputMode::Isolated).unwrap_err();
        assert!(
            matches!(err, ConversionError::Invariants(ref v) if v.contains(&InvariantViolation::LotOverlap { first: 1, second: 2 }))
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// Two cities of the fixture region disagree about a vertex both hold locked under a road.
    fn locked_disagreement() -> ConversionRequest {
        let mut req = two_by_two();
        req.sources[0].terrain.set_altitude(256, 10, 100.0);
        req.sources[0].terrain.set_flags(256, 10, 0x4000);
        req.sources[1].terrain.set_altitude(0, 10, 105.0);
        req.sources[1].terrain.set_flags(0, 10, 0x4000);
        req
    }

    #[test]
    fn locked_vs_locked_seam_disagreement_is_refused() {
        let dir = crate::convert::test_support::tempdir().unwrap();
        let err = convert(&StdFs, &locked_disagreement(), dir.path(), &OutputMode::Isolated).unwrap_err();
        let ConversionError::SeamConflicts(found) = err else { panic!("expected SeamConflicts, got {err:?}") };
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].x, found[0].z), (256, 10));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// Behaviour: where one city has a road on the shared edge and its neighbour has nothing there, the edge keeps
    /// the altitude of the road's city instead of the two cities' mean; the hold leaves no lock behind, the locks the
    /// saves hold are kept, and the marks lots and networks leave on the ground are cleared.
    /// Why: the game builds the road again on the ground it stood on, so moving that ground would tilt it; the giant
    /// city has none of the objects until the game builds them, and setting their marks is the game's job.
    #[test]
    fn ground_under_a_citys_objects_is_held_on_the_seam() {
        let dir = crate::convert::test_support::tempdir().unwrap();
        let mut req = two_by_two();
        req.sources[0].terrain.set_flags(20, 20, OBJECT_COVER_FLAGS);
        let out = convert(&StdFs, &req, dir.path(), &OutputMode::Isolated).unwrap();
        let giant = &out.stitched;
        let at = |x: usize, z: usize| z * giant.vertices_x + x;
        // c0's road ends at cell (255, 99), on its east edge; c1 (one metre higher) has nothing at (0, 99).
        assert_eq!(giant.altitudes[at(256, 99)], 100.0);
        assert_eq!(giant.altitudes[at(256, 100)], 100.0);
        assert_eq!(giant.altitudes[at(256, 98)], 100.5, "free ground on the seam takes the mean");
        assert_eq!(giant.flags[at(256, 99)] & LOCKED_FLAG, 0);
        assert_ne!(giant.flags[at(10, 10)] & LOCKED_FLAG, 0, "the lock c0's save holds");
        assert!(giant.flags.iter().all(|f| f & OBJECT_COVER_FLAGS == 0));
        let written = read_tile_terrain(&StdFs, &out.tile_path).unwrap();
        assert_eq!(written.flags, giant.flags);
    }

    #[test]
    fn unlocked_seam_disagreements_are_only_reported() {
        let dir = crate::convert::test_support::tempdir().unwrap();
        let out = convert(&StdFs, &two_by_two(), dir.path(), &OutputMode::Isolated).unwrap();
        assert!(!out.stitched.conflicts.is_empty());
        assert!(out.stitched.conflicts.iter().all(|c| !c.both_locked));
    }

    /// A reloader that reports a fixed city, whatever it is asked to load.
    struct Fixed(GiantCitySnapshot);

    impl CityReloader for Fixed {
        fn snapshot(
            &self,
            _: &dyn RegionFs,
            _: &Path,
            _: &TransplantPlan,
            _: &[SeamAction],
        ) -> Result<GiantCitySnapshot, ReloadError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn convert_verified_with_faithful_reloader_has_no_differences() {
        let first = crate::convert::test_support::tempdir().unwrap();
        let expected = convert(&StdFs, &two_by_two(), first.path(), &OutputMode::Isolated).unwrap().snapshot;
        let dir = crate::convert::test_support::tempdir().unwrap();
        let mut reloaded = expected.clone();
        // The engine numbers lots its own way.
        reloaded.lots.iter_mut().for_each(|l| l.id += 100);
        for cell in reloaded.lot_grid.iter_mut().flatten() {
            *cell += 100;
        }
        let out = convert_verified(&StdFs, &two_by_two(), dir.path(), &OutputMode::Isolated, &Fixed(reloaded)).unwrap();
        assert!(out.reload_differences.is_empty(), "{:?}", out.reload_differences);
    }

    #[test]
    fn keep_others_matches_replaced_paths_after_canonicalize() {
        let src = crate::convert::test_support::tempdir().unwrap();
        for name in ["c0", "c1", "c2", "c3", "Other"] {
            std::fs::write(src.path().join(format!("{name}.sc4")), name).unwrap();
        }
        std::fs::write(src.path().join("config.bmp"), giant_config_bmp(BlockSize::CLASSIC)).unwrap();
        let mut req = two_by_two();
        for t in &mut req.plan.tiles {
            t.tile.path = src.path().join(format!("{}.sc4", t.tile.name));
        }
        // The scan reported the first city through a roundabout spelling.
        req.plan.tiles[0].tile.path = src.path().join("sub").join("..").join(".").join("c0.sc4");
        std::fs::create_dir(src.path().join("sub")).unwrap();
        let dst = crate::convert::test_support::tempdir().unwrap();
        convert(&StdFs, &req, dst.path(), &OutputMode::KeepOthers { source_region: src.path().to_owned() }).unwrap();
        assert!(!dst.path().join("c0.sc4").exists());
        assert!(dst.path().join("Other.sc4").exists());
    }

    #[test]
    fn keep_others_copies_subdirectories_recursively() {
        let src = crate::convert::test_support::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("Thumbnails").join("deep")).unwrap();
        std::fs::write(src.path().join("Thumbnails").join("deep").join("a.png"), b"png").unwrap();
        std::fs::write(src.path().join("Other.sc4"), b"other").unwrap();
        let mut req = two_by_two();
        for t in &mut req.plan.tiles {
            t.tile.path = src.path().join(format!("{}.sc4", t.tile.name));
        }
        let dst = crate::convert::test_support::tempdir().unwrap();
        let out = convert(&StdFs, &req, dst.path(), &OutputMode::KeepOthers { source_region: src.path().to_owned() })
            .unwrap();
        assert_eq!(std::fs::read(dst.path().join("Thumbnails").join("deep").join("a.png")).unwrap(), b"png");
        assert_eq!(out.copied_files, 2);
    }

    /// A link in the source region may point anywhere, the region itself included: following a linked folder would
    /// copy files that are not the region's, or never end. A linked file is copied as the file it names.
    #[cfg(unix)]
    #[test]
    fn keep_others_never_follows_linked_folders() {
        let src = crate::convert::test_support::tempdir().unwrap();
        let elsewhere = crate::convert::test_support::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("private.txt"), b"not the region's").unwrap();
        std::fs::write(elsewhere.path().join("other.sc4"), b"linked city").unwrap();
        std::fs::create_dir(src.path().join("Thumbnails")).unwrap();
        std::fs::write(src.path().join("Thumbnails").join("a.png"), b"png").unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), src.path().join("Linked")).unwrap();
        std::os::unix::fs::symlink(src.path(), src.path().join("Thumbnails").join("loop")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("other.sc4"), src.path().join("Other.sc4")).unwrap();
        let mut req = two_by_two();
        for t in &mut req.plan.tiles {
            t.tile.path = src.path().join(format!("{}.sc4", t.tile.name));
        }
        let root = crate::convert::test_support::tempdir().unwrap();
        let out_dir = root.path().join("Out");
        let out =
            convert(&StdFs, &req, &out_dir, &OutputMode::KeepOthers { source_region: src.path().to_owned() }).unwrap();
        assert_eq!(entries(&out_dir), ["City - Giant.sc4", "Other.sc4", "Thumbnails"]);
        assert_eq!(entries(&out_dir.join("Thumbnails")), ["a.png"]);
        assert_eq!(std::fs::read(out_dir.join("Other.sc4")).unwrap(), b"linked city");
        assert_eq!(out.copied_files, 2);
    }

    #[test]
    fn giant_name_equal_to_a_kept_file_is_refused() {
        let src = crate::convert::test_support::tempdir().unwrap();
        std::fs::write(src.path().join("City - Other.sc4"), b"other city").unwrap();
        let mut req = two_by_two();
        for t in &mut req.plan.tiles {
            t.tile.path = src.path().join(format!("{}.sc4", t.tile.name));
        }
        req.name = "other".to_owned();
        let dst = crate::convert::test_support::tempdir().unwrap();
        let err = convert(&StdFs, &req, dst.path(), &OutputMode::KeepOthers { source_region: src.path().to_owned() });
        assert!(matches!(err, Err(ConversionError::NameCollision(ref n)) if n == "City - other.sc4"), "{err:?}");
        assert_eq!(std::fs::read_dir(dst.path()).unwrap().count(), 0);
        assert_eq!(std::fs::read(src.path().join("City - Other.sc4")).unwrap(), b"other city");
    }

    #[test]
    fn a_giant_name_equal_to_a_replaced_city_is_fine() {
        let src = crate::convert::test_support::tempdir().unwrap();
        let mut req = two_by_two();
        for t in &mut req.plan.tiles {
            t.tile.path = src.path().join(format!("City - {}.sc4", t.tile.name));
            std::fs::write(&t.tile.path, b"old").unwrap();
        }
        req.name = "c0".to_owned();
        let dst = crate::convert::test_support::tempdir().unwrap();
        convert(&StdFs, &req, dst.path(), &OutputMode::KeepOthers { source_region: src.path().to_owned() }).unwrap();
        assert_ne!(std::fs::read(dst.path().join("City - c0.sc4")).unwrap(), b"old");
        assert_eq!(entries(dst.path()), ["City - c0.sc4"]);
    }

    /// Two small cities side by side, flat at `west` and `east` metres, with the given trees.
    fn side_by_side(west: f32, east: f32, trees: [Vec<FloraTree>; 2]) -> ConversionRequest {
        let tiles = [region_tile("west", 0, 0, 1), region_tile("east", 1, 0, 1)];
        let plan = plan_block(&tiles, BlockSpec::new(0, 0, BlockSize::new(2, 1).unwrap())).unwrap();
        let sources = [west, east]
            .into_iter()
            .zip(trees)
            .enumerate()
            .map(|(i, (altitude, flora))| SourceTile {
                terrain: TileTerrain::flat(64, altitude),
                state: state(&tiles[i].name, i as u32 + 1, 1, 0, 1, 10),
                content: TileContent::default(),
                flora,
            })
            .collect();
        ConversionRequest::new(plan, sources, "Giant")
    }

    /// The largest altitude step between two neighbouring vertices of a row.
    fn steepest_step(t: &StitchedTerrain) -> f32 {
        let row = |z: usize| &t.altitudes[z * t.vertices_x..(z + 1) * t.vertices_x];
        (0..t.vertices_z).flat_map(|z| row(z).windows(2).map(|p| (p[1] - p[0]).abs())).fold(0.0, f32::max)
    }

    /// Two cities that never agreed on their shared edge leave a 40 m wall when the seam is only averaged; the
    /// converter softens it into a slope, and writes that ground, while neighbours that agree stay bit-exact.
    #[test]
    fn abrupt_seams_are_feathered_and_reconciled_ones_kept() {
        let dir = crate::convert::test_support::tempdir().unwrap();
        let req = side_by_side(270.0, 310.0, [Vec::new(), Vec::new()]);
        let out = convert(&StdFs, &req, dir.path(), &OutputMode::Isolated).unwrap();
        assert!(out.feathered_vertices > 0);
        assert!(steepest_step(&out.stitched) <= 3.0, "steepest step {}", steepest_step(&out.stitched));
        assert_eq!(out.stitched.altitudes[30 * out.stitched.vertices_x + 64], 290.0);
        let written = read_tile_terrain_from(&mut Cursor::new(std::fs::read(&out.tile_path).unwrap())).unwrap();
        assert_eq!(written.altitudes, out.stitched.altitudes);
        assert_eq!(out.snapshot.terrain, Some(TerrainSummary::of(&out.stitched)));

        let dir = crate::convert::test_support::tempdir().unwrap();
        let req = side_by_side(270.0, 270.4, [Vec::new(), Vec::new()]);
        let out = convert(&StdFs, &req, dir.path(), &OutputMode::Isolated).unwrap();
        assert_eq!(out.feathered_vertices, 0);
        let terrains: Vec<TileTerrain> = req.sources.iter().map(|s| s.terrain.clone()).collect();
        assert_eq!(out.stitched, stitch(&req.plan, &terrains).unwrap());
    }

    /// Every tree of every source city reaches the giant city, shifted with its city; a tree on ground the seam
    /// feathering moved is planted on the new ground, one elsewhere keeps its height bit-exact.
    #[test]
    fn trees_move_with_their_city_and_follow_the_feathered_ground() {
        let west = vec![FloraTree::new(11, [1000.0, 270.0, 488.0]), FloraTree::new(12, [8.0, 270.0, 8.0])];
        let east = vec![FloraTree::new(21, [8.0, 311.5, 488.0]), FloraTree::new(22, [1000.0, 310.0, 1000.0])];
        let dir = crate::convert::test_support::tempdir().unwrap();
        let req = side_by_side(270.0, 310.0, [west, east]);
        let out = convert(&StdFs, &req, dir.path(), &OutputMode::Isolated).unwrap();
        let positions: Vec<[f32; 3]> = out.flora.iter().map(|t| t.position).collect();
        let types: Vec<u32> = out.flora.iter().map(|t| t.flora_type).collect();
        assert_eq!(types, [11, 12, 21, 22]);
        let t = &out.stitched;
        let ground = |x: f32, z: f32| ground_altitude(&t.altitudes, (t.vertices_x, t.vertices_z), x, z);
        // Near the seam: on the new ground, at the same height above it.
        assert_eq!([positions[0][0], positions[0][2]], [1000.0, 488.0]);
        assert!((positions[0][1] - ground(1000.0, 488.0)).abs() < 1e-3);
        assert!(positions[0][1] - 270.0 > 1.0, "the ground under the tree rose, {}", positions[0][1]);
        assert_eq!([positions[2][0], positions[2][2]], [1032.0, 488.0]);
        assert!((positions[2][1] - (ground(1032.0, 488.0) + 1.5)).abs() < 1e-3);
        assert!(positions[2][1] < 310.0, "the ground under the tree sank, {}", positions[2][1]);
        // Far from it: shifted only.
        assert_eq!(positions[1], [8.0, 270.0, 8.0]);
        assert_eq!(positions[3], [2024.0, 310.0, 1000.0]);

        assert_eq!(out.snapshot.flora, Some(FloraSummary::of(&out.flora)));
        let bytes = std::fs::read(&out.tile_path).unwrap();
        let dbpf = DBPF::read(&mut Cursor::new(&bytes)).unwrap();
        assert_eq!(read_flora_from(&dbpf, &mut Cursor::new(&bytes)).unwrap(), out.flora);
    }

    /// The build plan the giant city's tile carries as the `giant_city` mod's chunked attachment, as the mod reads it
    /// in game; `None` when the tile has no record of the mod.
    fn plan_attachment_of(path: &Path) -> Option<Vec<u8>> {
        use crate::convert::compat::{BUILD_PLAN, RECORD_TYPE, decode_mod_record, record_key};
        use crate::convert::stitch::GIANT_MOD_ID;
        use avenue_mod_api::Holder;
        let bytes = std::fs::read(path).unwrap();
        let dbpf = DBPF::read(&mut Cursor::new(&bytes)).unwrap();
        let key = avenue_dbpf::dbpf::TGI { type_id: RECORD_TYPE, group_id: 0, instance_id: record_key(GIANT_MOD_ID) };
        let raw = dbpf.read_entry(&mut Cursor::new(&bytes), dbpf.get_entry(&key)?).unwrap();
        let (id, _, attachments) = decode_mod_record(&raw).unwrap();
        assert_eq!(id, GIANT_MOD_ID);
        let mut host = avenue_mod_api::testing::TestHost::new();
        for a in attachments {
            assert_eq!((a.holder, a.id), (crate::convert::compat::HOLDER_CITY, 0));
            host.seed_attachment(Holder::City, &a.name, &a.bytes);
        }
        BUILD_PLAN.get(&host, Holder::City)
    }

    /// Every file of the folder `dir` of `fs` and its subfolders, as (path relative to `dir`, bytes), sorted.
    fn tree_of(fs: &dyn RegionFs, dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        let mut pending = vec![dir.to_owned()];
        while let Some(at) = pending.pop() {
            for e in fs.list(&at).unwrap() {
                match e.kind {
                    EntryKind::Dir => pending.push(e.path),
                    _ => out.push((
                        e.path.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"),
                        fs.read(&e.path).unwrap(),
                    )),
                }
            }
        }
        out.sort();
        out
    }

    /// The converter writes the same region, byte for byte, into memory as onto the disk: the wasm32 job, which
    /// only has memory, converts exactly as the native tool does, and twice in a row gives the same bytes.
    #[test]
    fn a_conversion_in_memory_writes_the_same_bytes_as_on_disk() {
        let src = crate::convert::test_support::tempdir().unwrap();
        let mem = crate::convert::fs::MemFs::new();
        let mut on_disk = two_by_two();
        let mut in_memory = two_by_two();
        for (d, m) in on_disk.plan.tiles.iter_mut().zip(&mut in_memory.plan.tiles) {
            d.tile.path = src.path().join(format!("{}.sc4", d.tile.name));
            m.tile.path = PathBuf::from(format!("/region/{}.sc4", m.tile.name));
            std::fs::write(&d.tile.path, b"replaced").unwrap();
            mem.insert(&m.tile.path, b"replaced".to_vec());
        }
        for (name, bytes) in
            [("Other.sc4", b"other city".to_vec()), ("config.bmp", giant_config_bmp(BlockSize::CLASSIC))]
        {
            std::fs::write(src.path().join(name), &bytes).unwrap();
            mem.insert(Path::new("/region").join(name), bytes);
        }
        let dst = crate::convert::test_support::tempdir().unwrap();
        let disk =
            convert(&StdFs, &on_disk, dst.path(), &OutputMode::KeepOthers { source_region: src.path().to_owned() })
                .unwrap();
        let keep = OutputMode::KeepOthers { source_region: PathBuf::from("/region") };
        let memory = convert(&mem, &in_memory, Path::new("/out"), &keep).unwrap();
        assert_eq!(memory.tile_path, Path::new("/out/City - Giant.sc4"));
        assert_eq!(memory.copied_files, disk.copied_files);
        assert_eq!(memory.build_plan, disk.build_plan);
        let written = tree_of(&mem, Path::new("/out"));
        assert_eq!(written, tree_of(&StdFs, dst.path()));
        assert_eq!(
            written.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["City - Giant.sc4", "Other.sc4", "config.bmp"]
        );
        // No staging folder is left behind, and the source region is untouched.
        assert!(mem.paths().iter().all(|p| p.starts_with("/out") || p.starts_with("/region") || p == Path::new("/")));
        assert_eq!(mem.read(Path::new("/region/c0.sc4")).unwrap(), b"replaced");

        let again = crate::convert::fs::MemFs::new();
        for (path, bytes) in mem.files_under(Path::new("/region")) {
            again.insert(Path::new("/region").join(path), bytes);
        }
        convert(&again, &in_memory, Path::new("/out"), &keep).unwrap();
        assert_eq!(tree_of(&again, Path::new("/out")), written);
    }
}
