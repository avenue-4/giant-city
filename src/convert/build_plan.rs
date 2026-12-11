//! The giant city's build plan: what the game builds when the giant city is first opened, so the content of the
//! founded source cities is there again.
//!
//! The giant city is written as an unfounded tile: its terrain and trees are records the game reads when it builds
//! a city from a tile. Everything else the source cities held is rebuilt by the game itself, with the same build
//! commands a player's tools issue: every network piece is dragged again, every lot of a known lot configuration is
//! placed again over the same cells with the same facing, the zoned cells no lot covers are zoned again, and the
//! drags along the inner seams join the networks of neighbouring source cities. Building through the game keeps
//! every manager, grid and simulator of the giant city consistent with what it holds, which copying the source
//! cities' objects one by one could not.
//!
//! The plan is one record of the tile, keyed by [`BUILD_PLAN_TGI`]: a flat little-endian table, in giant-city cells.
//! The game ignores the record; Avenue's `giant_city` mod applies it once, when the giant city is first opened.

use std::io::{self, Cursor, Read, Seek};
use std::path::Path;

use avenue_dbpf::dbpf::{DBPF, TGI};

use crate::convert::fs::RegionFs;

use crate::convert::founded::LotBuild;
use crate::convert::seam::{Cell, EdgeMask, NetType};

/// The key of the build plan record in the giant city's tile.
pub const BUILD_PLAN_TGI: TGI = TGI { type_id: 0x5c4a_6e12, group_id: 0x5c4a_6e01, instance_id: 1 };
/// The version of the record's layout.
const PLAN_VERSION: u16 = 1;
/// The longest city name the record accepts; a damaged length must not drive a huge allocation.
const MAX_NAME: usize = 1024;

/// What the game builds when the giant city is first opened, in giant-city cells.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuildPlan {
    /// The giant city's name.
    pub name: String,
    /// The merged treasury the city starts with.
    pub funds: i64,
    /// The merged population, which the region view shows until the city is simulated.
    pub population: u64,
    /// The latest date of the source cities.
    pub date: u32,
    /// Every network piece, with the sides it connects to.
    pub networks: Vec<(NetType, u16, u16, EdgeMask)>,
    /// The drags that join the networks of two source cities across an inner seam.
    pub seam_drags: Vec<(NetType, Cell, Cell)>,
    /// Every zoned cell, with its zone type.
    pub zones: Vec<(u16, u16, u8)>,
    /// Every lot. A lot of lot configuration 0 is only known by its cells and is not placed again.
    pub lots: Vec<LotBuild>,
    /// The classes of the source saves the giant city does not carry over, such as a plugin's own.
    pub dropped_classes: Vec<u32>,
}

impl BuildPlan {
    /// Whether the plan builds nothing.
    pub fn is_empty(&self) -> bool {
        self.networks.is_empty() && self.seam_drags.is_empty() && self.zones.is_empty() && self.lots.is_empty()
    }

    /// The record's bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::new();
        let len = |o: &mut Vec<u8>, n: usize| o.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
        o.extend_from_slice(&PLAN_VERSION.to_le_bytes());
        len(&mut o, self.name.len());
        o.extend_from_slice(self.name.as_bytes());
        o.extend_from_slice(&self.funds.to_le_bytes());
        o.extend_from_slice(&self.population.to_le_bytes());
        o.extend_from_slice(&self.date.to_le_bytes());
        len(&mut o, self.networks.len());
        for &(net, x, z, mask) in &self.networks {
            o.push(net.0);
            o.extend_from_slice(&x.to_le_bytes());
            o.extend_from_slice(&z.to_le_bytes());
            o.push(mask.bits());
        }
        len(&mut o, self.seam_drags.len());
        for &(net, (x1, z1), (x2, z2)) in &self.seam_drags {
            o.push(net.0);
            for v in [x1, z1, x2, z2] {
                o.extend_from_slice(&v.to_le_bytes());
            }
        }
        len(&mut o, self.zones.len());
        for &(x, z, zone) in &self.zones {
            o.extend_from_slice(&x.to_le_bytes());
            o.extend_from_slice(&z.to_le_bytes());
            o.push(zone);
        }
        len(&mut o, self.lots.len());
        for lot in &self.lots {
            o.extend_from_slice(&lot.configuration.to_le_bytes());
            for v in [lot.x, lot.z, lot.width, lot.depth] {
                o.extend_from_slice(&v.to_le_bytes());
            }
            o.extend_from_slice(&[lot.facing, lot.zone_type, lot.wealth]);
        }
        len(&mut o, self.dropped_classes.len());
        self.dropped_classes.iter().for_each(|c| o.extend_from_slice(&c.to_le_bytes()));
        o
    }

    /// Decodes the record's bytes; `None` for a damaged record or a layout this version does not know.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader { data: bytes };
        if r.u16()? != PLAN_VERSION {
            return None;
        }
        let name = r.text()?;
        let (funds, population, date) = (r.u64()?.cast_signed(), r.u64()?, r.u32()?);
        let mut plan = Self { name, funds, population, date, ..Self::default() };
        for _ in 0..r.count(6)? {
            plan.networks.push((NetType(r.u8()?), r.u16()?, r.u16()?, EdgeMask::from_bits(r.u8()?)));
        }
        for _ in 0..r.count(9)? {
            plan.seam_drags.push((NetType(r.u8()?), (r.u16()?, r.u16()?), (r.u16()?, r.u16()?)));
        }
        for _ in 0..r.count(5)? {
            plan.zones.push((r.u16()?, r.u16()?, r.u8()?));
        }
        for _ in 0..r.count(15)? {
            let configuration = r.u32()?;
            let (x, z, width, depth) = (r.u16()?, r.u16()?, r.u16()?, r.u16()?);
            let (facing, zone_type, wealth) = (r.u8()?, r.u8()?, r.u8()?);
            plan.lots.push(LotBuild { configuration, x, z, width, depth, facing, zone_type, wealth });
        }
        for _ in 0..r.count(4)? {
            plan.dropped_classes.push(r.u32()?);
        }
        r.data.is_empty().then_some(plan)
    }
}

/// A little-endian reader that answers `None` instead of reading past the end.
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
}

/// Reads the build plan of the tile whose DBPF index is `dbpf`, from `reader`: `None` when the tile has none.
pub fn read_build_plan_from<R: Read + Seek>(dbpf: &DBPF, reader: &mut R) -> io::Result<Option<BuildPlan>> {
    let Some(entry) = dbpf.get_entry(&BUILD_PLAN_TGI) else { return Ok(None) };
    let bytes = dbpf.read_entry(reader, entry)?;
    BuildPlan::decode(&bytes)
        .map(Some)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the giant city's build plan is damaged"))
}

/// Reads the build plan of the tile at `path` of `fs`; see [`read_build_plan_from`].
pub fn read_build_plan(fs: &dyn RegionFs, path: &Path) -> io::Result<Option<BuildPlan>> {
    let mut reader = Cursor::new(fs.read(path)?);
    let dbpf = DBPF::read(&mut reader)?;
    read_build_plan_from(&dbpf, &mut reader)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> BuildPlan {
        BuildPlan {
            name: "Mega City".to_owned(),
            funds: -12_345,
            population: 37_622,
            date: 730_000,
            networks: vec![(NetType(0), 3, 4, EdgeMask::EAST | EdgeMask::WEST), (NetType(5), 300, 2, EdgeMask::ALL)],
            seam_drags: vec![(NetType(0), (127, 10), (128, 10))],
            zones: vec![(5, 6, 1), (200, 7, 9)],
            lots: vec![LotBuild {
                configuration: 0x6a8a_358f,
                x: 2,
                z: 40,
                width: 2,
                depth: 3,
                facing: 1,
                zone_type: 15,
                wealth: 2,
            }],
            dropped_classes: vec![0x1234_5678],
        }
    }

    /// Behaviour: a build plan round-trips through its record, and a damaged record (cut short, with trailing bytes,
    /// or with a count past its end) decodes to nothing without a huge allocation.
    /// Why: the plan is all the giant city keeps of its sources' content; a damaged one must be refused, not
    /// half-applied.
    #[test]
    fn the_plan_round_trips_and_damage_is_refused() {
        let plan = sample();
        let bytes = plan.encode();
        assert_eq!(BuildPlan::decode(&bytes), Some(plan));
        assert!(BuildPlan::decode(&bytes[..bytes.len() - 1]).is_none());
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(BuildPlan::decode(&trailing).is_none());
        let mut huge = PLAN_VERSION.to_le_bytes().to_vec();
        huge.extend_from_slice(&0u32.to_le_bytes());
        huge.extend_from_slice(&[0; 20]);
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(BuildPlan::decode(&huge).is_none());
        assert!(BuildPlan::default().is_empty() && !sample().is_empty());
    }
}
