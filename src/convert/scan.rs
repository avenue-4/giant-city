//! Reading the cities of a region directory and checking that they cover a rectangular block of region units.
//!
//! A region is a grid of region units of 64×64 city cells. An original city is 1×1, 2×2 or 4×4 units (64, 128 or
//! 256 cells a side) and sits at the unit given by its regional record. The giant city is any rectangular block of
//! [`BlockSize`] units, from the classic 8×8 (512×512 cells) up to the whole region, so any set of cities that tiles
//! the block exactly can be merged: four 4×4 cities, sixteen 2×2 cities, a mix of sizes, earlier giant cities, and
//! so on.

use std::fmt;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};

use avenue_dbpf::dbpf::{DBPF, TGI};

use crate::convert::fs::{EntryKind, RegionFs};

/// Record type of the regional city record in a save.
pub const REGIONAL_TYPE: u32 = 0xca02_7edb;
/// Record group of the regional city record in a save.
pub const REGIONAL_GROUP: u32 = 0xca02_7ee1;
/// City cells along one side of a region unit.
pub const CELLS_PER_REGION_CELL: i32 = 64;
/// Metres along one side of a region unit (64 city cells of 16 m).
pub const METRES_PER_REGION_CELL: f32 = 1024.0;
/// Most region units along one side of a giant city: 1023 × 64 = 65 472 cells, the largest whole number of units
/// whose cell coordinates and vertex counts still fit a `u16`.
pub const MAX_BLOCK_UNITS: i32 = 1023;
/// Most city cells along one side of a giant city.
pub const MAX_CITY_CELLS: usize = MAX_BLOCK_UNITS as usize * CELLS_PER_REGION_CELL as usize;
/// The newest regional record version the reader understands.
const MAX_RECORD_VERSION: u16 = 13;
/// Two base elevations closer than this are the same sea level.
const ELEVATION_EPSILON: f32 = 1e-3;

/// Why a region directory or a city file could not be read.
#[derive(Debug)]
pub enum ScanError {
    /// A file or directory could not be read.
    Io {
        /// The file or directory that failed.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// A city file holds no regional record the reader can use.
    NoRegionalRecord {
        /// The city file.
        path: PathBuf,
    },
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                let path = path.display();
                write!(f, "cannot read {path}: {source}")
            }
            Self::NoRegionalRecord { path } => {
                let path = path.display();
                write!(f, "{path} has no usable regional city record")
            }
        }
    }
}

impl std::error::Error for ScanError {}

/// The fields of a city's regional record that the converter needs.
#[derive(Clone, Debug, PartialEq)]
pub struct RegionalRecord {
    /// Position of the city in region cells.
    pub tile_x: i32,
    /// Position of the city in region cells, along y.
    pub tile_y: i32,
    /// Size of the city in region cells.
    pub size_x: i32,
    /// Size of the city in region cells, along y.
    pub size_y: i32,
    /// 0 for a city that was never founded (terrain only).
    pub established: u8,
    /// The city's serial number in the region; 0 for a city never founded.
    pub city_serial_number: u32,
    /// The date the city was founded, in days.
    pub birth_date: u32,
    /// The city's residential population, as the region view shows it.
    pub population: u32,
    /// The city's name.
    pub city_name: String,
    /// The mayor's name.
    pub mayor_name: String,
    /// The elevation the city's water table is built on; cities merged into one giant city must agree on it.
    pub base_elevation: f32,
}

impl RegionalRecord {
    /// An unfounded record for a square city of `size` region units at `(tile_x, tile_y)`.
    pub fn unfounded(tile_x: i32, tile_y: i32, size: i32, base_elevation: f32) -> Self {
        Self::unfounded_block(tile_x, tile_y, size, size, base_elevation)
    }

    /// An unfounded record for a city of `size_x` × `size_y` region units at `(tile_x, tile_y)`.
    pub fn unfounded_block(tile_x: i32, tile_y: i32, size_x: i32, size_y: i32, base_elevation: f32) -> Self {
        Self {
            tile_x,
            tile_y,
            size_x,
            size_y,
            established: 0,
            city_serial_number: 0,
            birth_date: 0,
            population: 0,
            city_name: String::new(),
            mayor_name: String::new(),
            base_elevation,
        }
    }
}

/// A little-endian reader that returns `None` instead of reading past the end.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let out = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(out)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn i32(&mut self) -> Option<i32> {
        self.u32().map(u32::cast_signed)
    }
    fn f32(&mut self) -> Option<f32> {
        self.u32().map(f32::from_bits)
    }
    fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        Some(String::from_utf8_lossy(self.take(len)?).into_owned())
    }
}

/// Decodes the bytes of a regional city record (as stored in a save, with its leading `u16`).
///
/// Returns `None` for a damaged record, a version newer than 13, or a size that is not positive.
pub fn parse_regional_record(bytes: &[u8]) -> Option<RegionalRecord> {
    let mut r = Reader { data: bytes, pos: 0 };
    r.u16()?;
    let version = r.u16()?;
    if version > MAX_RECORD_VERSION {
        return None;
    }
    let (tile_x, tile_y, size_x, size_y) = (r.i32()?, r.i32()?, r.i32()?, r.i32()?);
    if size_x <= 0 || size_y <= 0 {
        return None;
    }
    let population = r.u32()?;
    // The commercial and industrial job counts.
    r.take(8)?;
    if version >= 10 {
        r.f32()?;
    }
    // Mayor rating.
    r.u8()?;
    if version >= 13 {
        // Difficulty.
        r.u8()?;
    }
    // Connections pending repair.
    r.u8()?;
    let city_serial_number = r.u32()?;
    // Original and last language and country.
    r.take(16)?;
    let birth_date = r.u32()?;
    let established = r.u8()?;
    let mut strings = Vec::with_capacity(7);
    for _ in 0..7 {
        strings.push(r.string()?);
    }
    // World position x and z.
    r.take(8)?;
    let base_elevation = r.f32()?;
    let mut strings = strings.into_iter();
    let city_name = strings.next()?;
    let mayor_name = strings.nth(1)?;
    Some(RegionalRecord {
        tile_x,
        tile_y,
        size_x,
        size_y,
        established,
        city_serial_number,
        birth_date,
        population,
        city_name,
        mayor_name,
        base_elevation,
    })
}

/// Encodes a regional city record as version 13 with empty connection, deal, population and commodity lists.
pub fn encode_regional_record(rec: &RegionalRecord) -> Vec<u8> {
    let mut o = Vec::with_capacity(256);
    let put_str = |o: &mut Vec<u8>, s: &str| {
        o.extend_from_slice(&u32::try_from(s.len()).unwrap_or(0).to_le_bytes());
        o.extend_from_slice(s.as_bytes());
    };
    o.extend_from_slice(&1u16.to_le_bytes());
    o.extend_from_slice(&13u16.to_le_bytes());
    for v in [rec.tile_x, rec.tile_y, rec.size_x, rec.size_y] {
        o.extend_from_slice(&v.to_le_bytes());
    }
    // Population, commercial jobs, industrial jobs.
    o.extend_from_slice(&rec.population.to_le_bytes());
    o.extend_from_slice(&[0u8; 8]);
    o.extend_from_slice(&0.5f32.to_le_bytes());
    // Mayor rating, difficulty, connections pending repair.
    o.extend_from_slice(&[0, 2, 0]);
    o.extend_from_slice(&rec.city_serial_number.to_le_bytes());
    // Original and last language and country.
    o.extend_from_slice(&[0u8; 16]);
    o.extend_from_slice(&rec.birth_date.to_le_bytes());
    o.push(rec.established);
    for i in 0..7 {
        match i {
            0 => put_str(&mut o, &rec.city_name),
            2 => put_str(&mut o, &rec.mayor_name),
            _ => put_str(&mut o, ""),
        }
    }
    // World position x and z, base elevation, tutorial GUID (none).
    o.extend_from_slice(&0f32.to_le_bytes());
    o.extend_from_slice(&0f32.to_le_bytes());
    o.extend_from_slice(&rec.base_elevation.to_le_bytes());
    o.extend_from_slice(&(-1i32).to_le_bytes());
    // Three empty population maps.
    o.extend_from_slice(&[0u8; 12]);
    // Twelve tax rates of 7.0.
    o.extend_from_slice(&12u32.to_le_bytes());
    for _ in 0..12 {
        o.extend_from_slice(&7.0f32.to_le_bytes());
    }
    // No connections, no connection changes.
    o.extend_from_slice(&[0u8; 8]);
    // Budget and income.
    o.extend_from_slice(&[0u8; 16]);
    // No commodities, no deals, no local deals.
    o.extend_from_slice(&[0u8; 12]);
    // No points of interest.
    o.extend_from_slice(&[0u8; 4]);
    o
}

/// One city of a region: where its file is and where it sits.
#[derive(Clone, Debug, PartialEq)]
pub struct RegionTile {
    /// The city's save file.
    pub path: PathBuf,
    /// The city's name.
    pub name: String,
    /// Region unit of the city's top-left corner, along x.
    pub tile_x: i32,
    /// Region unit of the city's top-left corner, along y.
    pub tile_y: i32,
    /// The city's width in region units.
    pub size_x: i32,
    /// The city's height in region units.
    pub size_y: i32,
    /// Whether the city was ever founded; an unfounded tile only contributes its terrain.
    pub established: bool,
    /// The elevation the city's water table is built on.
    pub base_elevation: f32,
    /// The region the city belongs to (its directory).
    pub region: String,
}

impl RegionTile {
    fn from_record(path: &Path, region: &str, rec: RegionalRecord) -> Self {
        let name = if rec.city_name.is_empty() {
            path.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned())
        } else {
            rec.city_name
        };
        Self {
            path: path.to_path_buf(),
            name,
            tile_x: rec.tile_x,
            tile_y: rec.tile_y,
            size_x: rec.size_x,
            size_y: rec.size_y,
            established: rec.established != 0,
            base_elevation: rec.base_elevation,
            region: region.to_owned(),
        }
    }
}

/// The result of scanning a region directory.
#[derive(Debug, Default)]
pub struct RegionScan {
    /// The cities found, in file name order.
    pub tiles: Vec<RegionTile>,
    /// `.sc4` files that are not cities (no regional record), with the reason.
    pub skipped: Vec<(PathBuf, String)>,
}

/// Reads the regional record out of a save held by `reader`.
pub fn read_regional_record_from<R: Read + Seek>(reader: &mut R) -> Option<RegionalRecord> {
    let dbpf = DBPF::read(reader).ok()?;
    let entry = dbpf.get_entry(&TGI { type_id: REGIONAL_TYPE, group_id: REGIONAL_GROUP, instance_id: 0 })?;
    let bytes = dbpf.read_entry(reader, entry).ok()?;
    parse_regional_record(&bytes)
}

/// Reads one city file of the region at `region`.
pub fn read_tile(fs: &dyn RegionFs, path: &Path, region: &str) -> Result<RegionTile, ScanError> {
    let bytes = fs.read(path).map_err(|source| ScanError::Io { path: path.to_path_buf(), source })?;
    let rec = read_regional_record_from(&mut Cursor::new(bytes))
        .ok_or_else(|| ScanError::NoRegionalRecord { path: path.to_path_buf() })?;
    Ok(RegionTile::from_record(path, region, rec))
}

/// Reads every `.sc4` city of a region directory of `fs`.
pub fn scan_region_dir(fs: &dyn RegionFs, dir: &Path) -> Result<RegionScan, ScanError> {
    let io = |source| ScanError::Io { path: dir.to_path_buf(), source };
    let region = dir.to_string_lossy().into_owned();
    let mut files: Vec<PathBuf> = fs
        .list(dir)
        .map_err(io)?
        .into_iter()
        .filter(|e| e.kind == EntryKind::File)
        .map(|e| e.path)
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("sc4")))
        .collect();
    files.sort();
    let mut scan = RegionScan::default();
    for file in files {
        match read_tile(fs, &file, &region) {
            Ok(tile) => scan.tiles.push(tile),
            Err(e) => scan.skipped.push((file, e.to_string())),
        }
    }
    Ok(scan)
}

/// The size of the block that becomes the giant city, in region units (64 city cells each).
///
/// Any rectangle from 1×1 up to [`MAX_BLOCK_UNITS`] a side is valid; [`BlockSize::CLASSIC`] (8×8 units, 512×512
/// cells) is the default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockSize {
    width: i32,
    height: i32,
}

impl Default for BlockSize {
    fn default() -> Self {
        Self::CLASSIC
    }
}

impl BlockSize {
    /// The classic giant city: 8×8 region units, 512×512 cells.
    pub const CLASSIC: Self = Self { width: 8, height: 8 };

    /// A block of `width` × `height` region units; refused when a side is not between 1 and [`MAX_BLOCK_UNITS`].
    pub fn new(width: i32, height: i32) -> Result<Self, BlockError> {
        if (1..=MAX_BLOCK_UNITS).contains(&width) && (1..=MAX_BLOCK_UNITS).contains(&height) {
            Ok(Self { width, height })
        } else {
            Err(BlockError::InvalidSize { width, height })
        }
    }

    /// A square block of `units` × `units` region units.
    pub fn square(units: i32) -> Result<Self, BlockError> {
        Self::new(units, units)
    }

    /// Region units along x.
    pub const fn width(self) -> i32 {
        self.width
    }

    /// Region units along z (the region's y).
    pub const fn height(self) -> i32 {
        self.height
    }

    /// City cells along x and along z.
    pub const fn cells(self) -> (usize, usize) {
        let unit = CELLS_PER_REGION_CELL as usize;
        (self.width as usize * unit, self.height as usize * unit)
    }

    /// Terrain vertices along x and along z: one more than the cells.
    pub const fn vertices(self) -> (usize, usize) {
        let (x, z) = self.cells();
        (x + 1, z + 1)
    }

    /// Whether the original game has a city of this size: a square of 1, 2 or 4 units (64, 128 or 256 cells).
    pub const fn is_vanilla(self) -> bool {
        self.width == self.height && matches!(self.width, 1 | 2 | 4)
    }

    /// Whether a city of this size needs the `giant_city` mod: every size the original game cannot place, which
    /// includes every city wider or taller than 256 cells.
    pub const fn needs_giant_city_mod(self) -> bool {
        !self.is_vanilla()
    }
}

/// Which block of region units becomes the giant city.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockSpec {
    /// Region unit of the block's top-left corner.
    pub origin_x: i32,
    /// Region unit of the block's top-left corner, along y.
    pub origin_y: i32,
    /// The block's size in region units.
    pub size: BlockSize,
    /// Accept a block with region units no city covers (their terrain is left flat).
    pub allow_empty: bool,
}

impl Default for BlockSpec {
    fn default() -> Self {
        Self::classic(0, 0)
    }
}

impl BlockSpec {
    /// A block of `size` units whose top-left corner is the region unit `(origin_x, origin_y)`.
    pub const fn new(origin_x: i32, origin_y: i32, size: BlockSize) -> Self {
        Self { origin_x, origin_y, size, allow_empty: false }
    }

    /// The classic 8×8 block at `(origin_x, origin_y)`.
    pub const fn classic(origin_x: i32, origin_y: i32) -> Self {
        Self::new(origin_x, origin_y, BlockSize::CLASSIC)
    }

    /// The whole region, whose size comes from its `config.bmp` (see [`crate::convert::config_bmp::region_size`]).
    pub const fn full_region(region: BlockSize) -> Self {
        Self::new(0, 0, region)
    }

    /// The same block, accepting (or not) region units no city covers.
    #[must_use]
    pub const fn with_allow_empty(mut self, allow_empty: bool) -> Self {
        self.allow_empty = allow_empty;
        self
    }

    /// Whether the rectangle of `w` × `h` units at `(x, y)` lies entirely inside the block.
    pub fn contains(&self, x: i32, y: i32, w: i32, h: i32) -> bool {
        let (x, y, w, h) = (i64::from(x), i64::from(y), i64::from(w), i64::from(h));
        let (ox, oy) = (i64::from(self.origin_x), i64::from(self.origin_y));
        let (bw, bh) = (i64::from(self.size.width), i64::from(self.size.height));
        x >= ox && y >= oy && x + w <= ox + bw && y + h <= oy + bh
    }

    /// Whether the rectangle of `w` × `h` units at `(x, y)` shares at least one unit with the block.
    fn touches(&self, x: i32, y: i32, w: i32, h: i32) -> bool {
        let (x, y, w, h) = (i64::from(x), i64::from(y), i64::from(w), i64::from(h));
        let (ox, oy) = (i64::from(self.origin_x), i64::from(self.origin_y));
        let (bw, bh) = (i64::from(self.size.width), i64::from(self.size.height));
        x < ox + bw && x + w > ox && y < oy + bh && y + h > oy
    }

    /// Whether the block lies inside a region of `region` units.
    pub fn fits_region(&self, region: BlockSize) -> bool {
        BlockSpec::full_region(region).contains(self.origin_x, self.origin_y, self.size.width, self.size.height)
    }
}

/// A source city and where it lands in the giant city.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacedTile {
    /// The source city.
    pub tile: RegionTile,
    /// Offset of the city's cell (0, 0) inside the giant city, in city cells.
    pub offset_cells: (i32, i32),
    /// The same offset in metres.
    pub offset_metres: (f32, f32),
}

/// A set of cities that covers the block.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockPlan {
    /// The block the cities cover.
    pub spec: BlockSpec,
    /// The cities inside the block, in the order they were given.
    pub tiles: Vec<PlacedTile>,
    /// Region units of the block that no city covers (only when the spec allows it).
    pub empty_cells: Vec<(i32, i32)>,
    /// The region the cities come from.
    pub region: String,
    /// The base elevation all the cities share.
    pub base_elevation: f32,
}

/// Why a set of cities cannot become one giant city.
#[derive(Clone, Debug, PartialEq)]
pub enum BlockError {
    /// The block's size is out of range.
    InvalidSize {
        /// Requested width in region units.
        width: i32,
        /// Requested height in region units.
        height: i32,
    },
    /// No city lies inside the block.
    NoTiles,
    /// A city's size is out of range.
    InvalidTileSize {
        /// The city's name.
        name: String,
        /// The city's width in region units.
        size_x: i32,
        /// The city's height in region units.
        size_y: i32,
    },
    /// A city lies partly outside the block.
    CrossesBlockEdge {
        /// The city's name.
        name: String,
    },
    /// Two cities cover the same region unit.
    Overlap {
        /// Name of one city.
        first: String,
        /// Name of the other city.
        second: String,
        /// Region unit where they overlap, along x.
        x: i32,
        /// Region unit where they overlap, along y.
        y: i32,
    },
    /// Region units of the block that no city covers.
    Gap {
        /// First uncovered region unit, along x.
        x: i32,
        /// First uncovered region unit, along y.
        y: i32,
        /// Number of uncovered region units.
        missing: usize,
    },
    /// The cities come from different regions.
    MixedRegions {
        /// Name of one city.
        first: String,
        /// Name of the other city.
        second: String,
    },
    /// The cities do not share one base elevation.
    MixedSeaLevel {
        /// Name of one city.
        first: String,
        /// Name of the other city.
        second: String,
        /// Base elevation of the first city.
        a: f32,
        /// Base elevation of the second city.
        b: f32,
    },
}

impl fmt::Display for BlockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize { width, height } => write!(
                f,
                "a block of {width}x{height} region units is not between 1 and {MAX_BLOCK_UNITS} units a side"
            ),
            Self::NoTiles => f.write_str("no city lies inside the block"),
            Self::InvalidTileSize { name, size_x, size_y } => write!(
                f,
                "city {name} is {size_x}x{size_y} region units; a city must be between 1 and {MAX_BLOCK_UNITS} units a side"
            ),
            Self::CrossesBlockEdge { name } => write!(f, "city {name} crosses the edge of the block"),
            Self::Overlap { first, second, x, y } => {
                write!(f, "cities {first} and {second} overlap at region unit ({x}, {y})")
            }
            Self::Gap { x, y, missing } => {
                write!(f, "{missing} region unit(s) of the block have no city, the first at ({x}, {y})")
            }
            Self::MixedRegions { first, second } => {
                write!(f, "cities {first} and {second} come from different regions")
            }
            Self::MixedSeaLevel { first, second, a, b } => {
                write!(f, "cities {first} and {second} have different sea levels ({a} and {b})")
            }
        }
    }
}

impl std::error::Error for BlockError {}

/// Checks that `tiles` cover the block exactly and works out where each one lands.
///
/// Cities that lie entirely outside the block are ignored. A city that is partly inside, two cities that share a
/// region unit, cities of different regions or sea levels, and (unless `allow_empty`) any uncovered region unit are
/// refused. Cities may be rectangles (an earlier giant city can be merged again).
pub fn plan_block(tiles: &[RegionTile], spec: BlockSpec) -> Result<BlockPlan, BlockError> {
    let (ox, oy) = (spec.origin_x, spec.origin_y);
    // A city with a broken size still counts as covering its origin unit, so it is refused instead of ignored.
    let inside: Vec<&RegionTile> =
        tiles.iter().filter(|t| spec.touches(t.tile_x, t.tile_y, t.size_x.max(1), t.size_y.max(1))).collect();
    let Some(first) = inside.first() else { return Err(BlockError::NoTiles) };
    for t in &inside {
        if !(1..=MAX_BLOCK_UNITS).contains(&t.size_x) || !(1..=MAX_BLOCK_UNITS).contains(&t.size_y) {
            return Err(BlockError::InvalidTileSize { name: t.name.clone(), size_x: t.size_x, size_y: t.size_y });
        }
        if !spec.contains(t.tile_x, t.tile_y, t.size_x, t.size_y) {
            return Err(BlockError::CrossesBlockEdge { name: t.name.clone() });
        }
        if t.region != first.region {
            return Err(BlockError::MixedRegions { first: first.name.clone(), second: t.name.clone() });
        }
        if (t.base_elevation - first.base_elevation).abs() > ELEVATION_EPSILON {
            return Err(BlockError::MixedSeaLevel {
                first: first.name.clone(),
                second: t.name.clone(),
                a: first.base_elevation,
                b: t.base_elevation,
            });
        }
    }

    // Every city is inside the block, so every offset below is between 0 and the block's size.
    let (width, height) = (spec.size.width as usize, spec.size.height as usize);
    let mut owner: Vec<Option<usize>> = vec![None; width * height];
    for (i, t) in inside.iter().enumerate() {
        for cy in t.tile_y..t.tile_y + t.size_y {
            for cx in t.tile_x..t.tile_x + t.size_x {
                let slot = &mut owner[(cy - oy) as usize * width + (cx - ox) as usize];
                if let Some(prev) = *slot {
                    return Err(BlockError::Overlap {
                        first: inside[prev].name.clone(),
                        second: t.name.clone(),
                        x: cx,
                        y: cy,
                    });
                }
                *slot = Some(i);
            }
        }
    }
    let empty_cells: Vec<(i32, i32)> = owner
        .iter()
        .enumerate()
        .filter(|(_, o)| o.is_none())
        .map(|(i, _)| (ox + (i % width) as i32, oy + (i / width) as i32))
        .collect();
    if let (Some(&(x, y)), false) = (empty_cells.first(), spec.allow_empty) {
        return Err(BlockError::Gap { x, y, missing: empty_cells.len() });
    }

    let placed = inside
        .iter()
        .map(|t| {
            let cells = ((t.tile_x - ox) * CELLS_PER_REGION_CELL, (t.tile_y - oy) * CELLS_PER_REGION_CELL);
            PlacedTile {
                tile: (*t).clone(),
                offset_cells: cells,
                offset_metres: (
                    (t.tile_x - ox) as f32 * METRES_PER_REGION_CELL,
                    (t.tile_y - oy) as f32 * METRES_PER_REGION_CELL,
                ),
            }
        })
        .collect();
    Ok(BlockPlan {
        spec,
        tiles: placed,
        empty_cells,
        region: first.region.clone(),
        base_elevation: first.base_elevation,
    })
}
