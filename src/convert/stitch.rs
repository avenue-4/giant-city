//! Joining the terrain and water of the source cities into one giant city, and writing it as an unfounded tile.
//!
//! A city of `w` × `h` cells has `(w + 1)` × `(h + 1)` vertices, so neighbouring cities share a column or row of
//! vertices (a seam). A giant city of [`BlockSize`] units has `64 · width + 1` × `64 · height + 1` vertices (513×513
//! for the classic 8×8 block); square and rectangular blocks are handled alike. Where several source cities give a
//! value for the same vertex:
//!
//! * values within [`SEAM_EPSILON`] of each other are the same value;
//! * if only some of the cities have the vertex locked (by a lot or a network), the locked value wins;
//! * otherwise the values are averaged and a [`SeamConflict`] is recorded.
//!
//! Vertex flags are combined with a bitwise or, water is averaged, and the height range is recomputed.

use std::fmt;
use std::io::{self, Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};

use crate::convert::compat::{CompatEntry, RECORD_TYPE, compat_stamp_key, encode_compat_stamp};
use avenue_dbpf::dbpf::{DBPF, TGI};
use avenue_dbpf::dbpf_writer::DBPFWriter;

use crate::convert::config_bmp::paint_block;
use crate::convert::fs::{EntryKind, RegionFs};
use crate::convert::scan::{
    BlockPlan, BlockSize, CELLS_PER_REGION_CELL, MAX_CITY_CELLS, REGIONAL_GROUP, REGIONAL_TYPE, RegionalRecord,
};
use crate::convert::thumbnail::{
    SourcePictures, composite_source_pictures, render_region_thumbnail, sea_level_for, thumbnail_records,
};

/// Vertex flag: the altitude is locked by a lot or a network.
pub const LOCKED_FLAG: u16 = 0x4000;
/// Vertex flags the game sets for the objects standing on a cell: its two triangles hidden under a network, lot or
/// foundation, and the lot's base texture covering it. The game sets them again whenever it builds the object.
pub const OBJECT_COVER_FLAGS: u16 = 0x0260;
/// Two altitudes closer than this (metres) are the same altitude.
pub const SEAM_EPSILON: f32 = 1e-3;
/// Floats stored per water vertex.
pub const WATER_FLOATS: usize = 8;
/// The mod whose stamp marks the saved city as giant.
pub const GIANT_MOD_ID: &str = "giant_city";

const TERRAIN_GROUP: u32 = 0xe98f_9525;
const MISC_TYPE: u32 = 0x8a91_e7e3;
const ALTITUDE_TYPE: u32 = 0xa9dd_6ff4;
const FLAGS_TYPE: u32 = 0x8a91_e7e0;
const WATER_TYPE: u32 = 0x8a91_e7ef;

/// Why terrain could not be read or stitched.
#[derive(Debug)]
pub enum StitchError {
    /// A save file could not be read.
    Io(io::Error),
    /// The named terrain record is missing or damaged.
    Record(&'static str),
    /// A city's terrain has the wrong number of vertices.
    Dimensions {
        /// The city's name.
        name: String,
        /// Vertices found, along x and z.
        found: (usize, usize),
        /// Vertices expected, along x and z.
        expected: (usize, usize),
    },
    /// A city does not lie inside the block.
    OutsideBlock {
        /// The city's name.
        name: String,
    },
    /// The number of terrains differs from the number of cities.
    CountMismatch {
        /// Terrains given.
        terrains: usize,
        /// Cities in the plan.
        tiles: usize,
    },
    /// A city's terrain has an altitude that is not finite.
    NonFinite {
        /// The city's name.
        name: String,
    },
}

impl fmt::Display for StitchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(inner) => write!(f, "I/O error: {inner}"),
            Self::Record(inner) => write!(f, "save record missing or damaged: {inner}"),
            Self::Dimensions { name, found, expected } => {
                write!(f, "terrain of {name} has {found:?} vertices (x, z), expected {expected:?}")
            }
            Self::OutsideBlock { name } => write!(f, "city {name} does not lie inside the block"),
            Self::CountMismatch { terrains, tiles } => {
                write!(f, "the terrain list has {terrains} entries for {tiles} cities")
            }
            Self::NonFinite { name } => write!(f, "terrain of {name} has an altitude that is not a finite number"),
        }
    }
}

impl std::error::Error for StitchError {}

impl From<io::Error> for StitchError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The terrain and water of one source city.
#[derive(Clone, Debug, PartialEq)]
pub struct TileTerrain {
    /// Vertices along x.
    pub vertices_x: usize,
    /// Vertices along z.
    pub vertices_z: usize,
    /// The terrain type the altitude record names, carried unchanged.
    pub terrain_type: i32,
    /// The trailing value of the altitude record's header, carried unchanged.
    pub misc_value: f32,
    /// One altitude per vertex, row by row (`z * vertices_x + x`).
    pub altitudes: Vec<f32>,
    /// One flag word per vertex.
    pub flags: Vec<u16>,
    /// Eight floats per vertex; empty when the save has no water record.
    pub water: Vec<[f32; WATER_FLOATS]>,
}

impl TileTerrain {
    /// A flat, flag-free, dry square city of `cells` cells a side.
    pub fn flat(cells: usize, altitude: f32) -> Self {
        Self::flat_rect(cells, cells, altitude)
    }

    /// A flat, flag-free, dry city of `cells_x` × `cells_z` cells.
    pub fn flat_rect(cells_x: usize, cells_z: usize, altitude: f32) -> Self {
        let (vertices_x, vertices_z) = (cells_x + 1, cells_z + 1);
        let n = vertices_x * vertices_z;
        Self {
            vertices_x,
            vertices_z,
            terrain_type: 0,
            misc_value: 0.0,
            altitudes: vec![altitude; n],
            flags: vec![0; n],
            water: vec![[0.0; WATER_FLOATS]; n],
        }
    }

    /// Vertices along x and along z.
    pub const fn vertices(&self) -> (usize, usize) {
        (self.vertices_x, self.vertices_z)
    }

    fn index(&self, x: usize, z: usize) -> usize {
        z * self.vertices_x + x
    }

    /// Sets the altitude of a vertex.
    pub fn set_altitude(&mut self, x: usize, z: usize, altitude: f32) {
        let i = self.index(x, z);
        self.altitudes[i] = altitude;
    }

    /// Sets the flags of a vertex.
    pub fn set_flags(&mut self, x: usize, z: usize, flags: u16) {
        let i = self.index(x, z);
        self.flags[i] = flags;
    }
}

/// A little-endian reader over a record.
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
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn f32(&mut self) -> Option<f32> {
        self.u32().map(f32::from_bits)
    }
    /// Whether `count` values of `size` bytes each are still to be read; checked before allocating for them.
    fn holds(&self, count: usize, size: usize) -> bool {
        count.checked_mul(size).is_some_and(|bytes| bytes <= self.data.len().saturating_sub(self.pos))
    }
}

/// Most vertices a side the reader accepts: the widest giant city plus one.
const MAX_VERTICES: u32 = MAX_CITY_CELLS as u32 + 1;

fn record<R: Read + Seek>(
    dbpf: &DBPF,
    r: &mut R,
    type_id: u32,
    instance_id: u32,
) -> Result<Option<Vec<u8>>, StitchError> {
    match dbpf.get_entry(&TGI { type_id, group_id: TERRAIN_GROUP, instance_id }) {
        Some(entry) => Ok(Some(dbpf.read_entry(r, entry)?)),
        None => Ok(None),
    }
}

/// Reads the terrain and water records of a save, square or rectangular.
///
/// Only the four terrain records are looked up by key; every other record of the save (a plugin's own records,
/// custom exemplars, extra subfiles of a modded city) is left alone. A count that the record's bytes cannot hold is
/// refused before anything is allocated for it, and bytes after the last value are ignored.
pub fn read_tile_terrain_from<R: Read + Seek>(r: &mut R) -> Result<TileTerrain, StitchError> {
    let dbpf = DBPF::read(r)?;
    let misc = record(&dbpf, r, MISC_TYPE, 3)?.ok_or(StitchError::Record("terrain misc"))?;
    let mut m = Reader { data: &misc, pos: 0 };
    let bad = || StitchError::Record("terrain misc");
    if m.u16().ok_or_else(bad)? != 2 {
        return Err(bad());
    }
    let (vx, vz) = (m.u32().ok_or_else(bad)?, m.u32().ok_or_else(bad)?);
    if !(2..=MAX_VERTICES).contains(&vx) || !(2..=MAX_VERTICES).contains(&vz) {
        return Err(bad());
    }
    let terrain_type = m.u32().ok_or_else(bad)?.cast_signed();
    m.f32().ok_or_else(bad)?;
    m.f32().ok_or_else(bad)?;
    let misc_value = m.f32().unwrap_or(0.0);
    let (vertices_x, vertices_z) = (vx as usize, vz as usize);
    let n = vertices_x * vertices_z;

    let bytes = record(&dbpf, r, ALTITUDE_TYPE, 1)?.ok_or(StitchError::Record("terrain altitudes"))?;
    let bad = || StitchError::Record("terrain altitudes");
    let mut a = Reader { data: &bytes, pos: 0 };
    if a.u16().ok_or_else(bad)? != 2 || !a.holds(n, 4) {
        return Err(bad());
    }
    let altitudes: Vec<f32> = (0..n).map(|_| a.f32()).collect::<Option<_>>().ok_or_else(bad)?;

    let flags = match record(&dbpf, r, FLAGS_TYPE, 2)? {
        Some(bytes) => {
            let bad = || StitchError::Record("terrain vertex flags");
            let mut f = Reader { data: &bytes, pos: 0 };
            if f.u16().ok_or_else(bad)? != 1 || !f.holds(n, 2) {
                return Err(bad());
            }
            (0..n).map(|_| f.u16()).collect::<Option<_>>().ok_or_else(bad)?
        }
        None => vec![0; n],
    };

    let water = match record(&dbpf, r, WATER_TYPE, 4)? {
        Some(bytes) => {
            let bad = || StitchError::Record("surface water");
            let mut w = Reader { data: &bytes, pos: 0 };
            if w.u16().ok_or_else(bad)? > 1 || w.u32().ok_or_else(bad)? as usize != n || !w.holds(n, 4 * WATER_FLOATS) {
                return Err(bad());
            }
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                let mut v = [0.0; WATER_FLOATS];
                for f in &mut v {
                    *f = w.f32().ok_or_else(bad)?;
                }
                out.push(v);
            }
            out
        }
        None => Vec::new(),
    };
    Ok(TileTerrain { vertices_x, vertices_z, terrain_type, misc_value, altitudes, flags, water })
}

/// Reads the terrain and water records of the save at `path` of `fs`.
pub fn read_tile_terrain(fs: &dyn RegionFs, path: &Path) -> Result<TileTerrain, StitchError> {
    read_tile_terrain_from(&mut Cursor::new(fs.read(path)?))
}

/// A seam vertex where the source cities disagreed and the disagreement could only be averaged away.
///
/// With `both_locked` unset no city had the vertex locked, so moving it harms nothing. With `both_locked` set, two or
/// more cities disagree about a vertex they all hold locked under a lot or a network: averaging would move the
/// ground under those objects, so the converter refuses the city.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeamConflict {
    /// Vertex position in the giant city.
    pub x: usize,
    /// Vertex position in the giant city, along z.
    pub z: usize,
    /// The lowest and the highest altitude given for the vertex.
    pub a: f32,
    /// The highest altitude given for the vertex.
    pub b: f32,
    /// The altitude that was used.
    pub resolved: f32,
    /// Several of the disagreeing cities hold the vertex locked.
    pub both_locked: bool,
}

/// Options of [`stitch_with`].
#[derive(Clone, Copy, Debug)]
pub struct StitchOptions {
    /// Altitude of vertices that no source city covers.
    pub empty_altitude: f32,
}

impl Default for StitchOptions {
    fn default() -> Self {
        Self { empty_altitude: 0.0 }
    }
}

/// The terrain and water of the giant city.
#[derive(Clone, Debug, PartialEq)]
pub struct StitchedTerrain {
    /// Vertices along x (513 for the classic block).
    pub vertices_x: usize,
    /// Vertices along z.
    pub vertices_z: usize,
    /// The terrain type the altitude record names, taken from the source cities.
    pub terrain_type: i32,
    /// The trailing value of the altitude record's header, taken from the source cities.
    pub misc_value: f32,
    /// The lowest altitude, in metres.
    pub min_height: f32,
    /// The highest altitude, in metres.
    pub max_height: f32,
    /// One altitude per vertex, row by row (`z * vertices_x + x`).
    pub altitudes: Vec<f32>,
    /// One vertex flag word per vertex.
    pub flags: Vec<u16>,
    /// One water vertex of eight floats per vertex.
    pub water: Vec<[f32; WATER_FLOATS]>,
    /// The seam vertices that had to be averaged.
    pub conflicts: Vec<SeamConflict>,
    /// Vertices no source city covers.
    pub empty_vertices: usize,
}

/// The altitudes of one vertex from up to four source cities.
#[derive(Clone, Copy, Default)]
struct Votes {
    count: u8,
    altitude: [f32; 4],
    locked: [bool; 4],
}

/// How a vertex was resolved when its values disagreed: the lowest and highest value that took part, and whether
/// several of the disagreeing values were locked.
type Disagreement = (f32, f32, bool);

/// Picks the altitude of a vertex and, when the values had to be averaged, how they disagreed.
fn resolve(votes: &Votes) -> (f32, Option<Disagreement>) {
    let n = usize::from(votes.count);
    let values = &votes.altitude[..n];
    let lo = values.iter().copied().fold(f32::INFINITY, f32::min);
    let hi = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    if hi - lo <= SEAM_EPSILON {
        return (values[0], None);
    }
    let locked: Vec<f32> = (0..n).filter(|&i| votes.locked[i]).map(|i| values[i]).collect();
    let mean = |v: &[f32]| (v.iter().map(|&x| f64::from(x)).sum::<f64>() / v.len() as f64) as f32;
    if locked.is_empty() {
        return (mean(values), Some((lo, hi, false)));
    }
    let locked_lo = locked.iter().copied().fold(f32::INFINITY, f32::min);
    let locked_hi = locked.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let resolved = mean(&locked);
    if locked_hi - locked_lo > SEAM_EPSILON { (resolved, Some((locked_lo, locked_hi, true))) } else { (resolved, None) }
}

/// Stitches the source cities of `plan` with the default options. `terrains[i]` belongs to `plan.tiles[i]`.
pub fn stitch(plan: &BlockPlan, terrains: &[TileTerrain]) -> Result<StitchedTerrain, StitchError> {
    stitch_with(plan, terrains, StitchOptions::default())
}

/// Stitches the source cities of `plan`. `terrains[i]` belongs to `plan.tiles[i]`.
pub fn stitch_with(
    plan: &BlockPlan,
    terrains: &[TileTerrain],
    options: StitchOptions,
) -> Result<StitchedTerrain, StitchError> {
    if terrains.len() != plan.tiles.len() {
        return Err(StitchError::CountMismatch { terrains: terrains.len(), tiles: plan.tiles.len() });
    }
    let (giant_x, giant_z) = plan.spec.size.vertices();
    let total = giant_x * giant_z;
    let mut votes = vec![Votes::default(); total];
    let mut flags = vec![0u16; total];
    let mut water_sum = vec![[0.0f64; WATER_FLOATS]; total];
    let mut water_count = vec![0u8; total];

    for (placed, terrain) in plan.tiles.iter().zip(terrains) {
        let unit = CELLS_PER_REGION_CELL as usize;
        let expected = (
            usize::try_from(placed.tile.size_x).unwrap_or(0) * unit + 1,
            usize::try_from(placed.tile.size_y).unwrap_or(0) * unit + 1,
        );
        if terrain.vertices() != expected {
            return Err(StitchError::Dimensions {
                name: placed.tile.name.clone(),
                found: terrain.vertices(),
                expected,
            });
        }
        let (ox, oz) = (placed.offset_cells.0, placed.offset_cells.1);
        let inside = |offset: i32, vertices: usize, giant: usize| {
            usize::try_from(offset).is_ok_and(|o| o.checked_add(vertices).is_some_and(|end| end <= giant))
        };
        if !inside(ox, terrain.vertices_x, giant_x) || !inside(oz, terrain.vertices_z, giant_z) {
            return Err(StitchError::OutsideBlock { name: placed.tile.name.clone() });
        }
        let n = terrain.vertices_x * terrain.vertices_z;
        if terrain.altitudes.len() != n
            || terrain.flags.len() != n
            || !(terrain.water.is_empty() || terrain.water.len() == n)
        {
            return Err(StitchError::Record("terrain arrays do not match the vertex count"));
        }
        if terrain.altitudes.iter().any(|a| !a.is_finite()) {
            return Err(StitchError::NonFinite { name: placed.tile.name.clone() });
        }
        let (ox, oz) = (ox as usize, oz as usize);
        for z in 0..terrain.vertices_z {
            for x in 0..terrain.vertices_x {
                let src = z * terrain.vertices_x + x;
                let dst = (oz + z) * giant_x + ox + x;
                let f = terrain.flags[src];
                let v = &mut votes[dst];
                let k = usize::from(v.count);
                if k >= v.altitude.len() {
                    return Err(StitchError::Record("overlapping tiles"));
                }
                v.altitude[k] = terrain.altitudes[src];
                v.locked[k] = f & LOCKED_FLAG != 0;
                v.count += 1;
                flags[dst] |= f;
                // A city without a water record says nothing about the water here; it must not dilute a neighbour's.
                if let Some(w) = terrain.water.get(src) {
                    for (s, &x) in water_sum[dst].iter_mut().zip(w) {
                        *s += f64::from(x);
                    }
                    water_count[dst] += 1;
                }
            }
        }
    }

    let mut altitudes = vec![options.empty_altitude; total];
    let mut conflicts = Vec::new();
    let mut empty_vertices = 0;
    for (i, v) in votes.iter().enumerate() {
        if v.count == 0 {
            empty_vertices += 1;
            continue;
        }
        let (altitude, conflict) = resolve(v);
        altitudes[i] = altitude;
        if let Some((a, b, both_locked)) = conflict {
            conflicts.push(SeamConflict { x: i % giant_x, z: i / giant_x, a, b, resolved: altitude, both_locked });
        }
    }
    let water = water_sum
        .iter()
        .zip(&water_count)
        .map(|(sum, &n)| {
            let mut out = [0.0f32; WATER_FLOATS];
            if n > 0 {
                for (o, s) in out.iter_mut().zip(sum) {
                    *o = (*s / f64::from(n)) as f32;
                }
            }
            out
        })
        .collect();
    // Vertices no city covers only hold the fill value and must not stretch the height range.
    let covered = votes.iter().zip(&altitudes).filter(|(v, _)| v.count > 0).map(|(_, &a)| a);
    let (mut min_height, mut max_height) =
        covered.fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), a| (lo.min(a), hi.max(a)));
    if min_height > max_height {
        (min_height, max_height) = (options.empty_altitude, options.empty_altitude);
    }
    let first = terrains.first();
    Ok(StitchedTerrain {
        vertices_x: giant_x,
        vertices_z: giant_z,
        terrain_type: first.map_or(0, |t| t.terrain_type),
        misc_value: first.map_or(0.0, |t| t.misc_value),
        min_height,
        max_height,
        altitudes,
        flags,
        water,
        conflicts,
        empty_vertices,
    })
}

/// What the unfounded giant tile says about itself.
#[derive(Clone, Debug, PartialEq)]
pub struct GiantTileMeta {
    /// Position of the giant city in the region, in region units.
    pub tile_x: i32,
    /// Position of the giant city in the region, along y.
    pub tile_y: i32,
    /// Size of the giant city in region units.
    pub size: BlockSize,
    /// The giant city's name.
    pub name: String,
    /// The elevation the water table is built on, shared by every source city.
    pub base_elevation: f32,
    /// The version of the application that writes the tile, which the compatibility stamp names so the same
    /// application accepts the city on reload. Empty means this crate's own version.
    pub host_version: String,
    /// What the regional record says of a giant city made of founded cities; `None` for one made only of unfounded
    /// tiles, which the region shows as a tile to found.
    pub established: Option<EstablishedCity>,
}

/// The regional record of a giant city made of founded cities: established, with their merged population.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EstablishedCity {
    /// The merged residential population.
    pub population: u32,
    /// The giant city's serial number in the region.
    pub city_serial_number: u32,
    /// The date the giant city was founded, in days.
    pub birth_date: u32,
}

impl GiantTileMeta {
    /// Describes the giant city of `plan`, placed where the block starts.
    pub fn for_plan(plan: &BlockPlan, name: &str) -> Self {
        Self {
            tile_x: plan.spec.origin_x,
            tile_y: plan.spec.origin_y,
            size: plan.spec.size,
            name: name.to_owned(),
            base_elevation: plan.base_elevation,
            host_version: String::new(),
            established: None,
        }
    }

    /// The same tile, placed at the region unit `(tile_x, tile_y)`.
    #[must_use]
    pub fn placed_at(mut self, tile_x: i32, tile_y: i32) -> Self {
        (self.tile_x, self.tile_y) = (tile_x, tile_y);
        self
    }

    /// The same tile, stamped with the version of the application that writes it.
    #[must_use]
    pub fn with_host_version(mut self, version: &str) -> Self {
        version.clone_into(&mut self.host_version);
        self
    }

    /// The same tile, shown by the region as the established city `city`.
    #[must_use]
    pub fn established(mut self, city: EstablishedCity) -> Self {
        self.established = Some(city);
        self
    }
}

fn put_u16(o: &mut Vec<u8>, v: u16) {
    o.extend_from_slice(&v.to_le_bytes());
}
fn put_u32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_le_bytes());
}
fn put_f32(o: &mut Vec<u8>, v: f32) {
    o.extend_from_slice(&v.to_le_bytes());
}

/// The terrain, vertex flag, edge and water records of the stitched terrain, with their keys.
pub fn encode_terrain_records(t: &StitchedTerrain) -> Vec<(TGI, Vec<u8>)> {
    encode_records(
        (t.vertices_x, t.vertices_z),
        RecordInput {
            terrain_type: t.terrain_type,
            min_height: t.min_height,
            max_height: t.max_height,
            misc_value: t.misc_value,
            altitudes: &t.altitudes,
            flags: &t.flags,
            water: &t.water,
        },
    )
}

/// The terrain records of one source city, in the layout the game writes. A city without water writes no water
/// record.
pub fn encode_tile_terrain_records(t: &TileTerrain) -> Vec<(TGI, Vec<u8>)> {
    let lo = t.altitudes.iter().copied().fold(f32::INFINITY, f32::min);
    let hi = t.altitudes.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    encode_records(
        t.vertices(),
        RecordInput {
            terrain_type: t.terrain_type,
            min_height: lo,
            max_height: hi,
            misc_value: t.misc_value,
            altitudes: &t.altitudes,
            flags: &t.flags,
            water: &t.water,
        },
    )
}

/// What the terrain records are made of.
#[derive(Clone, Copy)]
struct RecordInput<'a> {
    terrain_type: i32,
    min_height: f32,
    max_height: f32,
    misc_value: f32,
    altitudes: &'a [f32],
    flags: &'a [u16],
    water: &'a [[f32; WATER_FLOATS]],
}

fn encode_records((vx, vz): (usize, usize), t: RecordInput<'_>) -> Vec<(TGI, Vec<u8>)> {
    let key = |type_id, instance_id| TGI { type_id, group_id: TERRAIN_GROUP, instance_id };
    let mut out = Vec::with_capacity(8);

    let mut misc = Vec::new();
    put_u16(&mut misc, 2);
    put_u32(&mut misc, vx as u32);
    put_u32(&mut misc, vz as u32);
    put_u32(&mut misc, t.terrain_type.cast_unsigned());
    put_f32(&mut misc, t.min_height);
    put_f32(&mut misc, t.max_height);
    put_f32(&mut misc, t.misc_value);
    out.push((key(MISC_TYPE, 3), misc));

    let mut alt = Vec::with_capacity(2 + t.altitudes.len() * 4);
    put_u16(&mut alt, 2);
    t.altitudes.iter().for_each(|&a| put_f32(&mut alt, a));
    out.push((key(ALTITUDE_TYPE, 1), alt));

    let mut flags = Vec::with_capacity(2 + t.flags.len() * 2);
    put_u16(&mut flags, 1);
    t.flags.iter().for_each(|&f| put_u16(&mut flags, f));
    out.push((key(FLAGS_TYPE, 2), flags));

    // Edge 0 is the column x = 0, 1 the row z = 0, 2 the column x = vx - 1 and 3 the row z = vz - 1. A column
    // holds `vz` vertices and a row `vx`, so the strips of a rectangular city differ in length.
    for edge in 0..4usize {
        let len = if edge % 2 == 0 { vz } else { vx };
        let mut e = Vec::with_capacity(6 + len * 4);
        put_u16(&mut e, 1);
        put_u32(&mut e, len as u32);
        for i in 0..len {
            let (x, z) = match edge {
                0 => (0, i),
                1 => (i, 0),
                2 => (vx - 1, i),
                _ => (i, vz - 1),
            };
            put_f32(&mut e, t.altitudes[z * vx + x]);
        }
        out.push((key(ALTITUDE_TYPE, 100 + edge as u32), e));
    }

    if !t.water.is_empty() {
        let mut water = Vec::with_capacity(6 + t.water.len() * 32);
        put_u16(&mut water, 1);
        put_u32(&mut water, t.water.len() as u32);
        t.water.iter().flatten().for_each(|&f| put_f32(&mut water, f));
        out.push((key(WATER_TYPE, 4), water));
    }
    out
}

/// Why a city of `size` needs the `giant_city` mod, as its compatibility stamp says it: `"city of {w}x{h} cells"`.
pub fn giant_stamp_reason(size: BlockSize) -> String {
    let (w, h) = size.cells();
    format!("city of {w}x{h} cells")
}

/// The compatibility stamp that declares a city of `size` giant, in the host's own layout.
///
/// `host_version` is the version of the application that writes the tile (the stamp must name the build that reads
/// it back); an empty one means this crate's version.
pub fn giant_stamp(host_version: &str, size: BlockSize) -> Vec<u8> {
    let version = if host_version.is_empty() { env!("CARGO_PKG_VERSION") } else { host_version };
    encode_compat_stamp(&[CompatEntry {
        mod_id: GIANT_MOD_ID.to_owned(),
        version: version.to_owned(),
        reason: giant_stamp_reason(size),
    }])
}

/// The key of the compatibility stamp record.
pub fn compat_stamp_tgi() -> TGI {
    TGI { type_id: RECORD_TYPE, group_id: 0, instance_id: compat_stamp_key() }
}

/// Writes an unfounded city of `meta.size`: the regional record (the block's size in region units, never
/// established), the terrain and water records, the region-view pictures drawn from the terrain (see
/// [`crate::convert::thumbnail`]; sea at the level [`sea_level_for`] gives) and, when the original game has no city of that size, the
/// `giant_city` stamp naming the real cell dimensions. A block of an original size (a square of 1, 2 or 4 units)
/// gets no stamp: it is an ordinary city the original game opens.
pub fn write_unfounded_tile<W: Write + Seek>(
    w: &mut W,
    meta: &GiantTileMeta,
    terrain: &StitchedTerrain,
) -> io::Result<()> {
    write_unfounded_tile_with_pictures(w, meta, terrain, &[])
}

/// [`write_unfounded_tile`], with region-view pictures that are the source cities' own `pictures`, put together
/// where the region view drew them ([`composite_source_pictures`]) over the pictures drawn from the terrain: the
/// region looks as it did before the conversion. With no source pictures, or when the joined pictures are larger
/// than the game reads, the pictures drawn from the terrain are written instead.
pub fn write_unfounded_tile_with_pictures<W: Write + Seek>(
    w: &mut W,
    meta: &GiantTileMeta,
    terrain: &StitchedTerrain,
    pictures: &[SourcePictures],
) -> io::Result<()> {
    write_unfounded_tile_with_records(w, meta, terrain, pictures, &[])
}

/// [`write_unfounded_tile_with_pictures`], plus the `extra` records the unfounded city carries, written after its
/// terrain: the trees the flora simulator plants when the city is founded ([`crate::convert::flora::obliterated_flora_records`]).
/// With no extra records the tile is the same, byte for byte.
pub fn write_unfounded_tile_with_records<W: Write + Seek>(
    w: &mut W,
    meta: &GiantTileMeta,
    terrain: &StitchedTerrain,
    pictures: &[SourcePictures],
    extra: &[(TGI, Vec<u8>)],
) -> io::Result<()> {
    let expected = meta.size.vertices();
    let n = expected.0 * expected.1;
    if (terrain.vertices_x, terrain.vertices_z) != expected
        || terrain.altitudes.len() != n
        || terrain.flags.len() != n
        || !(terrain.water.is_empty() || terrain.water.len() == n)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "terrain of {}x{} vertices does not fit a city of {:?} vertices",
                terrain.vertices_x, terrain.vertices_z, expected
            ),
        ));
    }
    let mut dbpf = DBPFWriter::new(crate::convert::DBPF_TIMESTAMP);
    dbpf.enable_compression_all(true);
    let established = meta.established.unwrap_or_default();
    let regional = RegionalRecord {
        city_name: meta.name.clone(),
        established: u8::from(meta.established.is_some()),
        population: established.population,
        city_serial_number: established.city_serial_number,
        birth_date: established.birth_date,
        ..RegionalRecord::unfounded_block(
            meta.tile_x,
            meta.tile_y,
            meta.size.width(),
            meta.size.height(),
            meta.base_elevation,
        )
    };
    let regional_key = TGI { type_id: REGIONAL_TYPE, group_id: REGIONAL_GROUP, instance_id: 0 };
    dbpf.write_record(w, regional_key, &crate::convert::scan::encode_regional_record(&regional))?;
    for (tgi, bytes) in encode_terrain_records(terrain) {
        dbpf.write_record(w, tgi, &bytes)?;
    }
    for (tgi, bytes) in extra {
        dbpf.write_record(w, *tgi, bytes)?;
    }
    // The region-view pictures, stored as the game stores them (PNG files are not compressed again). Without them
    // the region view would draw its default unit tile over every unit of the city.
    let drawn = render_region_thumbnail(terrain, meta.size, sea_level_for(meta.base_elevation));
    let joined = composite_source_pictures(drawn.as_ref(), meta.size, pictures);
    let records = joined.as_ref().and_then(thumbnail_records).or_else(|| drawn.as_ref().and_then(thumbnail_records));
    if let Some(records) = records {
        dbpf.enable_compression_all(false);
        for (tgi, bytes) in records {
            dbpf.write_record(w, tgi, &bytes)?;
        }
        dbpf.enable_compression_all(true);
    }
    if meta.size.needs_giant_city_mod() {
        dbpf.write_record(w, compat_stamp_tgi(), &giant_stamp(&meta.host_version, meta.size))?;
    }
    dbpf.flush(w, crate::convert::DBPF_TIMESTAMP)
}

/// Writes the unfounded giant city to the file `path` of `fs`.
pub fn write_unfounded_tile_file(
    fs: &dyn RegionFs,
    path: &Path,
    meta: &GiantTileMeta,
    terrain: &StitchedTerrain,
) -> io::Result<()> {
    write_unfounded_tile_file_with_pictures(fs, path, meta, terrain, &[])
}

/// Writes the unfounded giant city to the file `path` of `fs`, its region-view pictures joined from the source
/// cities' `pictures` ([`write_unfounded_tile_with_pictures`]).
pub fn write_unfounded_tile_file_with_pictures(
    fs: &dyn RegionFs,
    path: &Path,
    meta: &GiantTileMeta,
    terrain: &StitchedTerrain,
    pictures: &[SourcePictures],
) -> io::Result<()> {
    write_unfounded_tile_file_with_records(fs, path, meta, terrain, pictures, &[])
}

/// Writes the unfounded giant city to the file `path` of `fs`, with its pictures and `extra` records
/// ([`write_unfounded_tile_with_records`]).
pub fn write_unfounded_tile_file_with_records(
    fs: &dyn RegionFs,
    path: &Path,
    meta: &GiantTileMeta,
    terrain: &StitchedTerrain,
    pictures: &[SourcePictures],
    extra: &[(TGI, Vec<u8>)],
) -> io::Result<()> {
    let mut buf = Cursor::new(Vec::new());
    write_unfounded_tile_with_records(&mut buf, meta, terrain, pictures, extra)?;
    fs.write(path, &buf.into_inner())
}

/// A path in a form two spellings of the same file share: absolute and without `.`/`..` when the file exists, and
/// lowercase on Windows, whose file names ignore case.
fn comparable(fs: &dyn RegionFs, path: &Path) -> PathBuf {
    let resolved = fs.canonicalize(path).unwrap_or_else(|_| lexical(path));
    if cfg!(windows) { PathBuf::from(resolved.to_string_lossy().to_lowercase()) } else { resolved }
}

pub(crate) use crate::convert::fs::lexical;

/// The entries of `src` the converted region keeps: everything except the cities `plan` replaces. Paths are
/// matched after canonicalisation, so `./x/../c0.sc4` and `c0.sc4` are the same city.
pub fn kept_region_entries(fs: &dyn RegionFs, src: &Path, plan: &BlockPlan) -> io::Result<Vec<PathBuf>> {
    let replaced: Vec<PathBuf> = plan.tiles.iter().map(|t| comparable(fs, &t.tile.path)).collect();
    let mut kept: Vec<PathBuf> =
        fs.list(src)?.into_iter().map(|e| e.path).filter(|path| !replaced.contains(&comparable(fs, path))).collect();
    kept.sort();
    Ok(kept)
}

/// Copies the directory `src` into `dst`, subdirectories included, and returns how many files were copied.
/// `skip` is a directory that is not entered (the destination, when it lies inside the source). Linked folders are
/// left out ([`EntryKind::Other`]); a linked file is copied as the file it names.
fn copy_tree(fs: &dyn RegionFs, src: &Path, dst: &Path, skip: &Path) -> io::Result<usize> {
    fs.create_dir_all(dst)?;
    let mut copied = 0;
    for entry in fs.list(src)? {
        let Some(name) = entry.path.file_name() else { continue };
        match entry.kind {
            EntryKind::Dir if comparable(fs, &entry.path) != skip => {
                copied += copy_tree(fs, &entry.path, &dst.join(name), skip)?;
            }
            EntryKind::File => {
                fs.write(&dst.join(name), &fs.read(&entry.path)?)?;
                copied += 1;
            }
            EntryKind::Dir | EntryKind::Other => {}
        }
    }
    Ok(copied)
}

/// Copies a region to `dst`, replacing the cities of the block with the giant city: every file of `src` is copied
/// except the block's cities and `config.bmp`, whose block is painted as one city of the block's size
/// ([`paint_block`]), and the giant tile at
/// `giant_tile` is added as `giant_name`. Subdirectories are copied with everything in them, linked folders left out
/// ([`copy_tree`]). Returns how many files were copied from `src`.
pub fn copy_region_keeping_others(
    fs: &dyn RegionFs,
    src: &Path,
    dst: &Path,
    plan: &BlockPlan,
    giant_tile: &Path,
    giant_name: &str,
) -> io::Result<usize> {
    fs.create_dir_all(dst)?;
    let skip = comparable(fs, dst);
    let mut copied = 0;
    for path in kept_region_entries(fs, src, plan)? {
        let Some(name) = path.file_name() else { continue };
        match fs.kind(&path) {
            Some(EntryKind::Dir) => {
                if comparable(fs, &path) != skip {
                    copied += copy_tree(fs, &path, &dst.join(name), &skip)?;
                }
            }
            Some(EntryKind::File) if name.eq_ignore_ascii_case("config.bmp") => {
                let painted = paint_block(&fs.read(&path)?, plan.spec.origin_x, plan.spec.origin_y, plan.spec.size)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                fs.write(&dst.join(name), &painted)?;
                copied += 1;
            }
            Some(EntryKind::File) => {
                fs.write(&dst.join(name), &fs.read(&path)?)?;
                copied += 1;
            }
            Some(EntryKind::Other) | None => {}
        }
    }
    fs.write(&dst.join(giant_name), &fs.read(giant_tile)?)?;
    Ok(copied)
}
