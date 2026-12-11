//! The founded-save reader against a city the retail game saved, and against damaged or modded saves.

use std::io::Cursor;
use std::path::PathBuf;

use avenue_dbpf::dbpf_writer::DBPFWriter;

use super::*;
use crate::convert::source::read_source_tile_from;

/// A ten-year-old city of 128x128 cells the retail game saved (64-bit object ids).
fn retail_save() -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/E2E-Big-City-10y.sc4");
    std::fs::read(path).expect("the retail fixture save")
}

fn founded(bytes: &[u8]) -> Result<FoundedCity, SourceError> {
    let dbpf = DBPF::read(&mut Cursor::new(bytes)).unwrap();
    read_founded_city_from(&dbpf, &mut Cursor::new(bytes))
}

/// `bytes` with the class stream of `class` replaced by `stream` and, when `extra` is given, one more class listed
/// in the class directory.
fn with_stream(bytes: &[u8], class: u32, stream: &[u8], extra: Option<(u32, u32)>) -> Vec<u8> {
    let dbpf = DBPF::read(&mut Cursor::new(bytes)).unwrap();
    let mut out = Cursor::new(Vec::new());
    let mut writer = DBPFWriter::new(crate::convert::DBPF_TIMESTAMP);
    for entry in &dbpf.entries {
        let tgi = entry.tgi;
        let mut data = dbpf.read_entry(&mut Cursor::new(bytes), entry).unwrap();
        if tgi == class_stream(class) {
            data = stream.to_vec();
        }
        if let Some((clsid, count)) = extra
            && tgi == class_stream(CLASS_DIRECTORY)
        {
            let classes = u32::from_le_bytes(data[4..8].try_into().unwrap()) + 1;
            data[4..8].copy_from_slice(&classes.to_le_bytes());
            data.extend_from_slice(&clsid.to_le_bytes());
            data.extend_from_slice(&count.to_le_bytes());
        }
        writer.write_record(&mut out, tgi, &data).unwrap();
    }
    writer.flush(&mut out, crate::convert::DBPF_TIMESTAMP).unwrap();
    out.into_inner()
}

/// Behaviour: a city the retail game saved, which holds none of the converter's records, reads its name,
/// population, founding date and serial number from its regional record, its funds from the budget and its date
/// from the simulator, and every one of its 2303 lots with the lot configuration, cells, facing and zone the game
/// placed. Why: a founded city must be convertible as the game saved it; refusing it lost the player's city.
#[test]
fn a_retail_save_reads_its_state_and_every_lot() {
    let bytes = retail_save();
    let city = founded(&bytes).unwrap();
    let regional = crate::convert::scan::read_regional_record_from(&mut Cursor::new(&bytes)).unwrap();
    assert_eq!(city.save_version, 66);
    assert!(!city.state.name.is_empty());
    assert_eq!(city.state.name, regional.city_name);
    assert_eq!(city.state.population, 18_811);
    assert_eq!(city.state.city_serial_number, regional.city_serial_number);
    assert_eq!(city.state.birth_date, regional.birth_date);
    assert!(city.state.funds != 0, "the budget's funds are read");
    assert!(city.state.date > city.state.birth_date, "ten years after the founding: {:?}", city.state);
    assert_eq!(city.lots.len(), 2303);
    assert_eq!(city.classes.get(&CLASS_LOT), Some(&2303));
    assert_eq!(
        city.lots[0],
        LotBuild { configuration: 0x6a8a_358f, x: 2, z: 40, width: 2, depth: 3, facing: 0, zone_type: 15, wealth: 0 }
    );
    for lot in &city.lots {
        assert!(lot.x + lot.width <= 128 && lot.z + lot.depth <= 128, "{lot:?} lies inside the city");
        assert!(lot.facing < 4 && (lot.is_zoned() || lot.zone_type == PLOPPED_ZONE), "{lot:?}");
    }
    assert!(city.lots.iter().any(LotBuild::is_zoned), "grown lots");
    assert!(city.lots.iter().any(|l| l.facing == 1 && l.width != l.depth), "turned lots keep their cells");
}

/// Behaviour: the source reader reads a retail save without the converter's records: its terrain, its state, its
/// lots (with what rebuilds them) and the zoned cells under its grown lots, and its 1672 trees.
/// Why: the converter used to refuse such a save with "the save has no city state record".
#[test]
fn the_source_reader_takes_a_retail_save() {
    let bytes = retail_save();
    let tile = read_source_tile_from(&mut Cursor::new(&bytes)).unwrap();
    assert_eq!(tile.terrain.vertices(), (129, 129));
    assert_eq!(tile.state.population, 18_811);
    assert_eq!(tile.content.lots.len(), 2303);
    assert_eq!(tile.content.lot_builds.len(), 2303);
    for (index, (rect, build)) in tile.content.lots.iter().zip(&tile.content.lot_builds).enumerate() {
        assert_eq!(*rect, build.rect(index as u32 + 1));
    }
    let zoned: usize = tile
        .content
        .lot_builds
        .iter()
        .filter(|l| l.is_zoned())
        .map(|l| usize::from(l.width) * usize::from(l.depth))
        .sum();
    assert_eq!(tile.content.zone_cells.len(), zoned);
    assert_eq!(tile.flora.len(), 1672);
}

/// Behaviour: a class a plugin added to a save is dropped and named under [`UnknownClasses::Drop`], the default,
/// and refused under [`UnknownClasses::Refuse`]; the game's transient classes are dropped either way and the
/// placed objects never are. Why: modded cities must convert without losing what the giant city can hold.
#[test]
fn a_plugins_class_is_dropped_unless_refused() {
    let plugin_class = 0x1234_5678;
    let bytes = retail_save();
    let lots = DBPF::read(&mut Cursor::new(&bytes))
        .map(|d| d.read_entry(&mut Cursor::new(&bytes), d.get_entry(&class_stream(CLASS_LOT)).unwrap()).unwrap())
        .unwrap();
    let modded = with_stream(&bytes, CLASS_LOT, &lots, Some((plugin_class, 3)));
    let city = founded(&modded).unwrap();
    assert_eq!(city.classes.get(&plugin_class), Some(&3));
    let dropped = city.dropped_classes(UnknownClasses::Drop).unwrap();
    assert!(dropped.contains(&plugin_class));
    assert!(!dropped.contains(&CLASS_LOT));
    assert_eq!(city.dropped_classes(UnknownClasses::Refuse), Err(plugin_class));
}

/// Behaviour: a lot stream whose object size runs past its end, or whose lot has a newer layout than the game
/// writes, is refused as damaged, and a save without a class directory is not a game save.
/// Why: a damaged save must fail the conversion with a message, never panic or misplace lots.
#[test]
fn damaged_lots_are_refused_without_a_panic() {
    let bytes = retail_save();
    let mut overlong = 1000u32.to_le_bytes().to_vec();
    overlong.extend_from_slice(&[0; 20]);
    let err = founded(&with_stream(&bytes, CLASS_LOT, &overlong, None)).unwrap_err();
    assert!(matches!(err, SourceError::Damaged("lot object stream")), "{err:?}");
    let mut newer = 40u32.to_le_bytes().to_vec();
    newer.extend_from_slice(&[0; 12]);
    newer.extend_from_slice(&10u16.to_le_bytes());
    newer.extend_from_slice(&[0; 22]);
    let err = founded(&with_stream(&bytes, CLASS_LOT, &newer, None)).unwrap_err();
    assert!(matches!(err, SourceError::Damaged("lot")), "{err:?}");
    let mut empty = DBPFWriter::new(crate::convert::DBPF_TIMESTAMP);
    let mut buf = Cursor::new(Vec::new());
    empty.flush(&mut buf, crate::convert::DBPF_TIMESTAMP).unwrap();
    assert!(!is_game_save(&DBPF::read(&mut Cursor::new(buf.into_inner())).unwrap()));
}
