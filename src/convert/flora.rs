//! The trees of the source cities, carried into the giant city.
//!
//! A city's trees are flora occupants. A founded city keeps them in its save's object streams, in the stream of
//! the flora class. A city that was never founded keeps them as "obliterated flora": a count record and one record
//! per tree, which the flora simulator reads into the city when the tile is founded. The giant city is written
//! unfounded, so its trees are written in the second form ([`obliterated_flora_records`]); the game plants them when
//! the player founds it.
//!
//! [`FloraTree`] is one tree's serialized body, decoded field by field so the converter can move it, and encoded
//! back to exactly the same bytes. [`read_flora_from`] reads every tree of a source save, whichever form it uses.
//! [`transplant_flora`] shifts the trees of one source city by the city's offset inside the giant city and keeps
//! each tree on its ground: where the stitched or feathered terrain moved the ground under a tree, the tree moves
//! with it, at the same height above the ground as before.
//!
//! The numeric class, type and group tags below are the save format's own and never leave this module.

use std::fmt;
use std::io::{self, Cursor, Read, Seek};
use std::path::Path;

use avenue_dbpf::dbpf::{DBPF, TGI};

use crate::convert::cells_to_meters;
use crate::convert::fs::RegionFs;

use crate::convert::stitch::{StitchedTerrain, TileTerrain};

/// The class of a flora occupant in a save's object streams.
const FLORA_CLASS: u32 = 0xa9c0_5c85;
/// The group of every class's object stream and of the class directory.
pub(crate) const CLASS_GROUP: u32 = 0x299b_2d1b;
/// The type of the class directory record: which classes the save holds objects of, and how many.
pub(crate) const CLASS_DIRECTORY: u32 = 0x499b_23fe;
/// The record holding the save's format version.
pub(crate) const SAVE_VERSION_TGI: TGI = TGI { type_id: 0xea3f_f4f5, group_id: 0xea3f_f506, instance_id: 0xea3f_f4f5 };
/// The version of a save without a version record.
pub(crate) const SAVE_VERSION_NO_RECORD: u32 = 66;
/// The last save version whose objects carry a 32-bit id; later saves carry a 64-bit one.
const LAST_32_BIT_SAVE_VERSION: u32 = 65;
/// How many bytes of an object, from its id on, the object's checksum covers at most.
const CHECKSUM_MAX_BYTES: usize = 250_000;
/// The type of the obliterated-flora records.
const OBLITERATED_TYPE: u32 = 0xc9bb_3fc6;
/// The group of the obliterated-flora count record (instance 1).
const OBLITERATED_COUNT_GROUP: u32 = 0xc9bb_3fc7;
/// The group of each obliterated tree's record (instance = the tree's index).
const OBLITERATED_TREE_GROUP: u32 = 0x4a66_4f83;
/// The version every obliterated-flora record starts with.
const OBLITERATED_RECORD_VERSION: u16 = 0;
/// The most obliterated trees the flora simulator reads back from one city.
pub const MAX_OBLITERATED_TREES: usize = 1 << 20;

/// The versions a flora body is written with: the flora occupant's, the base occupant's and the property holders'.
const FLORA_VERSION: u16 = 3;
const OCCUPANT_VERSION: u16 = 4;
const HOLDER_VERSION: u16 = 2;
/// The occupant type of every flora occupant.
pub const FLORA_OCCUPANT_TYPE: u32 = 0x7475_8926;
/// The occupant flag of an occupant that sits in the occupant manager. The manager refuses an occupant that already
/// carries it, so a tree written for the flora simulator to insert must not.
pub const IN_MANAGER_FLAG: u8 = 1;
/// The occupant flags of a visible flora occupant, without [`IN_MANAGER_FLAG`].
pub const VISIBLE_FLORA_FLAGS: u8 = 4 | 8;
/// The occupant manager's cell box of an occupant whose box is not computed yet; the manager computes it again from
/// the position when the occupant is inserted.
pub const UNSET_MANAGER_BOX: [u8; 4] = [0xff, 0, 0, 0];
/// The lot tag of a tree that belongs to no lot.
pub const NO_LOT: u32 = u32::MAX;
/// The marker of a property value that is a serialized object rather than a plain value.
const SERIALIZED_OBJECT_MARKER: u32 = 0xa9be_e9ac;
/// Metres per city cell, and its inverse.
const CELL_METRES: f32 = 16.0;
const INV_CELL_METRES: f32 = 0.0625;

/// Why the trees of a save could not be read.
#[derive(Debug)]
pub enum FloraError {
    /// The save could not be read.
    Io(io::Error),
    /// The named record is damaged.
    Damaged(&'static str),
    /// One tree of a record cannot be read.
    Tree {
        /// The record the tree is in.
        form: &'static str,
        /// The tree's index within the record.
        index: usize,
    },
}

impl fmt::Display for FloraError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(inner) => write!(f, "I/O error: {inner}"),
            Self::Damaged(inner) => write!(f, "the {inner} is damaged"),
            Self::Tree { form, index } => write!(f, "tree {index} of the {form} cannot be read"),
        }
    }
}

impl std::error::Error for FloraError {}

impl From<io::Error> for FloraError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// One tree: the serialized body of a flora occupant, field by field.
#[derive(Clone, Debug, PartialEq)]
pub struct FloraTree {
    /// The base occupant's removal counter.
    pub removal_counter: u16,
    /// The base occupant's highlight.
    pub highlight: u8,
    /// The base occupant's flags as saved.
    pub flags: u8,
    /// The occupant type, [`FLORA_OCCUPANT_TYPE`] for every tree the game writes.
    pub occupant_type: u32,
    /// The occupant manager's cell box cached with the occupant ([`UNSET_MANAGER_BOX`] when not computed).
    pub manager_box: [u8; 4],
    /// The property holders exactly as saved: their versions, their properties and the default exemplar's key.
    pub holder: Vec<u8>,
    /// Which kind of tree this is.
    pub flora_type: u32,
    /// The position in metres: `x` and `z` across the city, `y` the height.
    pub position: [f32; 3],
    /// The date the tree was planted, in days.
    pub birth_date: u32,
    /// The date the tree last seeded, in days.
    pub last_seeding_date: u32,
    /// The growth state.
    pub state: i8,
    /// The tree's orientation, carried unchanged.
    pub orientation: u8,
    /// The lot the tree belongs to, carried unchanged.
    pub lot_tag: u32,
}

/// The property holders of a tree with no properties and no default exemplar.
const EMPTY_HOLDER: [u8; 20] = {
    let mut h = [0u8; 20];
    h[0] = HOLDER_VERSION as u8;
    h[2] = HOLDER_VERSION as u8;
    h
};

impl FloraTree {
    /// A grown tree of `flora_type` at `position`, with no properties and no lot, as the flora simulator would
    /// insert it.
    pub fn new(flora_type: u32, position: [f32; 3]) -> Self {
        Self {
            removal_counter: 0,
            highlight: 0,
            flags: VISIBLE_FLORA_FLAGS,
            occupant_type: FLORA_OCCUPANT_TYPE,
            manager_box: UNSET_MANAGER_BOX,
            holder: EMPTY_HOLDER.to_vec(),
            flora_type,
            position,
            birth_date: 0,
            last_seeding_date: 0,
            state: 0,
            orientation: 0,
            lot_tag: NO_LOT,
        }
    }

    /// Decodes a flora occupant's body. `None` when the body is not one, has a version the game does not write,
    /// holds a property whose value is a serialized object, or has bytes left over.
    pub fn decode(body: &[u8]) -> Option<Self> {
        let mut r = Bytes::new(body);
        if r.u16()? != FLORA_VERSION || r.u16()? != OCCUPANT_VERSION {
            return None;
        }
        let removal_counter = r.u16()?;
        let highlight = r.u8()?;
        let flags = r.u8()?;
        let occupant_type = r.u32()?;
        let manager_box = r.take::<4>()?;
        let holder_start = r.at;
        skip_holders(&mut r)?;
        let holder = body[holder_start..r.at].to_vec();
        let flora_type = r.u32()?;
        let position = [r.f32()?, r.f32()?, r.f32()?];
        let birth_date = r.u32()?;
        let last_seeding_date = r.u32()?;
        let state = i8::from_le_bytes(r.take::<1>()?);
        let orientation = r.u8()?;
        let lot_tag = r.u32()?;
        r.finished().then_some(Self {
            removal_counter,
            highlight,
            flags,
            occupant_type,
            manager_box,
            holder,
            flora_type,
            position,
            birth_date,
            last_seeding_date,
            state,
            orientation,
            lot_tag,
        })
    }

    /// Encodes the tree as the game serializes a flora occupant; the inverse of [`FloraTree::decode`].
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(46 + self.holder.len());
        o.extend_from_slice(&FLORA_VERSION.to_le_bytes());
        o.extend_from_slice(&OCCUPANT_VERSION.to_le_bytes());
        o.extend_from_slice(&self.removal_counter.to_le_bytes());
        o.push(self.highlight);
        o.push(self.flags);
        o.extend_from_slice(&self.occupant_type.to_le_bytes());
        o.extend_from_slice(&self.manager_box);
        o.extend_from_slice(&self.holder);
        o.extend_from_slice(&self.flora_type.to_le_bytes());
        self.position.iter().for_each(|v| o.extend_from_slice(&v.to_le_bytes()));
        o.extend_from_slice(&self.birth_date.to_le_bytes());
        o.extend_from_slice(&self.last_seeding_date.to_le_bytes());
        o.extend_from_slice(&self.state.to_le_bytes());
        o.push(self.orientation);
        o.extend_from_slice(&self.lot_tag.to_le_bytes());
        o
    }
}

/// A little-endian cursor over a record; every read fails on a short record.
struct Bytes<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Bytes<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let bytes = self.data.get(self.at..self.at.checked_add(N)?)?;
        self.at += N;
        bytes.try_into().ok()
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        let end = self.at.checked_add(n)?;
        (end <= self.data.len()).then(|| self.at = end)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
    fn f32(&mut self) -> Option<f32> {
        self.u32().map(f32::from_bits)
    }
    fn finished(&self) -> bool {
        self.at == self.data.len()
    }
}

/// Skips the exemplar property holder of an occupant: its version, the base holder (version, property count and
/// properties) and the default exemplar's key.
fn skip_holders(r: &mut Bytes) -> Option<()> {
    if r.u16()? != HOLDER_VERSION || r.u16()? != HOLDER_VERSION {
        return None;
    }
    let count = r.u32()?;
    for _ in 0..count {
        // The property id is written twice: once by the holder, once with the value.
        r.skip(8)?;
        if r.u32()? == SERIALIZED_OBJECT_MARKER {
            return None;
        }
        let value_type = r.u32()?;
        skip_value(r, value_type)?;
    }
    r.skip(12)
}

/// Skips a property value of `value_type`: a scalar, an array (a count, then its elements) or a string (a length
/// word whose top byte says whether the characters are bytes or 16-bit units).
fn skip_value(r: &mut Bytes, value_type: u32) -> Option<()> {
    let scalar = match value_type {
        0 => Some(0),
        1 | 5 | 11 | 12 => Some(1),
        2 | 6 => Some(2),
        3 | 7 | 9 => Some(4),
        4 | 8 | 10 => Some(8),
        _ => None,
    };
    if let Some(width) = scalar {
        return r.skip(width);
    }
    let element = match value_type {
        0x8000 | 0x8001 | 0x8005 | 0x800b | 0x8011 => 1,
        0x8002 | 0x8006 | 0x8010 => 2,
        0x8003 | 0x8007 | 0x8009 => 4,
        0x8004 | 0x8008 | 0x800a => 8,
        0x800c => {
            let word = r.u32()?;
            let chars = (word & 0x00ff_ffff) as usize;
            return match word >> 24 {
                0 => r.skip(chars),
                0x10 => r.skip(chars.checked_mul(2)?),
                _ => None,
            };
        }
        _ => return None,
    };
    let n = r.u32()? as usize;
    r.skip(n.checked_mul(element)?)
}

/// The checksum the game stores with every object of an object stream: CRC-32 with the polynomial `0x04C11DB7`,
/// most significant bit first, starting from all ones and without a final inversion.
fn object_checksum(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &b in bytes {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04c1_1db7 } else { crc << 1 };
        }
    }
    crc
}

/// The size of each object's header in a save of `save_version`: size, checksum and a 32-bit or 64-bit id.
pub(crate) fn object_header_len(save_version: u32) -> usize {
    if save_version <= LAST_32_BIT_SAVE_VERSION { 12 } else { 16 }
}

/// Splits an object stream into its objects (`size u32, checksum u32, id, body`, `size` counting the header) and
/// decodes each body as a tree.
fn decode_flora_stream(stream: &[u8], header_len: usize) -> Result<Vec<FloraTree>, FloraError> {
    let mut trees = Vec::new();
    let mut rest = stream;
    while !rest.is_empty() {
        let damaged = FloraError::Damaged("flora object stream");
        let size = rest.first_chunk::<4>().map(|b| u32::from_le_bytes(*b) as usize).ok_or(damaged)?;
        if size < header_len || size > rest.len() {
            return Err(FloraError::Damaged("flora object stream"));
        }
        let tree = FloraTree::decode(&rest[header_len..size])
            .ok_or(FloraError::Tree { form: "flora object stream", index: trees.len() })?;
        trees.push(tree);
        rest = &rest[size..];
    }
    Ok(trees)
}

/// Whether the class directory lists objects of the flora class; `None` when the directory is damaged.
fn directory_lists_flora(dir: &[u8]) -> Option<bool> {
    let mut r = Bytes::new(dir);
    r.skip(4)?;
    let classes = r.u32()?;
    r.skip(4)?;
    for _ in 0..classes {
        let (class, count) = (r.u32()?, r.u32()?);
        if class == FLORA_CLASS {
            return Some(count > 0);
        }
    }
    Some(false)
}

/// Reads every tree of the save whose DBPF index is `dbpf`, from `reader`.
///
/// A save the game wrote for a founded city holds its trees in the flora object stream, which the class directory
/// lists; any other save holds them, when it has any, as obliterated flora. A save with no trees gives an empty list.
pub fn read_flora_from<R: Read + Seek>(dbpf: &DBPF, reader: &mut R) -> Result<Vec<FloraTree>, FloraError> {
    let mut record = |tgi: TGI| -> io::Result<Option<Vec<u8>>> {
        dbpf.get_entry(&tgi).map(|entry| dbpf.read_entry(reader, entry)).transpose()
    };
    if let Some(dir) = record(TGI { type_id: CLASS_DIRECTORY, group_id: CLASS_GROUP, instance_id: 0 })?
        && directory_lists_flora(&dir).ok_or(FloraError::Damaged("class directory"))?
    {
        let version = record(SAVE_VERSION_TGI)?
            .and_then(|b| b.first_chunk::<4>().map(|v| u32::from_le_bytes(*v)))
            .unwrap_or(SAVE_VERSION_NO_RECORD);
        let stream = record(TGI { type_id: FLORA_CLASS, group_id: CLASS_GROUP, instance_id: 0 })?.unwrap_or_default();
        return decode_flora_stream(&stream, object_header_len(version));
    }
    let count_tgi = TGI { type_id: OBLITERATED_TYPE, group_id: OBLITERATED_COUNT_GROUP, instance_id: 1 };
    let Some(count) = record(count_tgi)? else { return Ok(Vec::new()) };
    let count = count.get(2..6).ok_or(FloraError::Damaged("obliterated flora count"))?;
    let count = u32::from_le_bytes(count.try_into().expect("four bytes")) as usize;
    // A damaged count must not drive more lookups than the simulator makes or than the save has records.
    let count = count.min(MAX_OBLITERATED_TREES).min(dbpf.entry_count());
    let mut trees = Vec::new();
    for index in 0..count {
        let tgi = TGI { type_id: OBLITERATED_TYPE, group_id: OBLITERATED_TREE_GROUP, instance_id: index as u32 };
        // The simulator skips a tree whose record is missing, and so does the converter.
        let Some(bytes) = record(tgi)? else { continue };
        let tree =
            bytes.get(2..).and_then(FloraTree::decode).ok_or(FloraError::Tree { form: "obliterated flora", index })?;
        trees.push(tree);
    }
    Ok(trees)
}

/// Reads every tree of the save at `path` of `fs`; see [`read_flora_from`].
pub fn read_flora(fs: &dyn RegionFs, path: &Path) -> Result<Vec<FloraTree>, FloraError> {
    let mut reader = Cursor::new(fs.read(path)?);
    let dbpf = DBPF::read(&mut reader)?;
    read_flora_from(&dbpf, &mut reader)
}

/// The obliterated-flora records of `trees`, the form the flora simulator plants into a city when its unfounded
/// tile is founded: a count record, then one record per tree. No trees give no records.
pub fn obliterated_flora_records(trees: &[FloraTree]) -> Vec<(TGI, Vec<u8>)> {
    if trees.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(trees.len() + 1);
    let mut count = OBLITERATED_RECORD_VERSION.to_le_bytes().to_vec();
    count.extend_from_slice(&u32::try_from(trees.len()).unwrap_or(u32::MAX).to_le_bytes());
    out.push((TGI { type_id: OBLITERATED_TYPE, group_id: OBLITERATED_COUNT_GROUP, instance_id: 1 }, count));
    for (index, tree) in trees.iter().enumerate() {
        let mut bytes = OBLITERATED_RECORD_VERSION.to_le_bytes().to_vec();
        bytes.extend_from_slice(&tree.encode());
        let tgi = TGI { type_id: OBLITERATED_TYPE, group_id: OBLITERATED_TREE_GROUP, instance_id: index as u32 };
        out.push((tgi, bytes));
    }
    out
}

/// The records a founded city's save holds its `trees` in, as a save of `save_version` lays them out: the version
/// record, a class directory that lists only the flora class, and the flora object stream (objects numbered from 1,
/// each with its checksum). Meant for fixtures standing in for a save the game wrote.
pub fn flora_class_records(trees: &[FloraTree], save_version: u32) -> Vec<(TGI, Vec<u8>)> {
    let header_len = object_header_len(save_version);
    let mut stream = Vec::new();
    for (index, tree) in trees.iter().enumerate() {
        let body = tree.encode();
        let size = header_len + body.len();
        let start = stream.len();
        stream.extend_from_slice(&u32::try_from(size).unwrap_or(u32::MAX).to_le_bytes());
        stream.extend_from_slice(&[0; 4]);
        let id = index as u64 + 1;
        if header_len == 12 {
            stream.extend_from_slice(&(id as u32).to_le_bytes());
        } else {
            stream.extend_from_slice(&id.to_le_bytes());
        }
        stream.extend_from_slice(&body);
        let covered = &stream[start + 8..start + size.min(8 + CHECKSUM_MAX_BYTES)];
        let checksum = object_checksum(covered);
        stream[start + 4..start + 8].copy_from_slice(&checksum.to_le_bytes());
    }
    let mut dir = Vec::with_capacity(20);
    let count = u32::try_from(trees.len()).unwrap_or(u32::MAX);
    for v in [1, 1, 0, FLORA_CLASS, count] {
        dir.extend_from_slice(&v.to_le_bytes());
    }
    let version = if save_version <= LAST_32_BIT_SAVE_VERSION {
        save_version.to_le_bytes().to_vec()
    } else {
        u64::from(save_version).to_le_bytes().to_vec()
    };
    vec![
        (SAVE_VERSION_TGI, version),
        (TGI { type_id: CLASS_DIRECTORY, group_id: CLASS_GROUP, instance_id: 0 }, dir),
        (TGI { type_id: FLORA_CLASS, group_id: CLASS_GROUP, instance_id: 0 }, stream),
    ]
}

/// The cell under the point `(x, z)` of a terrain of `vertices` vertices a side, the way the game picks it (the
/// last cell owns the far edge), or `None` outside the terrain.
fn cell_under((vertices_x, vertices_z): (usize, usize), x: f32, z: f32) -> Option<(usize, usize)> {
    let (cells_x, cells_z) = (vertices_x.checked_sub(1)?, vertices_z.checked_sub(1)?);
    if cells_x == 0 || cells_z == 0 {
        return None;
    }
    let inside = x >= 0.0 && z >= 0.0 && x <= cells_x as f32 * CELL_METRES && z <= cells_z as f32 * CELL_METRES;
    inside.then(|| {
        let cx = ((x * INV_CELL_METRES).floor() as usize).min(cells_x - 1);
        let cz = ((z * INV_CELL_METRES).floor() as usize).min(cells_z - 1);
        (cx, cz)
    })
}

/// The ground height at the point `(x, z)` of the terrain whose vertex altitudes are `altitudes`, row by row, as the
/// game computes it: each cell is split into two triangles along the diagonal from its `(0, 0)` corner to its
/// `(1, 1)` corner, and the height is the plane of the triangle holding the point. Outside the terrain, 0.
pub fn ground_altitude(altitudes: &[f32], vertices: (usize, usize), x: f32, z: f32) -> f32 {
    if altitudes.len() != vertices.0 * vertices.1 {
        return 0.0;
    }
    let Some((cx, cz)) = cell_under(vertices, x, z) else { return 0.0 };
    let w = vertices.0;
    let h00 = altitudes[cz * w + cx];
    let fx = x - cx as f32 * CELL_METRES;
    let fz = z - cz as f32 * CELL_METRES;
    let row1 = (cz + 1) * w + cx;
    let h11 = altitudes[row1 + 1];
    let k = if fz >= fx { row1 } else { cz * w + cx + 1 };
    let hi = if fx <= fz { fz } else { fx };
    let lo = if fz >= fx { fx } else { fz };
    let hk = altitudes[k];
    ((h11 - hk) * lo + (hk - h00) * hi) * INV_CELL_METRES + h00
}

/// The bit patterns of the four corner altitudes of cell `(cx, cz)`.
fn cell_corners(altitudes: &[f32], w: usize, (cx, cz): (usize, usize)) -> [u32; 4] {
    let (row0, row1) = (cz * w + cx, (cz + 1) * w + cx);
    [altitudes[row0], altitudes[row0 + 1], altitudes[row1], altitudes[row1 + 1]].map(f32::to_bits)
}

/// The `trees` of the source city with terrain `source`, moved into the giant city with terrain `giant`, where the
/// city's cell `(0, 0)` lies at the giant city's cell `offset_cells`.
///
/// Every tree is shifted by the offset in metres, the way the engine moves a transplanted occupant: its cached cell
/// box is reset and the in-manager flag cleared, so the flora simulator inserts it afresh. Its height follows the
/// ground: where the giant city's cell under the tree has the same corner altitudes as the source city's, the
/// height is kept to the bit; elsewhere (a seam the stitch reconciled or the feathering smoothed) the tree keeps its
/// height above the ground, `y = ground after + (y - ground before)`, so a tree that stood on the ground stands on it
/// again. A tree outside its own city, or at a position that is not a number, cannot have been planted by the
/// game and is left out.
pub fn transplant_flora(
    trees: &[FloraTree],
    source: &TileTerrain,
    offset_cells: (i32, i32),
    giant: &StitchedTerrain,
) -> Vec<FloraTree> {
    let source_vertices = source.vertices();
    let giant_vertices = (giant.vertices_x, giant.vertices_z);
    let (dx, dz) = cells_to_meters(offset_cells.0, offset_cells.1);
    let (Ok(ox), Ok(oz)) = (usize::try_from(offset_cells.0), usize::try_from(offset_cells.1)) else {
        return Vec::new();
    };
    let fits = source.altitudes.len() == source_vertices.0 * source_vertices.1
        && giant.altitudes.len() == giant_vertices.0 * giant_vertices.1
        && ox + source_vertices.0 <= giant_vertices.0
        && oz + source_vertices.1 <= giant_vertices.1;
    if !fits {
        return Vec::new();
    }
    trees
        .iter()
        .filter_map(|tree| {
            let [x, y, z] = tree.position;
            let cell = cell_under(source_vertices, x, z)?;
            let (gx, gz) = (x + dx, z + dz);
            let same_ground = cell_corners(&source.altitudes, source_vertices.0, cell)
                == cell_corners(&giant.altitudes, giant_vertices.0, (cell.0 + ox, cell.1 + oz));
            let y = if same_ground {
                y
            } else {
                let before = ground_altitude(&source.altitudes, source_vertices, x, z);
                ground_altitude(&giant.altitudes, giant_vertices, gx, gz) + (y - before)
            };
            Some(FloraTree {
                flags: tree.flags & !IN_MANAGER_FLAG,
                manager_box: UNSET_MANAGER_BOX,
                position: [gx, y, gz],
                ..tree.clone()
            })
        })
        .collect()
}

/// A count and a fingerprint of a list of trees, so a verifier can compare two lists cheaply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FloraSummary {
    /// The number of trees.
    pub trees: usize,
    /// A hash of every tree's encoded body, in order.
    pub fingerprint: u64,
}

impl FloraSummary {
    /// Summarises `trees`.
    pub fn of(trees: &[FloraTree]) -> Self {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for tree in trees {
            for b in tree.encode() {
                hash = (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        Self { trees: trees.len(), fingerprint: hash }
    }
}

#[cfg(test)]
mod tests;
