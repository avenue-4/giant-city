//! Reading one source city from its `.sc4` save, and writing synthetic saves for tests.
//!
//! [`read_source_tile`] reads everything the converter needs from a city:
//!
//! * the terrain and water, from the game's own terrain records ([`crate::convert::stitch::read_tile_terrain_from`]);
//! * the city-wide state (treasury, dates, taxes, ordinances);
//! * the placed content: lots, zoned cells, network pieces with their connected sides, and neighbour connections;
//! * the trees, from the game's own flora records ([`crate::convert::flora::read_flora_from`]).
//!
//! A save the game wrote for a founded city is read from the game's own records ([`crate::convert::founded`]): the state
//! from its regional record, budget and simulator, the lots from its lot objects. Its network pieces are left to the
//! caller, which reads them with the engine's own network classes.
//!
//! A synthetic save holds the state and content in two records of its own, keyed by [`STATE_TGI`] and
//! [`CONTENT_TGI`]: flat little-endian tables of exactly the values [`SourceTile`] holds, written by
//! [`write_source_fixture`]. A save with neither the game's object streams nor these records is refused with
//! [`SourceError::MissingRecord`] rather than guessed at.
//!
//! Every record is looked up by its key, so the other records of a modded city (a plugin's own records, custom
//! building, prop and network exemplars, extra subfiles) are left untouched and never stop the read.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;

use avenue_dbpf::dbpf::{DBPF, TGI};
use avenue_dbpf::dbpf_writer::DBPFWriter;

use crate::convert::driver::{SourceTile, TileContent};
use crate::convert::flora::{FloraError, flora_class_records, read_flora_from};
use crate::convert::founded::{is_game_save, read_founded_city_from};
use crate::convert::fs::RegionFs;
use crate::convert::seam::{EdgeMask, NetType};
use crate::convert::state::SourceCityState;
use crate::convert::stitch::{StitchError, encode_tile_terrain_records, read_tile_terrain_from};
use crate::convert::verify::LotRect;

/// Group of the converter's own records.
const SOURCE_GROUP: u32 = 0x5c4a_6e01;
/// The record of the city-wide state.
pub const STATE_TGI: TGI = TGI { type_id: 0x5c4a_6e10, group_id: SOURCE_GROUP, instance_id: 1 };
/// The record of the placed content.
pub const CONTENT_TGI: TGI = TGI { type_id: 0x5c4a_6e11, group_id: SOURCE_GROUP, instance_id: 1 };
/// Version of both records' layout.
const RECORD_VERSION: u16 = 1;
/// Longest city name the state record accepts; a damaged length must not drive a huge allocation.
const MAX_NAME: usize = 1024;
/// Save version the fixture's flora records are written for: the one Deluxe writes.
const FIXTURE_SAVE_VERSION: u32 = 66;

/// Why a source city could not be read.
#[derive(Debug)]
pub enum SourceError {
    /// The save file could not be read.
    Io(io::Error),
    /// The save's terrain records could not be read.
    Terrain(StitchError),
    /// The save lacks the named record.
    MissingRecord(&'static str),
    /// The named record is present but cannot be decoded.
    Damaged(&'static str),
    /// The save's trees could not be read.
    Flora(FloraError),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(inner) => write!(f, "I/O error: {inner}"),
            Self::Terrain(inner) => fmt::Display::fmt(inner, f),
            Self::MissingRecord(inner) => write!(f, "the save has no {inner} record"),
            Self::Damaged(inner) => write!(f, "the {inner} record is damaged"),
            Self::Flora(inner) => fmt::Display::fmt(inner, f),
        }
    }
}

impl std::error::Error for SourceError {}

impl From<io::Error> for SourceError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<StitchError> for SourceError {
    fn from(error: StitchError) -> Self {
        Self::Terrain(error)
    }
}

impl From<FloraError> for SourceError {
    fn from(error: FloraError) -> Self {
        Self::Flora(error)
    }
}

/// A little-endian reader over a record; every read can fail on a short record.
struct Reader<'a> {
    data: &'a [u8],
}

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.data.split_first_chunk::<N>()?;
        self.data = rest;
        Some(*head)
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
    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }
    fn i64(&mut self) -> Option<i64> {
        self.take().map(i64::from_le_bytes)
    }
    fn f32(&mut self) -> Option<f32> {
        self.u32().map(f32::from_bits)
    }
    /// A table length, checked against the bytes left so a damaged count cannot allocate more than the record holds.
    fn count(&mut self, entry_bytes: usize) -> Option<usize> {
        let n = self.u32()? as usize;
        (n.checked_mul(entry_bytes)? <= self.data.len()).then_some(n)
    }
    fn text(&mut self) -> Option<String> {
        let n = self.u32()? as usize;
        if n > MAX_NAME || n > self.data.len() {
            return None;
        }
        let (head, rest) = self.data.split_at(n);
        self.data = rest;
        String::from_utf8(head.to_vec()).ok()
    }
    fn finished(&self) -> bool {
        self.data.is_empty()
    }
}

fn put_u32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_le_bytes());
}
fn put_u16(o: &mut Vec<u8>, v: u16) {
    o.extend_from_slice(&v.to_le_bytes());
}
fn put_len(o: &mut Vec<u8>, n: usize) {
    put_u32(o, u32::try_from(n).unwrap_or(u32::MAX));
}

fn encode_state(s: &SourceCityState) -> Vec<u8> {
    let mut o = Vec::new();
    put_u16(&mut o, RECORD_VERSION);
    put_len(&mut o, s.name.len());
    o.extend_from_slice(s.name.as_bytes());
    put_u32(&mut o, s.city_serial_number);
    o.extend_from_slice(&s.funds.to_le_bytes());
    o.extend_from_slice(&s.outstanding_bond_principal.to_le_bytes());
    put_u32(&mut o, s.date);
    put_u32(&mut o, s.birth_date);
    o.extend_from_slice(&s.population.to_le_bytes());
    put_len(&mut o, s.taxes.len());
    for (&group, &rate) in &s.taxes {
        put_u32(&mut o, group);
        o.extend_from_slice(&rate.to_le_bytes());
    }
    for set in [&s.available_ordinances, &s.enacted_ordinances] {
        put_len(&mut o, set.len());
        for &id in set {
            put_u32(&mut o, id);
        }
    }
    o
}

fn decode_state(bytes: &[u8]) -> Option<SourceCityState> {
    let mut r = Reader { data: bytes };
    if r.u16()? != RECORD_VERSION {
        return None;
    }
    let name = r.text()?;
    let city_serial_number = r.u32()?;
    let funds = r.i64()?;
    let outstanding_bond_principal = r.i64()?;
    let date = r.u32()?;
    let birth_date = r.u32()?;
    let population = r.u64()?;
    let mut taxes = BTreeMap::new();
    for _ in 0..r.count(8)? {
        taxes.insert(r.u32()?, r.f32()?);
    }
    let mut ordinances = [BTreeSet::new(), BTreeSet::new()];
    for set in &mut ordinances {
        for _ in 0..r.count(4)? {
            set.insert(r.u32()?);
        }
    }
    let [available_ordinances, enacted_ordinances] = ordinances;
    r.finished().then_some(SourceCityState {
        name,
        city_serial_number,
        funds,
        outstanding_bond_principal,
        date,
        birth_date,
        population,
        taxes,
        available_ordinances,
        enacted_ordinances,
    })
}

fn encode_content(c: &TileContent) -> Vec<u8> {
    let mut o = Vec::new();
    put_u16(&mut o, RECORD_VERSION);
    put_len(&mut o, c.lots.len());
    for l in &c.lots {
        put_u32(&mut o, l.id);
        for v in [l.x, l.z, l.width, l.depth] {
            put_u16(&mut o, v);
        }
    }
    put_len(&mut o, c.zone_cells.len());
    for &(x, z, zone) in &c.zone_cells {
        put_u16(&mut o, x);
        put_u16(&mut o, z);
        o.push(zone);
    }
    put_len(&mut o, c.network_cells.len());
    for &(net, x, z, mask) in &c.network_cells {
        o.push(net.0);
        put_u16(&mut o, x);
        put_u16(&mut o, z);
        o.push(mask.bits());
    }
    put_len(&mut o, c.neighbor_connections.len());
    for &(x, z) in &c.neighbor_connections {
        put_u16(&mut o, x);
        put_u16(&mut o, z);
    }
    o
}

fn decode_content(bytes: &[u8]) -> Option<TileContent> {
    let mut r = Reader { data: bytes };
    if r.u16()? != RECORD_VERSION {
        return None;
    }
    let mut c = TileContent::default();
    for _ in 0..r.count(12)? {
        c.lots.push(LotRect { id: r.u32()?, x: r.u16()?, z: r.u16()?, width: r.u16()?, depth: r.u16()? });
    }
    for _ in 0..r.count(5)? {
        c.zone_cells.push((r.u16()?, r.u16()?, r.u8()?));
    }
    for _ in 0..r.count(6)? {
        let net = NetType(r.u8()?);
        c.network_cells.push((net, r.u16()?, r.u16()?, EdgeMask::from_bits(r.u8()?)));
    }
    for _ in 0..r.count(4)? {
        c.neighbor_connections.push((r.u16()?, r.u16()?));
    }
    r.finished().then_some(c)
}

/// Reads one source city from a save held in `reader`.
pub fn read_source_tile_from<R: Read + Seek>(reader: &mut R) -> Result<SourceTile, SourceError> {
    let terrain = read_tile_terrain_from(reader)?;
    reader.seek(SeekFrom::Start(0))?;
    let dbpf = DBPF::read(reader)?;
    let mut record = |tgi: &TGI, what: &'static str| -> Result<Vec<u8>, SourceError> {
        let entry = dbpf.get_entry(tgi).ok_or(SourceError::MissingRecord(what))?;
        Ok(dbpf.read_entry(reader, entry)?)
    };
    if dbpf.get_entry(&STATE_TGI).is_none() && is_game_save(&dbpf) {
        let city = read_founded_city_from(&dbpf, reader)?;
        let flora = read_flora_from(&dbpf, reader)?;
        return Ok(SourceTile { terrain, content: city.content(), state: city.state, flora });
    }
    let state = decode_state(&record(&STATE_TGI, "city state")?).ok_or(SourceError::Damaged("city state"))?;
    let content = decode_content(&record(&CONTENT_TGI, "city content")?).ok_or(SourceError::Damaged("city content"))?;
    let flora = read_flora_from(&dbpf, reader)?;
    Ok(SourceTile { terrain, state, content, flora })
}

/// Reads one source city from the save at `path` of `fs`.
pub fn read_source_tile(fs: &dyn RegionFs, path: &Path) -> Result<SourceTile, SourceError> {
    read_source_tile_from(&mut Cursor::new(fs.read(path)?))
}

/// Writes `tile` as a save [`read_source_tile`] reads back unchanged. Meant for tests and for building fixture
/// regions; the file holds the terrain records of the game, the state and content records of this module and, when
/// the city has trees, the game's flora records as a founded city of the current save version holds them.
pub fn write_source_fixture_to<W: Write + Seek>(w: &mut W, tile: &SourceTile) -> io::Result<()> {
    write_source_fixture_with_records_to(w, tile, &[])
}

/// [`write_source_fixture_to`], plus `extra` records written first (a regional record, or the records a modded
/// city carries). An extra record whose key is one of the fixture's own is replaced by the fixture's.
pub fn write_source_fixture_with_records_to<W: Write + Seek>(
    w: &mut W,
    tile: &SourceTile,
    extra: &[(TGI, Vec<u8>)],
) -> io::Result<()> {
    let mut dbpf = DBPFWriter::new(crate::convert::DBPF_TIMESTAMP);
    dbpf.enable_compression_all(true);
    for (tgi, bytes) in extra {
        dbpf.write_record(w, *tgi, bytes)?;
    }
    for (tgi, bytes) in encode_tile_terrain_records(&tile.terrain) {
        dbpf.write_record(w, tgi, &bytes)?;
    }
    dbpf.write_record(w, STATE_TGI, &encode_state(&tile.state))?;
    dbpf.write_record(w, CONTENT_TGI, &encode_content(&tile.content))?;
    if !tile.flora.is_empty() {
        for (tgi, bytes) in flora_class_records(&tile.flora, FIXTURE_SAVE_VERSION) {
            dbpf.write_record(w, tgi, &bytes)?;
        }
    }
    dbpf.flush(w, crate::convert::DBPF_TIMESTAMP)
}

/// Writes `tile` to the file at `path` of `fs`; see [`write_source_fixture_to`].
pub fn write_source_fixture(fs: &dyn RegionFs, path: &Path, tile: &SourceTile) -> io::Result<()> {
    write_source_fixture_with_records(fs, path, tile, &[])
}

/// Writes `tile` and the `extra` records to the file at `path` of `fs`; see [`write_source_fixture_with_records_to`].
pub fn write_source_fixture_with_records(
    fs: &dyn RegionFs,
    path: &Path,
    tile: &SourceTile,
    extra: &[(TGI, Vec<u8>)],
) -> io::Result<()> {
    let mut buf = Cursor::new(Vec::new());
    write_source_fixture_with_records_to(&mut buf, tile, extra)?;
    fs.write(path, &buf.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::flora::FloraTree;
    use crate::convert::fs::StdFs;
    use crate::convert::stitch::TileTerrain;

    fn sample() -> SourceTile {
        let mut terrain = TileTerrain::flat(64, 120.5);
        terrain.set_altitude(3, 4, 99.25);
        terrain.set_flags(3, 4, 0x4000);
        terrain.water[7] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
        terrain.terrain_type = 2;
        terrain.misc_value = 0.75;
        SourceTile {
            terrain,
            state: SourceCityState {
                name: "Ünïcode".to_owned(),
                city_serial_number: 42,
                funds: -5_000,
                outstanding_bond_principal: 25_000,
                date: 1_234,
                birth_date: 100,
                population: 98_765,
                taxes: BTreeMap::from([(0, 7.5), (3, 9.0)]),
                available_ordinances: BTreeSet::from([1, 2, 3]),
                enacted_ordinances: BTreeSet::from([2]),
            },
            content: TileContent {
                lots: vec![LotRect { id: 9, x: 20, z: 21, width: 4, depth: 3 }],
                zone_cells: vec![(30, 31, 3), (32, 31, 5)],
                network_cells: vec![
                    (NetType(1), 0, 10, EdgeMask::EAST | EdgeMask::WEST),
                    (NetType(2), 63, 10, EdgeMask::ALL),
                ],
                neighbor_connections: vec![(0, 5), (63, 5)],
                ..TileContent::default()
            },
            flora: vec![FloraTree::new(0x0a1b_2c3d, [100.5, 120.5, 200.25]), FloraTree::new(7, [1000.0, 99.0, 3.5])],
        }
    }

    #[test]
    fn read_source_tile_round_trips_a_synthetic_save() {
        let dir = crate::convert::test_support::tempdir().unwrap();
        let path = dir.path().join("c0.sc4");
        let tile = sample();
        write_source_fixture(&StdFs, &path, &tile).unwrap();
        assert_eq!(read_source_tile(&StdFs, &path).unwrap(), tile);
    }

    /// The trees are read from the game's flora records, so a converted city keeps the forests of its sources.
    #[test]
    fn the_trees_round_trip_through_the_games_flora_records() {
        let tile = sample();
        let mut buf = Cursor::new(Vec::new());
        write_source_fixture_to(&mut buf, &tile).unwrap();
        let bytes = buf.into_inner();
        let dbpf = DBPF::read(&mut Cursor::new(&bytes)).unwrap();
        assert!(dbpf.get_entry(&TGI { type_id: 0xa9c0_5c85, group_id: 0x299b_2d1b, instance_id: 0 }).is_some());
        assert_eq!(read_source_tile_from(&mut Cursor::new(bytes)).unwrap().flora, tile.flora);

        let bare = SourceTile { flora: Vec::new(), ..sample() };
        let mut buf = Cursor::new(Vec::new());
        write_source_fixture_to(&mut buf, &bare).unwrap();
        assert_eq!(read_source_tile_from(&mut Cursor::new(buf.into_inner())).unwrap(), bare);
    }

    #[test]
    fn a_city_without_water_round_trips_without_a_water_record() {
        let mut tile = sample();
        tile.terrain.water.clear();
        let mut buf = Cursor::new(Vec::new());
        write_source_fixture_to(&mut buf, &tile).unwrap();
        assert_eq!(read_source_tile_from(&mut Cursor::new(buf.into_inner())).unwrap(), tile);
    }

    #[test]
    fn a_save_without_the_converters_records_is_refused() {
        let tile = sample();
        let mut dbpf = DBPFWriter::new(crate::convert::DBPF_TIMESTAMP);
        let mut buf = Cursor::new(Vec::new());
        for (tgi, bytes) in encode_tile_terrain_records(&tile.terrain) {
            dbpf.write_record(&mut buf, tgi, &bytes).unwrap();
        }
        dbpf.flush(&mut buf, crate::convert::DBPF_TIMESTAMP).unwrap();
        let err = read_source_tile_from(&mut Cursor::new(buf.into_inner())).unwrap_err();
        assert!(matches!(err, SourceError::MissingRecord("city state")));
    }

    #[test]
    fn damaged_records_are_refused_without_a_huge_allocation() {
        // A content record that claims four billion lots.
        let mut bytes = RECORD_VERSION.to_le_bytes().to_vec();
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_content(&bytes).is_none());
        assert!(decode_content(&encode_content(&sample().content)[..10]).is_none());
        assert!(decode_state(&encode_state(&sample().state)[..10]).is_none());
        let mut trailing = encode_content(&sample().content);
        trailing.push(0);
        assert!(decode_content(&trailing).is_none());
    }
}
