use std::io::Cursor;
use std::path::PathBuf;

use avenue_dbpf::dbpf_writer::DBPFWriter;

use super::*;
use crate::convert::stitch::read_tile_terrain_from;

/// A 10-year-old city the original game saved (a 64-bit save of version 66), kept in the repository.
fn real_city() -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/E2E-Big-City-10y.sc4");
    std::fs::read(path).unwrap()
}

fn dbpf_of(records: &[(TGI, Vec<u8>)]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let mut w = DBPFWriter::new(crate::convert::DBPF_TIMESTAMP);
    w.enable_compression_all(true);
    for (tgi, bytes) in records {
        w.write_record(&mut out, *tgi, bytes).unwrap();
    }
    w.flush(&mut out, crate::convert::DBPF_TIMESTAMP).unwrap();
    out.into_inner()
}

fn read_back(bytes: &[u8]) -> Result<Vec<FloraTree>, FloraError> {
    let dbpf = DBPF::read(&mut Cursor::new(bytes)).unwrap();
    read_flora_from(&dbpf, &mut Cursor::new(bytes))
}

fn record(bytes: &[u8], tgi: TGI) -> Vec<u8> {
    let dbpf = DBPF::read(&mut Cursor::new(bytes)).unwrap();
    dbpf.read_entry(&mut Cursor::new(bytes), dbpf.get_entry(&tgi).unwrap()).unwrap()
}

fn sample_trees() -> Vec<FloraTree> {
    (0..5u8)
        .map(|i| FloraTree {
            removal_counter: u16::from(i),
            birth_date: 700_000 + u32::from(i),
            last_seeding_date: 700_100,
            state: (i % 3) as i8,
            orientation: i,
            lot_tag: if i == 2 { 0 } else { NO_LOT },
            ..FloraTree::new(0x1234_5600 + u32::from(i), [100.5 + f32::from(i), 260.25, 40.0 * f32::from(i)])
        })
        .collect()
}

/// The game writes every tree of a founded city in the flora object stream, each object with a checksum of its id
/// and body. Every tree of a real save decodes, encodes back to the very bytes the game wrote, and carries the
/// checksum this module computes, so the fixture streams it writes are the ones the game would read.
#[test]
fn every_tree_of_a_real_save_decodes_and_encodes_back_to_the_same_bytes() {
    let bytes = real_city();
    let version = u32::from_le_bytes(record(&bytes, SAVE_VERSION_TGI)[..4].try_into().unwrap());
    let header_len = object_header_len(version);
    assert_eq!((version, header_len), (66, 16));
    let stream = record(&bytes, TGI { type_id: FLORA_CLASS, group_id: CLASS_GROUP, instance_id: 0 });
    let mut rest = &stream[..];
    let mut objects = 0;
    while !rest.is_empty() {
        let size = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        let stored = u32::from_le_bytes(rest[4..8].try_into().unwrap());
        assert_eq!(object_checksum(&rest[8..size.min(8 + CHECKSUM_MAX_BYTES)]), stored, "object {objects}");
        let body = &rest[header_len..size];
        let tree = FloraTree::decode(body).unwrap_or_else(|| panic!("object {objects} does not decode"));
        assert_eq!(tree.encode(), body, "object {objects}");
        assert_eq!(tree.occupant_type, FLORA_OCCUPANT_TYPE);
        objects += 1;
        rest = &rest[size..];
    }
    let dir = record(&bytes, TGI { type_id: CLASS_DIRECTORY, group_id: CLASS_GROUP, instance_id: 0 });
    let listed = dir[12..]
        .as_chunks::<8>()
        .0
        .iter()
        .find(|c| u32::from_le_bytes(c[..4].try_into().unwrap()) == FLORA_CLASS)
        .map(|c| u32::from_le_bytes(c[4..].try_into().unwrap()) as usize);
    assert_eq!(listed, Some(objects));
    assert_eq!(objects, 1672);
    assert_eq!(read_back(&bytes).unwrap().len(), objects);
}

/// The ground height is the game's: the trees the game planted on open ground of a real city stand exactly on the
/// height this module computes under them.
#[test]
fn trees_of_a_real_save_stand_on_the_ground_the_game_computes() {
    let bytes = real_city();
    let terrain = read_tile_terrain_from(&mut Cursor::new(&bytes)).unwrap();
    let trees = read_back(&bytes).unwrap();
    let on_ground = trees
        .iter()
        .filter(|t| {
            let [x, y, z] = t.position;
            (ground_altitude(&terrain.altitudes, terrain.vertices(), x, z) - y).abs() <= 1e-3
        })
        .count();
    // The others stand on lots or slopes the city has graded since they were planted.
    assert!(on_ground * 3 >= trees.len() * 2, "{on_ground} of {} trees on the ground", trees.len());
}

#[test]
fn ground_altitude_follows_the_two_triangles_of_a_cell() {
    // One cell: the two x = 16 corners at 16 m, the two x = 0 corners at 0 m.
    let altitudes = [0.0, 16.0, 0.0, 16.0];
    assert_eq!(ground_altitude(&altitudes, (2, 2), 8.0, 4.0), 8.0);
    assert_eq!(ground_altitude(&altitudes, (2, 2), 4.0, 12.0), 4.0);
    // The far edge belongs to the last cell; outside the terrain the height is 0.
    assert_eq!(ground_altitude(&altitudes, (2, 2), 16.0, 16.0), 16.0);
    assert_eq!(ground_altitude(&altitudes, (2, 2), 16.5, 3.0), 0.0);
    assert_eq!(ground_altitude(&altitudes, (2, 2), -0.5, 3.0), 0.0);
    // Only the diagonal from (0, 0) to (1, 1) splits a cell.
    let ridge = [0.0, 0.0, 0.0, 10.0];
    assert_eq!(ground_altitude(&ridge, (2, 2), 8.0, 8.0), 5.0);
    assert_eq!(ground_altitude(&ridge, (2, 2), 16.0, 0.0), 0.0);
}

/// The flora simulator plants the obliterated trees of an unfounded tile by reading each record into a fresh flora
/// occupant and inserting it in the occupant manager, which refuses an occupant that says it is already inserted.
/// Every record reads back as a flora occupant body with the tree's position, type and lot, the in-manager flag clear
/// and the cell box unset.
#[test]
fn obliterated_records_read_back_as_fresh_flora_occupants() {
    let bytes = real_city();
    let terrain = read_tile_terrain_from(&mut Cursor::new(&bytes)).unwrap();
    let giant = StitchedTerrain {
        vertices_x: terrain.vertices_x,
        vertices_z: terrain.vertices_z,
        terrain_type: terrain.terrain_type,
        misc_value: terrain.misc_value,
        min_height: 0.0,
        max_height: 0.0,
        altitudes: terrain.altitudes.clone(),
        flags: terrain.flags.clone(),
        water: terrain.water.clone(),
        conflicts: Vec::new(),
        empty_vertices: 0,
    };
    let trees = transplant_flora(&read_back(&bytes).unwrap(), &terrain, (0, 0), &giant);
    assert_eq!(trees.len(), 1672);
    let records = obliterated_flora_records(&trees);
    assert_eq!(records.len(), trees.len() + 1);
    let count_tgi = TGI { type_id: OBLITERATED_TYPE, group_id: OBLITERATED_COUNT_GROUP, instance_id: 1 };
    assert_eq!(records[0], (count_tgi, [0, 0, 0x88, 0x06, 0, 0].to_vec()));
    for (index, ((tgi, bytes), tree)) in records[1..].iter().zip(&trees).enumerate() {
        assert_eq!(
            *tgi,
            TGI { type_id: OBLITERATED_TYPE, group_id: OBLITERATED_TREE_GROUP, instance_id: index as u32 }
        );
        assert_eq!(bytes[..2], [0, 0]);
        let occupant = FloraTree::decode(&bytes[2..]).unwrap_or_else(|| panic!("tree {index}"));
        assert_eq!(occupant.position, tree.position);
        assert_eq!(occupant.flora_type, tree.flora_type);
        assert_eq!(occupant.lot_tag, tree.lot_tag);
        assert_eq!(occupant.occupant_type, FLORA_OCCUPANT_TYPE);
        assert_eq!(occupant.flags & IN_MANAGER_FLAG, 0);
        // The occupant carries no cell box until the occupant manager computes one on insertion.
        assert_eq!(occupant.manager_box, UNSET_MANAGER_BOX);
    }
}

#[test]
fn trees_written_as_a_founded_citys_object_stream_read_back_in_32_and_64_bit_saves() {
    let trees = sample_trees();
    for version in [62, 65, 66] {
        let bytes = dbpf_of(&flora_class_records(&trees, version));
        assert_eq!(read_back(&bytes).unwrap(), trees, "save version {version}");
    }
}

#[test]
fn obliterated_trees_read_back_and_a_missing_tree_record_is_skipped() {
    let trees = sample_trees();
    let mut records = obliterated_flora_records(&trees);
    assert_eq!(read_back(&dbpf_of(&records)).unwrap(), trees);
    records.remove(3);
    let mut expected = trees.clone();
    expected.remove(2);
    assert_eq!(read_back(&dbpf_of(&records)).unwrap(), expected);
}

#[test]
fn a_save_without_trees_reads_none_and_no_trees_write_no_records() {
    assert!(obliterated_flora_records(&[]).is_empty());
    let other = (TGI { type_id: 1, group_id: 2, instance_id: 3 }, vec![1, 2, 3]);
    assert_eq!(read_back(&dbpf_of(&[other])).unwrap(), Vec::new());
    // A class directory that lists no trees leaves the obliterated records to say which trees the city has; one
    // that lists trees wins over them.
    let mut records = flora_class_records(&[], 66);
    records.extend(obliterated_flora_records(&sample_trees()));
    assert_eq!(read_back(&dbpf_of(&records)).unwrap()[..], sample_trees()[..]);
    let mut founded = flora_class_records(&sample_trees()[..2], 66);
    founded.extend(obliterated_flora_records(&sample_trees()));
    assert_eq!(read_back(&dbpf_of(&founded)).unwrap()[..], sample_trees()[..2]);
}

#[test]
fn a_damaged_tree_fails_the_read() {
    let mut records = flora_class_records(&sample_trees(), 66);
    let stream = &mut records[2].1;
    stream.truncate(stream.len() - 3);
    assert!(matches!(read_back(&dbpf_of(&records)), Err(FloraError::Damaged(_))));
    let mut records = obliterated_flora_records(&sample_trees());
    records[2].1[2] = 9; // the flora version of tree 1
    assert!(matches!(read_back(&dbpf_of(&records)), Err(FloraError::Tree { index: 1, .. })));
}

/// The property holders are carried byte for byte, whatever plain properties they hold; a property whose value is
/// a serialized object has no size the converter could know, so such a tree is refused rather than cut.
#[test]
fn tree_properties_are_carried_byte_for_byte() {
    let mut holder = vec![2, 0, 2, 0, 3, 0, 0, 0];
    let mut property = |id: u32, value_type: u32, value: &[u8]| {
        for v in [id, id, 0, value_type] {
            holder.extend_from_slice(&v.to_le_bytes());
        }
        holder.extend_from_slice(value);
    };
    property(0x10, 3, &7u32.to_le_bytes());
    property(0x11, 0x800c, &[3, 0, 0, 0, b'o', b'a', b'k']);
    property(0x12, 0x8009, &[2, 0, 0, 0, 0, 0, 0x80, 0x3f, 0, 0, 0, 0x40]);
    holder.extend_from_slice(&[0xaa; 12]);
    let tree = FloraTree { holder: holder.clone(), ..FloraTree::new(9, [1.0, 2.0, 3.0]) };
    let body = tree.encode();
    assert_eq!(FloraTree::decode(&body), Some(tree.clone()));
    assert_eq!(FloraTree::decode(&body).unwrap().encode(), body);

    let mut object = holder[..8].to_vec();
    object[4] = 1;
    for v in [0x13, 0x13, SERIALIZED_OBJECT_MARKER] {
        object.extend_from_slice(&v.to_le_bytes());
    }
    object.extend_from_slice(&[0; 12]);
    assert_eq!(FloraTree::decode(&FloraTree { holder: object, ..tree.clone() }.encode()), None);
    let mut trailing = body.clone();
    trailing.push(0);
    assert_eq!(FloraTree::decode(&trailing), None);
    assert_eq!(FloraTree::decode(&body[..body.len() - 1]), None);
}

fn giant_of(vertices_x: usize, vertices_z: usize, altitude: f32) -> StitchedTerrain {
    let n = vertices_x * vertices_z;
    StitchedTerrain {
        vertices_x,
        vertices_z,
        terrain_type: 0,
        misc_value: 0.0,
        min_height: altitude,
        max_height: altitude,
        altitudes: vec![altitude; n],
        flags: vec![0; n],
        water: Vec::new(),
        conflicts: Vec::new(),
        empty_vertices: 0,
    }
}

/// A transplanted tree moves by its city's offset and keeps its own data, and the flora simulator must be able to
/// insert it again: the in-manager flag is cleared and the cell box unset. Its height follows the ground where the
/// ground under it moved, and is kept to the bit where it did not.
#[test]
fn transplanted_trees_move_with_their_city_and_follow_the_ground() {
    let source = TileTerrain::flat(64, 100.0);
    let mut giant = giant_of(129, 65, 100.0);
    // The giant city's cell (74, 10) is the source city's cell (10, 10), raised by 3 m.
    for (x, z) in [(74, 10), (75, 10), (74, 11), (75, 11)] {
        giant.altitudes[z * 129 + x] = 103.0;
    }
    let in_manager = |position| FloraTree { flags: 13, manager_box: [1, 2, 3, 4], ..FloraTree::new(7, position) };
    let trees = vec![
        in_manager([168.0, 100.0, 168.0]),
        in_manager([170.0, 101.5, 172.0]),
        in_manager([500.25, 99.0, 900.5]),
        in_manager([-1.0, 100.0, 5.0]),
        in_manager([f32::NAN, 100.0, 5.0]),
    ];
    let moved = transplant_flora(&trees, &source, (64, 0), &giant);
    assert_eq!(moved.len(), 3);
    assert_eq!(moved[0].position, [1192.0, 103.0, 168.0]);
    assert_eq!(moved[1].position, [1194.0, 104.5, 172.0]);
    // Untouched ground: the height is kept even where the tree did not stand on the ground.
    assert_eq!(moved[2].position, [1524.25, 99.0, 900.5]);
    for (tree, original) in moved.iter().zip(&trees) {
        assert_eq!(tree.flags, 12);
        assert_eq!(tree.manager_box, UNSET_MANAGER_BOX);
        let restored = FloraTree { flags: 13, manager_box: [1, 2, 3, 4], position: original.position, ..tree.clone() };
        assert_eq!(&restored, original);
    }
}

#[test]
fn flora_summaries_tell_lists_apart() {
    let trees = sample_trees();
    assert_eq!(FloraSummary::of(&trees), FloraSummary::of(&trees.clone()));
    assert_eq!(FloraSummary::of(&trees).trees, 5);
    let mut moved = trees.clone();
    moved[4].position[1] += 0.25;
    assert_ne!(FloraSummary::of(&trees), FloraSummary::of(&moved));
    assert_ne!(FloraSummary::of(&trees), FloraSummary::of(&trees[..4]));
}
