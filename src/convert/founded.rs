//! Reading a city the game founded and saved.
//!
//! A save the game writes holds none of the converter's own records ([`crate::convert::source::STATE_TGI`]); everything the
//! converter needs is read from the game's records instead:
//!
//! * the regional record: the city's name, serial number, founding date and population;
//! * the budget's object: the funds and the principal still owed on bonds;
//! * the simulator's object: the city's date;
//! * the lot objects: for every lot, its lot configuration, its cells, its facing, its zone and its wealth;
//! * the class directory: every class the save holds objects of, with their count, which the class policy sorts
//!   into what the giant city keeps and what it drops ([`FoundedCity::dropped_classes`]).
//!
//! Network pieces are not decoded here: their layout is the engine's own, and the engine's network classes read
//! them.
//!
//! Every object of a class stream is `size u32, checksum u32, id, body`, with a 32-bit id up to save version 65 and
//! a 64-bit id after. The numeric class tags below are the save format's own and never leave this module.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek};

use avenue_dbpf::dbpf::{DBPF, TGI};

use crate::convert::driver::TileContent;
use crate::convert::flora::{
    CLASS_DIRECTORY, CLASS_GROUP, SAVE_VERSION_NO_RECORD, SAVE_VERSION_TGI, object_header_len,
};
use crate::convert::policy::{ClassPolicy, UnknownClasses};
use crate::convert::scan::{REGIONAL_GROUP, REGIONAL_TYPE, parse_regional_record};
use crate::convert::source::SourceError;
use crate::convert::state::SourceCityState;
use crate::convert::verify::LotRect;

/// The class of a lot.
const CLASS_LOT: u32 = 0xc9bd_5d4a;
/// The class of the budget simulator.
const CLASS_BUDGET: u32 = 0xe990_be01;
/// The class of the simulator that keeps the city's date.
const CLASS_SIMULATOR: u32 = 0x2990_c1e5;
/// The first lot layout with 16-bit cell coordinates.
const LOT_VERSION_WIDE: u16 = 9;
/// The newest lot layout.
const LOT_VERSION_NEWEST: u16 = 9;
/// The oldest lot layout with byte-sized cell coordinates; older ones store them as 32-bit integers.
const LOT_VERSION_BYTE_CELLS: u16 = 6;
/// The simulator layout whose date follows the eleven tick intervals.
const SIMULATOR_VERSION: u16 = 4;
/// Bytes of the simulator's body before its date: version, two flags, four counters and eleven intervals.
const SIMULATOR_DATE_OFFSET: usize = 2 + 1 + 1 + 4 * 4 + 11 * 5;
/// The zone type of a lot the player placed, rather than one grown on a zone.
pub const PLOPPED_ZONE: u8 = 15;
/// The zone types of residential, commercial and industrial zones.
const ZONED: std::ops::RangeInclusive<u8> = 1..=9;

/// One lot of a founded city, as the game rebuilds it: the lot configuration placed over the same cells with the
/// same facing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LotBuild {
    /// The lot configuration's id; a configuration no installed plugin defines cannot be rebuilt. 0 for zoned land
    /// nothing has grown on yet, which zoning it again rebuilds.
    pub configuration: u32,
    /// The lot's first cell and its extent in cells, along x and z.
    pub x: u16,
    /// The lot's first cell, along z.
    pub z: u16,
    /// The lot's extent in cells, along x.
    pub width: u16,
    /// The lot's extent in cells, along z.
    pub depth: u16,
    /// 0 to 3: the side of the lot its front faces.
    pub facing: u8,
    /// The zone the lot grew on (1 to 9), or [`PLOPPED_ZONE`] for a placed lot.
    pub zone_type: u8,
    /// The wealth level of the lot's occupants.
    pub wealth: u8,
}

impl LotBuild {
    /// The lot's cells, with `id`.
    pub fn rect(&self, id: u32) -> LotRect {
        LotRect { id, x: self.x, z: self.z, width: self.width, depth: self.depth }
    }

    /// Whether the lot grew on a residential, commercial or industrial zone.
    pub fn is_zoned(&self) -> bool {
        ZONED.contains(&self.zone_type)
    }

    /// The same lot shifted by `(dx, dz)` cells.
    #[must_use]
    pub fn shifted(self, dx: u16, dz: u16) -> Self {
        Self { x: self.x + dx, z: self.z + dz, ..self }
    }
}

/// Everything the converter reads from a founded city's save, besides its terrain, trees and network pieces.
#[derive(Clone, Debug, PartialEq)]
pub struct FoundedCity {
    /// The version of the save, which decides the width of object ids.
    pub save_version: u32,
    /// The city-wide state: treasury, date, population, taxes and ordinances.
    pub state: SourceCityState,
    /// Every lot, in the order the save holds them.
    pub lots: Vec<LotBuild>,
    /// Every class the save holds objects of, with how many.
    pub classes: BTreeMap<u32, u32>,
}

impl FoundedCity {
    /// The lots and zoned cells of the city, in its own cells. Each lot keeps its place in the list as its id
    /// (from 1), so [`TileContent::lot_builds`] and [`TileContent::lots`] line up.
    pub fn content(&self) -> TileContent {
        let mut content = TileContent::default();
        for (index, lot) in self.lots.iter().enumerate() {
            content.lots.push(lot.rect(index as u32 + 1));
            if lot.is_zoned() {
                for z in lot.z..lot.z + lot.depth {
                    for x in lot.x..lot.x + lot.width {
                        content.zone_cells.push((x, z, lot.zone_type));
                    }
                }
            }
        }
        content.lot_builds.clone_from(&self.lots);
        content.classes = self.classes.clone();
        content
    }

    /// The classes whose objects the giant city does not carry over, under `unknown` for classes the policy table
    /// does not list (a plugin's own). Fails with the first class `unknown` refuses.
    pub fn dropped_classes(&self, unknown: UnknownClasses) -> Result<Vec<u32>, u32> {
        let resolve = unknown.resolver();
        let mut dropped = Vec::new();
        for (&class, &count) in &self.classes {
            match resolve(class) {
                None => return Err(class),
                Some(ClassPolicy::Drop) if count > 0 => dropped.push(class),
                Some(_) => {}
            }
        }
        Ok(dropped)
    }
}

/// A little-endian reader that answers `None` instead of reading past the end.
struct Bytes<'a> {
    data: &'a [u8],
}

impl Bytes<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.data.split_first_chunk::<N>()?;
        self.data = rest;
        Some(*head)
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        self.data = self.data.get(n..)?;
        Some(())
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
    fn i32(&mut self) -> Option<i32> {
        self.take().map(i32::from_le_bytes)
    }
    fn i64(&mut self) -> Option<i64> {
        self.take().map(i64::from_le_bytes)
    }
    /// One cell coordinate of a lot of layout `version`.
    fn cell(&mut self, version: u16) -> Option<u16> {
        match version {
            v if v >= LOT_VERSION_WIDE => self.u16(),
            v if v >= LOT_VERSION_BYTE_CELLS => self.u8().map(u16::from),
            _ => self.i32().map(|v| u16::from(v as u8)),
        }
    }
}

/// The kinds of network piece a save holds, each in an object stream of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NetworkClass {
    /// A road, rail, street, avenue, highway or other surface piece.
    Piece,
    /// A piece with a model of its own, such as an intersection.
    Prebuilt,
    /// A bridge piece.
    Bridge,
    /// A water pipe piece.
    Pipe,
    /// A subway piece.
    Subway,
}

impl NetworkClass {
    /// Every kind, in the order they are read. Tunnel pieces are not among them: the network tool digs a tunnel
    /// again wherever a rebuilt road runs into a hillside.
    pub const ALL: [Self; 5] = [Self::Piece, Self::Prebuilt, Self::Bridge, Self::Pipe, Self::Subway];

    const fn class_id(self) -> u32 {
        match self {
            Self::Piece => 0xc9c0_5c6e,
            Self::Prebuilt => 0x49c1_a034,
            Self::Bridge => 0x49cc_1bcd,
            Self::Pipe => 0x49c0_5b9f,
            Self::Subway => 0xca16_374f,
        }
    }
}

/// One network object stream of a save, for the engine's network classes to read: the stream's bytes, and where
/// the body of each of its objects starts and ends.
#[derive(Clone, Debug, PartialEq)]
pub struct NetworkStream {
    /// The kind of network piece the stream holds.
    pub class: NetworkClass,
    /// The stream's raw bytes.
    pub bytes: Vec<u8>,
    /// The byte range of each object's body within `bytes`.
    pub bodies: Vec<std::ops::Range<usize>>,
}

/// The network object streams of the founded city whose save's DBPF index is `dbpf`, with the save's version; a
/// kind the save holds no objects of is left out.
pub fn read_network_streams_from<R: Read + Seek>(
    dbpf: &DBPF,
    reader: &mut R,
) -> Result<(u32, Vec<NetworkStream>), SourceError> {
    let mut record = |tgi: TGI| -> Result<Option<Vec<u8>>, SourceError> {
        Ok(dbpf.get_entry(&tgi).map(|entry| dbpf.read_entry(reader, entry)).transpose()?)
    };
    let save_version = record(SAVE_VERSION_TGI)?
        .and_then(|b| b.first_chunk::<4>().map(|v| u32::from_le_bytes(*v)))
        .unwrap_or(SAVE_VERSION_NO_RECORD);
    let header = object_header_len(save_version);
    let mut streams = Vec::new();
    for class in NetworkClass::ALL {
        let Some(bytes) = record(class_stream(class.class_id()))? else { continue };
        let bodies = object_bodies(&bytes, header).ok_or(SourceError::Damaged("network object stream"))?;
        let start = bytes.as_ptr() as usize;
        let bodies = bodies
            .iter()
            .map(|b| {
                let at = b.as_ptr() as usize - start;
                at..at + b.len()
            })
            .collect::<Vec<_>>();
        if !bodies.is_empty() {
            streams.push(NetworkStream { class, bytes, bodies });
        }
    }
    Ok((save_version, streams))
}

/// The network object streams of the save at `path` of `fs`; see [`read_network_streams_from`].
pub fn read_network_streams(
    fs: &dyn crate::convert::fs::RegionFs,
    path: &std::path::Path,
) -> Result<(u32, Vec<NetworkStream>), SourceError> {
    let mut reader = std::io::Cursor::new(fs.read(path)?);
    let dbpf = DBPF::read(&mut reader)?;
    read_network_streams_from(&dbpf, &mut reader)
}

/// The key of the class stream of `class`.
fn class_stream(class: u32) -> TGI {
    TGI { type_id: class, group_id: CLASS_GROUP, instance_id: 0 }
}

/// Whether the save is one the game wrote for a founded city: it lists its object streams in a class directory.
pub fn is_game_save(dbpf: &DBPF) -> bool {
    dbpf.get_entry(&class_stream(CLASS_DIRECTORY)).is_some()
}

/// The classes of a class directory with their object counts; `None` when it is damaged.
fn decode_directory(dir: &[u8]) -> Option<BTreeMap<u32, u32>> {
    let mut r = Bytes { data: dir };
    r.skip(4)?;
    let classes = r.u32()? as usize;
    r.skip(4)?;
    if classes.checked_mul(8)? > r.data.len() {
        return None;
    }
    let mut out = BTreeMap::new();
    for _ in 0..classes {
        let (class, count) = (r.u32()?, r.u32()?);
        *out.entry(class).or_default() += count;
    }
    Some(out)
}

/// The bodies of the objects of a class stream, in stream order; `None` when an object's size is damaged.
fn object_bodies(stream: &[u8], header_len: usize) -> Option<Vec<&[u8]>> {
    let mut bodies = Vec::new();
    let mut rest = stream;
    while !rest.is_empty() {
        let size = rest.first_chunk::<4>().map(|b| u32::from_le_bytes(*b) as usize)?;
        if size < header_len || size > rest.len() {
            return None;
        }
        bodies.push(&rest[header_len..size]);
        rest = &rest[size..];
    }
    Some(bodies)
}

/// Decodes the head of a lot's body: what the game needs to place the same lot again.
fn decode_lot(body: &[u8]) -> Option<LotBuild> {
    let mut r = Bytes { data: body };
    let version = r.u16()?;
    if version > LOT_VERSION_NEWEST {
        return None;
    }
    let configuration = r.u32()?;
    r.u8()?;
    let [x1, z1, x2, z2] = [r.cell(version)?, r.cell(version)?, r.cell(version)?, r.cell(version)?];
    if x2 < x1 || z2 < z1 {
        return None;
    }
    // The anchor cell, then the altitude, the slope when built and the slope now.
    r.cell(version)?;
    r.cell(version)?;
    r.skip(12)?;
    // The configuration's own size, before the facing turns it.
    r.cell(version)?;
    r.cell(version)?;
    let facing = r.u8()? & 3;
    // The lot's state and condition.
    r.skip(2)?;
    let zone_type = r.u8()?;
    let wealth = r.u8()?;
    Some(LotBuild { configuration, x: x1, z: z1, width: x2 - x1 + 1, depth: z2 - z1 + 1, facing, zone_type, wealth })
}

/// Reads the founded city whose save's DBPF index is `dbpf`, from `reader`.
///
/// The regional record must be there; a missing budget or simulator object leaves the funds or the date at 0,
/// as for a city that never ran.
pub fn read_founded_city_from<R: Read + Seek>(dbpf: &DBPF, reader: &mut R) -> Result<FoundedCity, SourceError> {
    let mut record = |tgi: TGI| -> Result<Option<Vec<u8>>, SourceError> {
        Ok(dbpf.get_entry(&tgi).map(|entry| dbpf.read_entry(reader, entry)).transpose()?)
    };
    let directory = record(class_stream(CLASS_DIRECTORY))?.ok_or(SourceError::MissingRecord("class directory"))?;
    let classes = decode_directory(&directory).ok_or(SourceError::Damaged("class directory"))?;
    let save_version = record(SAVE_VERSION_TGI)?
        .and_then(|b| b.first_chunk::<4>().map(|v| u32::from_le_bytes(*v)))
        .unwrap_or(SAVE_VERSION_NO_RECORD);
    let header = object_header_len(save_version);
    let regional = record(TGI { type_id: REGIONAL_TYPE, group_id: REGIONAL_GROUP, instance_id: 0 })?
        .ok_or(SourceError::MissingRecord("regional city"))?;
    let regional = parse_regional_record(&regional).ok_or(SourceError::Damaged("regional city"))?;

    let mut lots = Vec::new();
    if let Some(stream) = record(class_stream(CLASS_LOT))? {
        for body in object_bodies(&stream, header).ok_or(SourceError::Damaged("lot object stream"))? {
            lots.push(decode_lot(body).ok_or(SourceError::Damaged("lot"))?);
        }
    }
    let (mut funds, mut bonds) = (0, 0);
    if let Some(stream) = record(class_stream(CLASS_BUDGET))? {
        let bodies = object_bodies(&stream, header).ok_or(SourceError::Damaged("budget object stream"))?;
        if let Some(body) = bodies.first() {
            let mut r = Bytes { data: body };
            r.u16().ok_or(SourceError::Damaged("budget"))?;
            funds = r.i64().ok_or(SourceError::Damaged("budget"))?;
            // The funds as last announced, then the principal borrowed.
            r.i64().ok_or(SourceError::Damaged("budget"))?;
            bonds = r.i64().ok_or(SourceError::Damaged("budget"))?;
        }
    }
    let mut date = 0;
    if let Some(stream) = record(class_stream(CLASS_SIMULATOR))? {
        let bodies = object_bodies(&stream, header).ok_or(SourceError::Damaged("simulator object stream"))?;
        if let Some(body) = bodies.first()
            && body.first_chunk::<2>().map(|v| u16::from_le_bytes(*v)) == Some(SIMULATOR_VERSION)
        {
            let mut r = Bytes { data: body.get(SIMULATOR_DATE_OFFSET..).ok_or(SourceError::Damaged("simulator"))? };
            date = r.u32().ok_or(SourceError::Damaged("simulator"))?;
        }
    }
    // A tile the player never founded keeps no serial number of its own: the region gives one at the founding.
    let established = regional.established != 0;
    let state = SourceCityState {
        name: regional.city_name,
        city_serial_number: if established { regional.city_serial_number } else { 0 },
        funds,
        outstanding_bond_principal: bonds,
        date,
        birth_date: regional.birth_date,
        population: u64::from(regional.population),
        taxes: BTreeMap::new(),
        available_ordinances: BTreeSet::default(),
        enacted_ordinances: BTreeSet::default(),
    };
    Ok(FoundedCity { save_version, state, lots, classes })
}

#[cfg(test)]
mod tests;
