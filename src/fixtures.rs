//! Regions of synthetic cities for the mod's tests.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use avenue_dbpf::dbpf::TGI;

use crate::convert::config_bmp::giant_config_bmp;
use crate::convert::driver::{SourceTile, TileContent};
use crate::convert::fs::RegionFs;
use crate::convert::scan::{BlockSize, REGIONAL_GROUP, REGIONAL_TYPE, RegionalRecord, encode_regional_record};
use crate::convert::seam::{EdgeMask, NetType};
use crate::convert::source::write_source_fixture_with_records;
use crate::convert::state::SourceCityState;
use crate::convert::stitch::TileTerrain;
use crate::convert::verify::LotRect;

/// The game's road network.
pub const ROAD: NetType = NetType(0);

/// A city of `units` region units at `(x, y)`: founded with a road across its middle row, a lot and a zone patch,
/// or a bare unfounded tile.
pub fn city(name: &str, units: i32, serial: u32, founded: bool) -> SourceTile {
    let cells = u16::try_from(units * 64).expect("a test city fits a u16 side");
    let (last, mid) = (cells - 1, cells / 2);
    let ew = EdgeMask::EAST | EdgeMask::WEST;
    let content = if founded {
        TileContent {
            lots: vec![LotRect { id: 1, x: 3, z: 3, width: 2, depth: 2 }],
            zone_cells: vec![(10, 10, 1), (11, 10, 1)],
            network_cells: (0..=last).map(|cx| (ROAD, cx, mid, ew)).collect(),
            neighbor_connections: vec![(0, mid), (last, mid)],
            ..TileContent::default()
        }
    } else {
        TileContent::default()
    };
    SourceTile {
        terrain: TileTerrain::flat(usize::from(cells), 100.0),
        state: SourceCityState {
            name: name.to_owned(),
            city_serial_number: serial,
            funds: if founded { 10_000 } else { 0 },
            outstanding_bond_principal: 0,
            date: if founded { 2_451_545 } else { 0 },
            birth_date: if founded { 2_451_000 } else { 0 },
            population: if founded { 1_000 } else { 0 },
            taxes: BTreeMap::from([(0, 9.0)]),
            available_ordinances: BTreeSet::new(),
            enacted_ordinances: BTreeSet::new(),
        },
        content,
        flora: Vec::new(),
    }
}

/// Writes a region of `region` units a side into `dir` of `fs`: its `config.bmp`, and cities of `units` units
/// covering the `block` × `block` units at its corner, named `c<x>_<y>`.
pub fn write_region(fs: &dyn RegionFs, dir: &Path, region: i32, block: i32, units: i32, founded: bool) {
    fs.create_dir_all(dir).unwrap();
    let size = BlockSize::new(region, region).unwrap();
    fs.write(&dir.join("config.bmp"), &giant_config_bmp(size)).unwrap();
    let mut serial = 0;
    let step = usize::try_from(units).expect("a city spans region units");
    for y in (0..block).step_by(step) {
        for x in (0..block).step_by(step) {
            serial += 1;
            let name = format!("c{x}_{y}");
            let rec = RegionalRecord {
                city_name: name.clone(),
                established: u8::from(founded),
                ..RegionalRecord::unfounded(x, y, units, 250.0)
            };
            let key = TGI { type_id: REGIONAL_TYPE, group_id: REGIONAL_GROUP, instance_id: 0 };
            let path = dir.join(format!("City - {name}.sc4"));
            let records = [(key, encode_regional_record(&rec))];
            write_source_fixture_with_records(fs, &path, &city(&name, units, serial, founded), &records).unwrap();
        }
    }
}
