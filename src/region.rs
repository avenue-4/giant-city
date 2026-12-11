//! One conversion of a region: the block to merge, its source cities, the verified conversion and its report.
//!
//! The same run serves the command line (`avenue mod run giant_city convert ...`, see [`crate::cli`]) and the
//! region view's Mega City button (see [`crate::mega_city`]); both hand it to a long job ([`crate::job`]), which
//! runs it over the region the job received.
//!
//! The written city is read back by [`RegionReloader`] from the files alone, independently of the converter's
//! in-memory model, and the converted region is only published when both agree.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};

use crate::convert::build_plan::{BuildPlan, read_build_plan};
use crate::convert::config_bmp::{BmpError, read_locations, region_size_of_file};
use crate::convert::driver::{
    ConversionError, ConversionOutput, ConversionRequest, OutputMode, SourceTile, TileContent, TransplantPlan,
    convert_verified, lies_within, valid_city_name,
};
use crate::convert::flora::{FloraSummary, read_flora};
use crate::convert::fs::{EntryKind, RegionFs};
use crate::convert::scan::{
    BlockError, BlockPlan, BlockSize, BlockSpec, CELLS_PER_REGION_CELL, RegionTile, ScanError, plan_block,
    read_regional_record_from, read_tile, scan_region_dir,
};
use crate::convert::seam::{EdgeMask, NetType, SeamAction, SeamLayout};
use crate::convert::source::{SourceError, read_source_tile};
use crate::convert::state::{MergedCityState, SourceCityState};
use crate::convert::stitch::{StitchedTerrain, TileTerrain, compat_stamp_tgi, read_tile_terrain};
use crate::convert::verify::{CityReloader, Difference, GiantCitySnapshot, LotRect, ReloadError, TerrainSummary};

/// The name of the giant city when none is given.
pub const DEFAULT_NAME: &str = "Giant City";

/// The most region units a side of a city may span: the engine's largest city side over 64 cells a unit.
pub const MAX_REGION_UNITS: i32 = 16;

/// Which block of the region becomes the giant city.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlockChoice {
    /// The classic 8×8 region units.
    #[default]
    Classic,
    /// A block of `width` × `height` region units.
    Units {
        /// Region units along x.
        width: i32,
        /// Region units along y.
        height: i32,
    },
    /// The whole region, as large as its `config.bmp`.
    FullRegion,
}

/// What to convert and how.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvertRequest {
    /// The region unit of the block's top-left corner; found from the cities when absent.
    pub origin: Option<(i32, i32)>,
    /// The block's size.
    pub block: BlockChoice,
    /// The giant city's name; its file is `City - <name>.sc4`.
    pub name: String,
    /// Copy the region's other cities next to the giant city.
    pub keep_others: bool,
    /// Accept region units of the block that no city covers (their terrain is left flat).
    pub allow_empty: bool,
}

impl Default for ConvertRequest {
    fn default() -> Self {
        Self {
            origin: None,
            block: BlockChoice::Classic,
            name: DEFAULT_NAME.to_owned(),
            keep_others: false,
            allow_empty: false,
        }
    }
}

/// One cell of a city's transport network, as the game's city-file reader gives it: the cell, the network kind in
/// the game's numbering, and the sides it connects to (bit 0 west, 1 north, 2 east, 3 south).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetworkCell {
    /// The cell's column, from the west edge.
    pub x: u32,
    /// The cell's row, from the north edge.
    pub z: u32,
    /// The network kind, as the game numbers it.
    pub network: u8,
    /// The sides it connects to: bit 0 west, 1 north, 2 east, 3 south.
    pub edges: u8,
}

impl NetworkCell {
    /// The piece as the converter keeps it; `None` for a cell beyond the largest city.
    pub fn piece(self) -> Option<(NetType, u16, u16, EdgeMask)> {
        let (x, z) = (u16::try_from(self.x).ok()?, u16::try_from(self.z).ok()?);
        let side = |bit: u8, mask: EdgeMask| if self.edges & bit != 0 { mask.bits() } else { 0 };
        let bits =
            side(1, EdgeMask::WEST) | side(2, EdgeMask::NORTH) | side(4, EdgeMask::EAST) | side(8, EdgeMask::SOUTH);
        Some((NetType(self.network), x, z, EdgeMask::from_bits(bits)))
    }
}

/// The network cells of the region's city files, by file name, as the host read them for the job.
pub type NetworkCells = Vec<(String, Vec<NetworkCell>)>;

/// Why a conversion failed.
#[derive(Debug)]
pub enum RunError {
    /// The request itself is wrong.
    Usage(String),
    /// The region folder cannot be read.
    Scan(ScanError),
    /// The chosen block cannot become one city.
    Block(BlockError),
    /// No block, or more than one, matches the request.
    NoBlock(String),
    /// A source city cannot be read.
    Source {
        /// The source city's file.
        path: PathBuf,
        /// Why it cannot be read.
        source: SourceError,
    },
    /// The region's `config.bmp` cannot be used.
    Bitmap(BmpError),
    /// The conversion failed.
    Conversion(ConversionError),
    /// The city read back differs from the converter's model.
    ReloadDifferences(Vec<Difference>),
    /// A file could not be read or written.
    Io(io::Error),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) | Self::NoBlock(message) => f.write_str(message),
            Self::Scan(e) => fmt::Display::fmt(e, f),
            Self::Block(e) => write!(f, "the block cannot become one giant city: {e}"),
            Self::Source { path, source } => write!(f, "cannot read the source city {}: {source}", path.display()),
            Self::Bitmap(e) => write!(f, "the region's config.bmp cannot be used: {e}"),
            Self::Conversion(e) => fmt::Display::fmt(e, f),
            Self::ReloadDifferences(d) => {
                write!(
                    f,
                    "the city read back differs from the converter's model in {} way(s), the first: {:?}",
                    d.len(),
                    d[0]
                )
            }
            Self::Io(e) => write!(f, "I/O error: {e}"),
        }
    }
}

impl std::error::Error for RunError {}

impl From<ScanError> for RunError {
    fn from(e: ScanError) -> Self {
        Self::Scan(e)
    }
}

impl From<BlockError> for RunError {
    fn from(e: BlockError) -> Self {
        Self::Block(e)
    }
}

impl From<BmpError> for RunError {
    fn from(e: BmpError) -> Self {
        Self::Bitmap(e)
    }
}

impl From<io::Error> for RunError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<ConversionError> for RunError {
    fn from(e: ConversionError) -> Self {
        match e {
            ConversionError::ReloadDifferences(d) => Self::ReloadDifferences(d),
            other => Self::Conversion(other),
        }
    }
}

/// What a successful run wrote.
#[derive(Debug)]
pub struct RunReport {
    /// Where the block lies in the source region.
    pub spec: BlockSpec,
    /// How many source cities were merged.
    pub sources: usize,
    /// `.sc4` files of the region that are not cities.
    pub skipped: usize,
    /// What the converter wrote.
    pub output: ConversionOutput,
}

impl fmt::Display for RunReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (s, o) = (&self.spec, &self.output);
        let (cells_x, cells_z) = s.size.cells();
        writeln!(
            f,
            "giant city of {}x{} region units ({cells_x}x{cells_z} cells) at ({}, {}) from {} cities",
            s.size.width(),
            s.size.height(),
            s.origin_x,
            s.origin_y,
            self.sources
        )?;
        writeln!(f, "city: {}", o.tile_path.display())?;
        writeln!(f, "config.bmp: {}", o.config_path.display())?;
        write!(
            f,
            "{} seam actions, {} averaged seam vertices, {} smoothed seam vertices, {} trees, {} files copied, {} \
             non-city files skipped",
            o.seam_actions.len(),
            o.stitched.conflicts.len(),
            o.feathered_vertices,
            o.flora.len(),
            o.copied_files,
            self.skipped
        )
    }
}

/// Checks a request before anything is read: a name that can name a city file.
///
/// # Errors
/// [`RunError::Usage`] naming what is wrong.
pub fn check_request(request: &ConvertRequest) -> Result<(), RunError> {
    if !valid_city_name(&request.name) {
        return Err(RunError::Usage(format!(
            "{:?} cannot name a city file: it must not be empty, a device name such as CON or COM1, hold / \\ : * ? \
             \" < > | or control characters, start or end with a space, end with a dot or hold two spaces in a row",
            request.name
        )));
    }
    if let BlockChoice::Units { width, height } = request.block
        && !((1..=MAX_REGION_UNITS).contains(&width) && (1..=MAX_REGION_UNITS).contains(&height))
    {
        return Err(RunError::Usage(format!(
            "a city side spans at most {MAX_REGION_UNITS} region units, not {width}x{height}"
        )));
    }
    if request.block == BlockChoice::FullRegion && request.origin.is_some() {
        return Err(RunError::Usage("the whole region starts at its corner; an origin cannot be given".to_owned()));
    }
    Ok(())
}

/// The pieces the host read for the city file at `path`, if it read any.
fn host_pieces(cells: &NetworkCells, path: &Path) -> Option<Vec<(NetType, u16, u16, EdgeMask)>> {
    let name = path.file_name()?.to_str()?;
    let (_, list) = cells.iter().find(|(file, _)| file == name)?;
    Some(list.iter().filter_map(|c| c.piece()).collect())
}

/// Reads one source city. A city the game saved is read from the game's own records; its network pieces are the
/// ones the host read with the game's network classes, when it gave them for the city's file. A city that was never founded and carries
/// no converter records contributes only its terrain and its trees: an empty city with no treasury, population or
/// content.
fn read_source(fs: &dyn RegionFs, tile: &RegionTile, cells: &NetworkCells) -> Result<SourceTile, RunError> {
    let source_error = |source| RunError::Source { path: tile.path.clone(), source };
    match read_source_tile(fs, &tile.path) {
        Err(SourceError::MissingRecord(_)) if !tile.established => {
            let terrain = read_tile_terrain(fs, &tile.path).map_err(|e| source_error(e.into()))?;
            let flora = read_flora(fs, &tile.path).map_err(|e| source_error(e.into()))?;
            Ok(SourceTile { terrain, state: unfounded_state(&tile.name), content: TileContent::default(), flora })
        }
        Ok(mut source) => {
            if let Some(pieces) = host_pieces(cells, &tile.path) {
                source.content.network_cells = pieces;
            }
            Ok(source)
        }
        Err(e) => Err(source_error(e)),
    }
}

/// The city-wide state of a city that was never founded.
fn unfounded_state(name: &str) -> SourceCityState {
    SourceCityState {
        name: name.to_owned(),
        city_serial_number: 0,
        funds: 0,
        outstanding_bond_principal: 0,
        date: 0,
        birth_date: 0,
        population: 0,
        taxes: BTreeMap::default(),
        available_ordinances: BTreeSet::new(),
        enacted_ordinances: BTreeSet::new(),
    }
}

/// The size of the region at `dir` from its `config.bmp`, or `None` when it has none.
fn region_size(fs: &dyn RegionFs, dir: &Path) -> Result<Option<BlockSize>, RunError> {
    let config = dir.join("config.bmp");
    if fs.kind(&config) != Some(EntryKind::File) {
        return Ok(None);
    }
    Ok(Some(region_size_of_file(fs, &config)?))
}

/// The block to convert: the whole region, the block at the given origin, or the only block of the asked size
/// whose region units the cities cover.
fn choose_block(
    fs: &dyn RegionFs,
    region_dir: &Path,
    request: &ConvertRequest,
    tiles: &[RegionTile],
) -> Result<BlockPlan, RunError> {
    let region = region_size(fs, region_dir)?;
    let size = match request.block {
        BlockChoice::Classic => BlockSize::CLASSIC,
        BlockChoice::Units { width, height } => BlockSize::new(width, height)?,
        BlockChoice::FullRegion => {
            let region = region.ok_or_else(|| {
                RunError::NoBlock("the whole region needs the region's config.bmp, and the region has none".to_owned())
            })?;
            return Ok(plan_block(tiles, BlockSpec::full_region(region).with_allow_empty(request.allow_empty))?);
        }
    };
    let fits = |spec: &BlockSpec| region.is_none_or(|r| spec.fits_region(r));
    if let Some((x, y)) = request.origin {
        let spec = BlockSpec::new(x, y, size).with_allow_empty(request.allow_empty);
        if !fits(&spec) {
            return Err(RunError::NoBlock(format!(
                "the block of {}x{} units at ({x}, {y}) does not fit the region",
                size.width(),
                size.height()
            )));
        }
        return Ok(plan_block(tiles, spec)?);
    }
    // A covered block starts at the corner of a city, so only those corners are tried.
    let corners: BTreeSet<(i32, i32)> = tiles.iter().map(|t| (t.tile_y, t.tile_x)).collect();
    let mut plans: Vec<BlockPlan> = corners
        .into_iter()
        .map(|(y, x)| BlockSpec::new(x, y, size).with_allow_empty(request.allow_empty))
        .filter(fits)
        .filter_map(|spec| plan_block(tiles, spec).ok())
        .collect();
    match plans.len() {
        1 => Ok(plans.remove(0)),
        0 => Err(RunError::NoBlock(format!(
            "no block of {}x{} region units is covered by the region's cities",
            size.width(),
            size.height()
        ))),
        n => {
            let at: Vec<String> =
                plans.iter().take(8).map(|p| format!("{},{}", p.spec.origin_x, p.spec.origin_y)).collect();
            Err(RunError::NoBlock(format!(
                "{n} blocks of {}x{} region units are covered; choose one with --origin X,Y (for instance {})",
                size.width(),
                size.height(),
                at.join(" ")
            )))
        }
    }
}

/// Converts the block `request` names of the region at `region_dir` of `fs` into one giant city written to
/// `out_dir`, read back and verified before it is published. `cells` are the network cells the host read from the
/// region's founded cities; `job` names the staging folder; `host_version` is the version the compatibility stamp
/// names (the mod's own when empty).
///
/// # Errors
/// Why the region cannot be converted; nothing is published then.
pub fn run(
    fs: &dyn RegionFs,
    region_dir: &Path,
    out_dir: &Path,
    request: &ConvertRequest,
    cells: &NetworkCells,
    job: u32,
    host_version: &str,
) -> Result<RunReport, RunError> {
    check_request(request)?;
    if lies_within(fs, out_dir, region_dir)? || lies_within(fs, region_dir, out_dir)? {
        return Err(RunError::Usage(
            "the output folder must lie outside the source region folder and must not hold it".to_owned(),
        ));
    }
    let scan = scan_region_dir(fs, region_dir)?;
    let plan = choose_block(fs, region_dir, request, &scan.tiles)?;
    let spec = plan.spec;
    let sources = plan.tiles.iter().map(|t| read_source(fs, &t.tile, cells)).collect::<Result<Vec<_>, _>>()?;
    let req = ConversionRequest::new(plan, sources, request.name.clone()).with_host_version(host_version).with_job(job);
    let mode = if request.keep_others {
        OutputMode::KeepOthers { source_region: region_dir.to_owned() }
    } else {
        OutputMode::Isolated
    };
    let output = convert_verified(fs, &req, out_dir, &mode, &RegionReloader { cells: cells.clone() })?;
    Ok(RunReport { spec, sources: req.sources.len(), skipped: scan.skipped.len(), output })
}

/// Reads a converted giant city back from its files alone, independently of the converter's in-memory model:
///
/// * the tile's regional record gives where the city sits and its size, which must be one the engine accepts;
/// * the region's `config.bmp` must place a city of exactly that rectangle at that corner, and a city larger than
///   the original game's must carry the compatibility stamp (an original-sized one must not);
/// * the terrain comes from the tile's terrain records;
/// * the lots, zones and network pieces come from the tile's build plan, each of which must lie inside the city;
/// * the neighbour connections and the city-wide state are read again from the source saves and moved by the
///   transplant's offsets; the plan and the regional record must carry the merged name, treasury and population.
#[derive(Clone, Debug, Default)]
pub struct RegionReloader {
    /// The network cells the host read from the source cities.
    pub cells: NetworkCells,
}

fn failed(message: impl fmt::Display) -> ReloadError {
    ReloadError::Failed(message.to_string())
}

impl RegionReloader {
    /// Checks that the region in the tile's folder places the tile, as the game would when opening it.
    fn check_region_places(fs: &dyn RegionFs, tile: &Path, giant: &RegionTile) -> Result<(), ReloadError> {
        let (w, h) = (giant.size_x, giant.size_y);
        if !(1..=MAX_REGION_UNITS).contains(&w) || !(1..=MAX_REGION_UNITS).contains(&h) {
            return Err(failed(format!("the region refuses a city of {w}x{h} region units")));
        }
        let config = tile.with_file_name("config.bmp");
        let locations = read_locations(&fs.read(&config)?)
            .map_err(|e| failed(format!("{} is not a bitmap the game reads: {e}", config.display())))?;
        let want = (giant.tile_x, giant.tile_y, giant.size_x, giant.size_y);
        if !locations.iter().any(|l| (l.x, l.y, l.size.width(), l.size.height()) == want) {
            return Err(failed(format!(
                "{} places no city of {}x{} units at ({}, {})",
                config.display(),
                want.2,
                want.3,
                want.0,
                want.1
            )));
        }
        let bytes = fs.read(tile)?;
        let dbpf = avenue_dbpf::dbpf::DBPF::read(&mut Cursor::new(&bytes)).map_err(failed)?;
        let stamped = dbpf.get_entry(&compat_stamp_tgi()).is_some();
        let size = BlockSize::new(giant.size_x, giant.size_y).map_err(failed)?;
        if stamped != size.needs_giant_city_mod() {
            return Err(failed(format!(
                "{}: a city of {}x{} units {} the giant_city compatibility stamp",
                tile.display(),
                want.2,
                want.3,
                if stamped { "must not carry" } else { "must carry" }
            )));
        }
        Ok(())
    }

    /// Puts the lots, zoned cells and network pieces of the tile's build `plan` into `snap`, each of which must lie
    /// inside the giant city.
    fn fill_from_plan(snap: &mut GiantCitySnapshot, plan: &BuildPlan) -> Result<(), ReloadError> {
        let (width, depth) = snap.cells();
        let inside = |x: u16, z: u16, what: &str| {
            if usize::from(x) < width && usize::from(z) < depth {
                Ok(())
            } else {
                Err(failed(format!("the build plan has a {what} at ({x}, {z}), outside the giant city")))
            }
        };
        for (index, lot) in plan.lots.iter().enumerate() {
            inside(lot.x, lot.z, "lot")?;
            if lot.width == 0 || lot.depth == 0 {
                return Err(failed(format!("the build plan has an empty lot at ({}, {})", lot.x, lot.z)));
            }
            inside(lot.x + (lot.width - 1), lot.z + (lot.depth - 1), "lot")?;
            let id = u32::try_from(index + 1).map_err(|_| failed("the build plan holds too many lots".to_owned()))?;
            let rect = LotRect { id, x: lot.x, z: lot.z, width: lot.width, depth: lot.depth };
            for cz in usize::from(lot.z)..usize::from(lot.z) + usize::from(lot.depth) {
                for cx in usize::from(lot.x)..usize::from(lot.x) + usize::from(lot.width) {
                    snap.lot_grid[cz * width + cx] = Some(rect.id);
                }
            }
            snap.lots.push(rect);
        }
        for &(x, z, zone) in &plan.zones {
            inside(x, z, "zoned cell")?;
            snap.zone_grid[usize::from(z) * width + usize::from(x)] = zone;
        }
        for &(net, x, z, mask) in &plan.networks {
            inside(x, z, "network piece")?;
            *snap.network_cells.entry((net, (x, z))).or_default() |= mask;
        }
        Ok(())
    }

    /// Checks that a giant city of founded sources is shown by the region as one established city with their
    /// merged population, and that its build plan carries the merged name, treasury and population; a giant city
    /// of unfounded tiles must have neither.
    fn check_founding(
        fs: &dyn RegionFs,
        tile: &Path,
        giant: &RegionTile,
        plan: Option<&BuildPlan>,
        state: &MergedCityState,
        founded: bool,
    ) -> Result<(), ReloadError> {
        if giant.established != founded {
            return Err(failed(format!(
                "the regional record says the city is {}established, its sources say otherwise",
                if giant.established { "" } else { "not " }
            )));
        }
        let plan = match (plan, founded) {
            (None, false) => return Ok(()),
            (Some(_), false) => return Err(failed("unfounded sources left a build plan")),
            (None, true) => return Err(failed("the giant city of founded sources has no build plan")),
            (Some(plan), true) => plan,
        };
        let record = read_regional_record_from(&mut Cursor::new(fs.read(tile)?))
            .ok_or_else(|| failed("the regional record cannot be read"))?;
        let population = u32::try_from(state.population).unwrap_or(u32::MAX);
        let want = (giant.name.as_str(), state.treasury, state.population);
        if (plan.name.as_str(), plan.funds, plan.population) != want || record.population != population {
            return Err(failed(format!(
                "the build plan holds {:?}, {}, {} (regional population {}), the sources merge to {want:?}",
                plan.name, plan.funds, plan.population, record.population
            )));
        }
        Ok(())
    }

    /// The terrain summary of the tile, the height range taken over the vertices some source city covers.
    fn terrain_summary(terrain: TileTerrain, covered: &[bool]) -> TerrainSummary {
        let (min_height, max_height) = terrain
            .altitudes
            .iter()
            .zip(covered)
            .filter(|&(_, &c)| c)
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), (&a, _)| (lo.min(a), hi.max(a)));
        let (min_height, max_height) = if min_height > max_height { (0.0, 0.0) } else { (min_height, max_height) };
        TerrainSummary::of(&StitchedTerrain {
            vertices_x: terrain.vertices_x,
            vertices_z: terrain.vertices_z,
            terrain_type: terrain.terrain_type,
            misc_value: terrain.misc_value,
            min_height,
            max_height,
            altitudes: terrain.altitudes,
            flags: terrain.flags,
            water: terrain.water,
            conflicts: Vec::new(),
            empty_vertices: 0,
        })
    }
}

impl CityReloader for RegionReloader {
    fn snapshot(
        &self,
        fs: &dyn RegionFs,
        tile: &Path,
        transplant: &TransplantPlan,
        seams: &[SeamAction],
    ) -> Result<GiantCitySnapshot, ReloadError> {
        let giant = read_tile(fs, tile, "").map_err(failed)?;
        Self::check_region_places(fs, tile, &giant)?;
        let block = BlockSize::new(giant.size_x, giant.size_y).map_err(failed)?;
        let terrain = read_tile_terrain(fs, tile).map_err(failed)?;
        if terrain.vertices() != block.vertices() {
            return Err(failed(format!(
                "the terrain has {:?} vertices, a city of {}x{} units needs {:?}",
                terrain.vertices(),
                block.width(),
                block.height(),
                block.vertices()
            )));
        }

        let unit = CELLS_PER_REGION_CELL;
        let mut placed = Vec::with_capacity(transplant.tiles.len());
        for t in &transplant.tiles {
            let city = read_tile(fs, &t.source_path, "").map_err(failed)?;
            let source = read_source(fs, &city, &self.cells).map_err(failed)?;
            placed.push((t.offset_cells, city, source));
        }
        let rects: Vec<_> = placed.iter().map(|((ox, oz), c, _)| (ox / unit, oz / unit, c.size_x, c.size_y)).collect();
        let mut snap = GiantCitySnapshot::empty(SeamLayout::from_rects(block, &rects));
        let (width, depth) = snap.cells();
        let (vx, vz) = block.vertices();
        let mut covered = vec![false; vx * vz];
        for ((ox, oz), city, source) in &placed {
            let (side_x, side_z) = (city.size_x * unit, city.size_y * unit);
            // The city's first and last cell index along one side, when the city fits the giant city there.
            let span = |origin: i32, side: i32, cells: usize| {
                let (first, end) = (usize::try_from(origin).ok()?, usize::try_from(origin + side).ok()?);
                (end <= cells).then_some((first, end))
            };
            let (Some((x0, x1)), Some((z0, z1))) = (span(*ox, side_x, width), span(*oz, side_z, depth)) else {
                return Err(failed(format!("{} no longer fits the giant city at cell ({ox}, {oz})", city.name)));
            };
            let place = |x: u16, z: u16| -> Result<(u16, u16), ReloadError> {
                let outside = || failed(format!("{}: cell ({x}, {z}) lies outside the city", city.name));
                if i32::from(x) >= side_x || i32::from(z) >= side_z {
                    return Err(outside());
                }
                let (gx, gz) = (usize::from(x) + x0, usize::from(z) + z0);
                if gx >= width || gz >= depth {
                    return Err(outside());
                }
                Ok((u16::try_from(gx).map_err(|_| outside())?, u16::try_from(gz).map_err(|_| outside())?))
            };
            for row_z in z0..=z1 {
                let row = row_z * vx;
                covered[row + x0..=row + x1].fill(true);
            }
            // A connection survives only on the giant city's own edge, where it still has a neighbour.
            for &(x, z) in &source.content.neighbor_connections {
                let (gx, gz) = place(x, z)?;
                let edge = gx == 0 || gz == 0 || usize::from(gx) == width - 1 || usize::from(gz) == depth - 1;
                if edge {
                    snap.neighbor_connections.push((gx, gz));
                }
            }
        }
        let plan = read_build_plan(fs, tile)?;
        Self::fill_from_plan(&mut snap, plan.as_ref().unwrap_or(&BuildPlan::default()))?;
        for &zone in snap.zone_grid.iter().filter(|&&z| z != 0) {
            *snap.zone_counts.entry(zone).or_default() += 1;
        }
        for action in seams {
            if let SeamAction::CrossSeamDrag { net_type, from, to } = *action {
                snap.seam_links.insert((net_type, from, to));
            }
        }
        snap.terrain = Some(Self::terrain_summary(terrain, &covered));
        // The trees the flora simulator plants when the giant city is founded, read the way it reads them.
        snap.flora = Some(FloraSummary::of(&read_flora(fs, tile).map_err(failed)?));
        let founded = placed.iter().any(|(_, _, s)| s.is_founded());
        let states: Vec<SourceCityState> = placed.into_iter().map(|(_, _, s)| s.state).collect();
        let state = MergedCityState::merge_named(&giant.name, &states).map_err(failed)?;
        Self::check_founding(fs, tile, &giant, plan.as_ref(), &state, founded)?;
        snap.state = Some(state);
        Ok(snap)
    }
}

#[cfg(test)]
mod tests;
