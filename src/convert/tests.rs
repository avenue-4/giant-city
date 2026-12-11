//! Tests of the region scan, the stitch and the class policy table.

use std::io::Cursor;
use std::path::PathBuf;

use avenue_dbpf::dbpf::{DBPF, TGI};

use crate::convert::fs::StdFs;

use crate::convert::config_bmp::{giant_config_bmp, paint_block, write_giant_config_bmp};
use crate::convert::policy::{ClassPolicy, POLICY_TABLE, classes_with, policy_count, policy_for};
use crate::convert::scan::{
    BlockError, BlockPlan, BlockSize, BlockSpec, RegionTile, RegionalRecord, encode_regional_record,
    parse_regional_record, plan_block, read_regional_record_from, scan_region_dir,
};
use crate::convert::stitch::{
    GiantTileMeta, LOCKED_FLAG, SEAM_EPSILON, StitchError, StitchOptions, TileTerrain, WATER_FLOATS, compat_stamp_tgi,
    encode_terrain_records, giant_stamp, read_tile_terrain_from, stitch, stitch_with, write_unfounded_tile,
};

/// Cells a side of the classic 8×8 giant city.
const GIANT_CELLS: usize = 512;
/// Vertices a side of the classic 8×8 giant city.
const GIANT_VERTICES: usize = GIANT_CELLS + 1;

fn tile(name: &str, x: i32, y: i32, size: i32) -> RegionTile {
    RegionTile {
        path: PathBuf::from(format!("{name}.sc4")),
        name: name.to_owned(),
        tile_x: x,
        tile_y: y,
        size_x: size,
        size_y: size,
        established: true,
        base_elevation: 250.0,
        region: "Region".to_owned(),
    }
}

fn spec(allow_empty: bool) -> BlockSpec {
    BlockSpec::classic(0, 0).with_allow_empty(allow_empty)
}

fn tiles_of(size: i32) -> Vec<RegionTile> {
    let mut v = Vec::new();
    for y in (0..8).step_by(size as usize) {
        for x in (0..8).step_by(size as usize) {
            v.push(tile(&format!("c{x}_{y}"), x, y, size));
        }
    }
    v
}

mod scan {
    use super::*;

    #[test]
    fn four_large_cities_cover_the_block() {
        let plan = plan_block(&tiles_of(4), spec(false)).unwrap();
        assert_eq!(plan.tiles.len(), 4);
        assert!(plan.empty_cells.is_empty());
    }

    #[test]
    fn sixteen_medium_cities_cover_the_block() {
        let plan = plan_block(&tiles_of(2), spec(false)).unwrap();
        assert_eq!(plan.tiles.len(), 16);
    }

    #[test]
    fn sixty_four_small_cities_cover_the_block() {
        let plan = plan_block(&tiles_of(1), spec(false)).unwrap();
        assert_eq!(plan.tiles.len(), 64);
    }

    #[test]
    fn mixed_sizes_cover_the_block() {
        // One large city, three medium ones and sixteen small ones: 16 + 12 + 16... laid out cell by cell.
        let mut v = vec![tile("large", 0, 0, 4)];
        v.push(tile("m1", 4, 0, 2));
        v.push(tile("m2", 6, 0, 2));
        v.push(tile("m3", 4, 2, 2));
        // The quarter at (6,2) is split into four small cities.
        for (i, (x, y)) in [(6, 2), (7, 2), (6, 3), (7, 3)].into_iter().enumerate() {
            v.push(tile(&format!("s{i}"), x, y, 1));
        }
        // The bottom half is two large... one large (0,4) and one medium pair plus smalls at (6..8, 4..8).
        v.push(tile("large2", 0, 4, 4));
        v.push(tile("m4", 4, 4, 2));
        v.push(tile("m5", 6, 4, 2));
        v.push(tile("m6", 4, 6, 2));
        v.push(tile("m7", 6, 6, 2));
        let plan = plan_block(&v, spec(false)).unwrap();
        assert_eq!(plan.tiles.len(), v.len());
        assert!(plan.empty_cells.is_empty());
    }

    #[test]
    fn offsets_are_the_distance_from_the_block_origin() {
        let mut v = tiles_of(4);
        for t in &mut v {
            t.tile_x += 10;
            t.tile_y += 20;
        }
        let plan = plan_block(&v, BlockSpec::classic(10, 20)).unwrap();
        let by_name = |n: &str| plan.tiles.iter().find(|p| p.tile.name == n).unwrap();
        assert_eq!(by_name("c0_0").offset_cells, (0, 0));
        assert_eq!(by_name("c4_0").offset_cells, (256, 0));
        assert_eq!(by_name("c0_4").offset_cells, (0, 256));
        assert_eq!(by_name("c4_4").offset_cells, (256, 256));
        assert_eq!(by_name("c4_4").offset_metres, (4096.0, 4096.0));
    }

    #[test]
    fn a_gap_is_refused_unless_empty_cells_are_allowed() {
        let mut v = tiles_of(4);
        v.remove(3);
        let err = plan_block(&v, spec(false)).unwrap_err();
        assert_eq!(err, BlockError::Gap { x: 4, y: 4, missing: 16 });
        let plan = plan_block(&v, spec(true)).unwrap();
        assert_eq!(plan.empty_cells.len(), 16);
        assert_eq!(plan.tiles.len(), 3);
    }

    #[test]
    fn overlapping_cities_are_refused() {
        let mut v = tiles_of(4);
        v.push(tile("extra", 2, 2, 2));
        match plan_block(&v, spec(false)).unwrap_err() {
            BlockError::Overlap { x, y, .. } => assert_eq!((x, y), (2, 2)),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_city_crossing_the_block_edge_is_refused() {
        let mut v = tiles_of(4);
        v[1].tile_x = 6;
        assert_eq!(plan_block(&v, spec(true)).unwrap_err(), BlockError::CrossesBlockEdge { name: "c4_0".to_owned() });
    }

    #[test]
    fn cities_outside_the_block_are_ignored() {
        let mut v = tiles_of(4);
        v.push(tile("far", 20, 20, 4));
        assert_eq!(plan_block(&v, spec(false)).unwrap().tiles.len(), 4);
    }

    #[test]
    fn no_city_in_the_block_is_refused() {
        assert_eq!(plan_block(&[tile("far", 20, 20, 4)], spec(true)).unwrap_err(), BlockError::NoTiles);
    }

    #[test]
    fn cities_of_different_regions_are_refused() {
        let mut v = tiles_of(4);
        v[2].region = "Other".to_owned();
        assert!(matches!(plan_block(&v, spec(false)), Err(BlockError::MixedRegions { .. })));
    }

    #[test]
    fn cities_of_different_sea_levels_are_refused() {
        let mut v = tiles_of(4);
        v[1].base_elevation = 260.0;
        assert!(matches!(plan_block(&v, spec(false)), Err(BlockError::MixedSeaLevel { .. })));
    }

    #[test]
    fn a_city_without_a_size_is_refused() {
        let mut v = tiles_of(4);
        v[0].size_y = 0;
        assert!(matches!(plan_block(&v, spec(true)), Err(BlockError::InvalidTileSize { size_y: 0, .. })));
    }

    #[test]
    fn rectangular_cities_cover_the_block() {
        // Plugins and region editors can leave cities that are not square: two 4×8 halves fill the block.
        let mut left = tile("left", 0, 0, 4);
        left.size_y = 8;
        let mut right = tile("right", 4, 0, 4);
        right.size_y = 8;
        let plan = plan_block(&[left, right], spec(false)).unwrap();
        assert_eq!(plan.tiles.len(), 2);
        assert_eq!(plan.tiles[1].offset_cells, (256, 0));
    }

    #[test]
    fn a_regional_record_round_trips() {
        let rec = RegionalRecord {
            tile_x: 3,
            tile_y: 5,
            size_x: 2,
            size_y: 2,
            established: 1,
            city_serial_number: 77,
            birth_date: 12345,
            population: 31_337,
            city_name: "Springfield".to_owned(),
            mayor_name: "Quimby".to_owned(),
            base_elevation: 250.5,
        };
        assert_eq!(parse_regional_record(&encode_regional_record(&rec)), Some(rec));
    }

    #[test]
    fn a_damaged_regional_record_is_refused() {
        let bytes = encode_regional_record(&RegionalRecord::unfounded(0, 0, 4, 250.0));
        assert_eq!(parse_regional_record(&bytes[..40]), None);
        assert_eq!(parse_regional_record(&[]), None);
    }

    #[test]
    fn the_regional_record_of_a_written_tile_reads_back() {
        let meta = GiantTileMeta {
            tile_x: 8,
            tile_y: 16,
            size: BlockSize::CLASSIC,
            name: "Giant".to_owned(),
            base_elevation: 250.0,
            host_version: String::new(),
            established: None,
        };
        let mut buf = Cursor::new(Vec::new());
        write_unfounded_tile(&mut buf, &meta, &flat_giant()).unwrap();
        let d = read_regional_record_from(&mut Cursor::new(buf.into_inner())).expect("a regional record");
        assert_eq!((d.tile_x, d.tile_y, d.size_x, d.size_y, d.established), (8, 16, 8, 8, 0));
    }

    #[test]
    fn a_region_directory_is_scanned() {
        let dir = crate::convert::test_support::tempdir().unwrap();
        for t in tiles_of(4) {
            let mut buf = Cursor::new(Vec::new());
            let mut dbpf = avenue_dbpf::dbpf_writer::DBPFWriter::new(crate::convert::DBPF_TIMESTAMP);
            let rec = RegionalRecord {
                city_name: t.name.clone(),
                established: 1,
                ..RegionalRecord::unfounded(t.tile_x, t.tile_y, 4, 250.0)
            };
            let key = TGI {
                type_id: crate::convert::scan::REGIONAL_TYPE,
                group_id: crate::convert::scan::REGIONAL_GROUP,
                instance_id: 0,
            };
            dbpf.write_record(&mut buf, key, &encode_regional_record(&rec)).unwrap();
            dbpf.flush(&mut buf, crate::convert::DBPF_TIMESTAMP).unwrap();
            std::fs::write(dir.path().join(format!("{}.sc4", t.name)), buf.into_inner()).unwrap();
        }
        std::fs::write(dir.path().join("notes.sc4"), b"not a save").unwrap();
        std::fs::write(dir.path().join("region.ini"), b"[Regional Settings]\n").unwrap();
        let scan = scan_region_dir(&StdFs, dir.path()).unwrap();
        assert_eq!(scan.tiles.len(), 4);
        assert_eq!(scan.skipped.len(), 1);
        let plan = plan_block(&scan.tiles, spec(false)).unwrap();
        assert_eq!(plan.tiles.len(), 4);
        assert!(plan.tiles.iter().all(|p| p.tile.established));
    }
}

mod stitching {
    use super::*;

    fn plan_of_four() -> BlockPlan {
        plan_block(&tiles_of(4), spec(false)).unwrap()
    }

    fn flat_four(altitude: f32) -> Vec<TileTerrain> {
        vec![TileTerrain::flat(256, altitude); 4]
    }

    /// The vertex a tile shares with its east neighbour at row `z`.
    fn east_edge(t: &mut TileTerrain, z: usize) -> (&mut f32, &mut u16) {
        let i = z * t.vertices_x + t.vertices_x - 1;
        (&mut t.altitudes[i], &mut t.flags[i])
    }

    #[test]
    fn a_seam_step_goes_to_the_locked_side() {
        let mut tiles = flat_four(0.0);
        *east_edge(&mut tiles[0], 10).0 = 3.0;
        *east_edge(&mut tiles[0], 10).1 = LOCKED_FLAG;
        let out = stitch(&plan_of_four(), &tiles).unwrap();
        assert_eq!(out.altitudes[10 * GIANT_VERTICES + 256], 3.0);
        assert!(out.conflicts.is_empty());
    }

    #[test]
    fn a_seam_step_goes_to_the_locked_side_whichever_side_it_is() {
        let mut tiles = flat_four(0.0);
        *east_edge(&mut tiles[0], 10).0 = 3.0;
        tiles[1].set_altitude(0, 10, 0.0);
        tiles[1].set_flags(0, 10, LOCKED_FLAG);
        let out = stitch(&plan_of_four(), &tiles).unwrap();
        assert_eq!(out.altitudes[10 * GIANT_VERTICES + 256], 0.0);
        assert!(out.conflicts.is_empty());
    }

    #[test]
    fn an_unlocked_seam_step_is_averaged_and_logged() {
        let mut tiles = flat_four(0.0);
        *east_edge(&mut tiles[0], 10).0 = 3.0;
        let out = stitch(&plan_of_four(), &tiles).unwrap();
        assert_eq!(out.altitudes[10 * GIANT_VERTICES + 256], 1.5);
        assert_eq!(out.conflicts.len(), 1);
        let c = out.conflicts[0];
        assert_eq!((c.x, c.z, c.a, c.b, c.resolved), (256, 10, 0.0, 3.0, 1.5));
    }

    #[test]
    fn two_locked_sides_that_disagree_are_averaged_and_logged() {
        let mut tiles = flat_four(0.0);
        *east_edge(&mut tiles[0], 10).0 = 3.0;
        *east_edge(&mut tiles[0], 10).1 = LOCKED_FLAG;
        tiles[1].set_flags(0, 10, LOCKED_FLAG);
        let out = stitch(&plan_of_four(), &tiles).unwrap();
        assert_eq!(out.altitudes[10 * GIANT_VERTICES + 256], 1.5);
        assert_eq!(out.conflicts.len(), 1);
    }

    #[test]
    fn seam_values_within_the_epsilon_are_kept_without_a_conflict() {
        let mut tiles = flat_four(10.0);
        *east_edge(&mut tiles[0], 4).0 = 10.0 + SEAM_EPSILON / 2.0;
        let out = stitch(&plan_of_four(), &tiles).unwrap();
        assert_eq!(out.altitudes[4 * GIANT_VERTICES + 256], 10.0 + SEAM_EPSILON / 2.0);
        assert!(out.conflicts.is_empty());
    }

    #[test]
    fn the_shared_corner_averages_all_four_cities() {
        let mut tiles = flat_four(0.0);
        tiles[3].set_altitude(0, 0, 4.0);
        let out = stitch(&plan_of_four(), &tiles).unwrap();
        assert_eq!(out.altitudes[256 * GIANT_VERTICES + 256], 1.0);
        assert_eq!((out.conflicts[0].a, out.conflicts[0].b), (0.0, 4.0));
    }

    #[test]
    fn vertex_flags_are_combined_with_or() {
        let mut tiles = flat_four(0.0);
        *east_edge(&mut tiles[0], 7).1 = 0x0021;
        tiles[1].set_flags(0, 7, 0x0204);
        let out = stitch(&plan_of_four(), &tiles).unwrap();
        assert_eq!(out.flags[7 * GIANT_VERTICES + 256], 0x0225);
    }

    #[test]
    fn water_is_averaged_on_seams_and_kept_elsewhere() {
        let mut tiles = flat_four(0.0);
        let i = 5 * tiles[0].vertices_x + 256;
        tiles[0].water[i][0] = 2.0;
        let row = 5 * tiles[1].vertices_x;
        tiles[1].water[row][0] = 4.0;
        let inner = 3 * tiles[2].vertices_x + 3;
        tiles[2].water[inner][1] = 9.0;
        let out = stitch(&plan_of_four(), &tiles).unwrap();
        assert_eq!(out.water[5 * GIANT_VERTICES + 256][0], 3.0);
        assert_eq!(out.water[259 * GIANT_VERTICES + 3][1], 9.0);
    }

    #[test]
    fn the_height_range_is_recomputed() {
        let mut tiles = flat_four(100.0);
        tiles[2].set_altitude(5, 5, 480.0);
        tiles[3].set_altitude(9, 9, 12.0);
        let out = stitch(&plan_of_four(), &tiles).unwrap();
        assert_eq!((out.min_height, out.max_height), (12.0, 480.0));
        assert_eq!(out.altitudes.len(), GIANT_VERTICES * GIANT_VERTICES);
        assert_eq!(GIANT_CELLS + 1, GIANT_VERTICES);
    }

    #[test]
    fn tile_without_water_keeps_neighbour_water_at_seam() {
        let mut tiles = flat_four(0.0);
        tiles[0].water[256] = [1.0; WATER_FLOATS];
        tiles[1].water = Vec::new();
        assert_eq!(stitch(&plan_of_four(), &tiles).unwrap().water[256], [1.0; WATER_FLOATS]);
    }

    #[test]
    fn height_range_ignores_uncovered_vertices() {
        let tiles = vec![tile("a", 0, 0, 4), tile("b", 4, 0, 4), tile("c", 0, 4, 4)];
        let plan = plan_block(&tiles, spec(true)).unwrap();
        let terrains = vec![TileTerrain::flat(256, 100.0); 3];
        let s = stitch_with(&plan, &terrains, StitchOptions { empty_altitude: 0.0 }).unwrap();
        assert!(s.empty_vertices > 0);
        assert_eq!((s.min_height, s.max_height), (100.0, 100.0));
    }

    #[test]
    fn a_block_nothing_covers_has_a_flat_height_range() {
        let plan = BlockPlan { tiles: Vec::new(), ..plan_of_four() };
        let s = stitch_with(&plan, &[], StitchOptions { empty_altitude: 7.0 }).unwrap();
        assert_eq!((s.min_height, s.max_height), (7.0, 7.0));
    }

    #[test]
    fn locked_conflicts_are_marked_and_unlocked_ones_are_not() {
        let mut tiles = flat_four(0.0);
        // Row 10: both sides locked and disagreeing. Row 20: a plain step.
        *east_edge(&mut tiles[0], 10).0 = 3.0;
        *east_edge(&mut tiles[0], 10).1 = LOCKED_FLAG;
        tiles[1].set_altitude(0, 10, 5.0);
        tiles[1].set_flags(0, 10, LOCKED_FLAG);
        *east_edge(&mut tiles[0], 20).0 = 3.0;
        let out = stitch(&plan_of_four(), &tiles).unwrap();
        let by_row = |z| out.conflicts.iter().find(|c| c.z == z).unwrap();
        assert!(by_row(10).both_locked);
        assert_eq!((by_row(10).a, by_row(10).b, by_row(10).resolved), (3.0, 5.0, 4.0));
        assert!(!by_row(20).both_locked);
    }

    #[test]
    fn overlapping_tiles_error_instead_of_panicking() {
        let mut plan = plan_of_four();
        let first = plan.tiles[0].clone();
        plan.tiles.extend(vec![first; 4]);
        let tiles = vec![TileTerrain::flat(256, 0.0); plan.tiles.len()];
        assert!(matches!(stitch(&plan, &tiles), Err(StitchError::Record("overlapping tiles"))));
    }

    #[test]
    fn nan_altitude_is_rejected() {
        let mut tiles = flat_four(0.0);
        tiles[2].set_altitude(5, 5, f32::NAN);
        assert!(matches!(stitch(&plan_of_four(), &tiles), Err(StitchError::NonFinite { ref name }) if name == "c0_4"));
        let mut tiles = flat_four(0.0);
        tiles[0].set_altitude(1, 1, f32::INFINITY);
        assert!(matches!(stitch(&plan_of_four(), &tiles), Err(StitchError::NonFinite { .. })));
    }

    #[test]
    fn a_tile_of_the_wrong_size_is_refused() {
        let mut tiles = flat_four(0.0);
        tiles[0] = TileTerrain::flat(128, 0.0);
        assert!(matches!(
            stitch(&plan_of_four(), &tiles),
            Err(crate::convert::stitch::StitchError::Dimensions { found: (129, 129), expected: (257, 257), .. })
        ));
        assert!(matches!(
            stitch(&plan_of_four(), &tiles[..2]),
            Err(crate::convert::stitch::StitchError::CountMismatch { terrains: 2, tiles: 4 })
        ));
    }

    #[test]
    fn medium_cities_land_at_their_offsets() {
        let plan = plan_block(&tiles_of(2), spec(false)).unwrap();
        let tiles: Vec<TileTerrain> = (0..16).map(|i| TileTerrain::flat(128, 100.0 + i as f32 * 10.0)).collect();
        let out = stitch(&plan, &tiles).unwrap();
        // The city at region cell (2, 0) is the second one scanned; its interior sits 128 cells east.
        assert_eq!(out.altitudes[50 * GIANT_VERTICES + 128 + 50], 110.0);
        assert_eq!(out.altitudes[50 * GIANT_VERTICES + 50], 100.0);
    }

    #[test]
    fn empty_cells_get_the_empty_altitude() {
        let mut v = tiles_of(4);
        v.remove(3);
        let plan = plan_block(&v, spec(true)).unwrap();
        let out = stitch_with(&plan, &flat_four(5.0)[..3], StitchOptions { empty_altitude: 1.0 }).unwrap();
        assert!(out.empty_vertices > 0);
        assert_eq!(out.altitudes[400 * GIANT_VERTICES + 400], 1.0);
        assert_eq!(out.altitudes[100 * GIANT_VERTICES + 100], 5.0);
    }

    #[test]
    fn the_giant_tile_parses_back_with_its_terrain_and_stamp() {
        let mut tiles = flat_four(100.0);
        *east_edge(&mut tiles[0], 10).0 = 3.0;
        tiles[2].set_altitude(7, 3, 321.0);
        tiles[3].water[11][2] = 6.5;
        let plan = plan_of_four();
        let stitched = stitch(&plan, &tiles).unwrap();
        let meta = GiantTileMeta::for_plan(&plan, "Giant");
        let mut buf = Cursor::new(Vec::new());
        write_unfounded_tile(&mut buf, &meta, &stitched).unwrap();

        let bytes = buf.into_inner();
        let back = read_tile_terrain_from(&mut Cursor::new(&bytes)).unwrap();
        assert_eq!(back.vertices(), (GIANT_VERTICES, GIANT_VERTICES));
        assert_eq!(back.altitudes, stitched.altitudes);
        assert_eq!(back.flags, stitched.flags);
        assert_eq!(back.water, stitched.water);

        let rec = read_regional_record_from(&mut Cursor::new(&bytes)).unwrap();
        assert_eq!((rec.tile_x, rec.tile_y, rec.size_x, rec.size_y, rec.established), (0, 0, 8, 8, 0));
        assert_eq!(rec.city_name, "Giant");

        let dbpf = DBPF::read(&mut Cursor::new(&bytes)).unwrap();
        for (tgi, _) in encode_terrain_records(&stitched) {
            assert!(dbpf.get_entry(&tgi).is_some(), "missing record {tgi:?}");
        }
        let stamp = dbpf.get_entry(&compat_stamp_tgi()).expect("compat stamp");
        let raw = dbpf.read_entry(&mut Cursor::new(&bytes), stamp).unwrap();
        assert_eq!(raw, giant_stamp("", BlockSize::CLASSIC));
    }

    #[test]
    fn the_stamp_names_the_giant_city_mod() {
        use avenue_mod_api::Wire;
        let bytes = giant_stamp("", BlockSize::CLASSIC);
        let mut input = bytes.as_slice();
        assert_eq!(u16::decode(&mut input).unwrap(), 1);
        assert_eq!(u16::decode(&mut input).unwrap(), 1);
        assert_eq!(String::decode(&mut input).unwrap(), "giant_city");
        let _version = String::decode(&mut input).unwrap();
        let _reason = String::decode(&mut input).unwrap();
        assert!(input.is_empty());
    }

    #[test]
    fn giant_stamp_decodes_with_the_host_decoder() {
        use crate::convert::compat::compat_stamp_key;
        let record = |version: &str| giant_stamp(version, BlockSize::CLASSIC);
        assert_eq!(compat_stamp_tgi().instance_id, compat_stamp_key());
        let entries = stamp_in(&record("9.8.7"));
        assert_eq!(entries, vec![("giant_city".to_owned(), "9.8.7".to_owned(), "city of 512x512 cells".to_owned())]);
        // Without a host version the stamp names this crate.
        let entries = stamp_in(&record(""));
        assert_eq!(entries[0].1, env!("CARGO_PKG_VERSION"));

        // The stamp a written tile carries is the one of its metadata.
        let meta = GiantTileMeta {
            tile_x: 0,
            tile_y: 0,
            size: BlockSize::CLASSIC,
            name: "Giant".to_owned(),
            base_elevation: 250.0,
            host_version: String::new(),
            established: None,
        }
        .with_host_version("1.2.3");
        let mut buf = Cursor::new(Vec::new());
        write_unfounded_tile(&mut buf, &meta, &flat_giant()).unwrap();
        let bytes = buf.into_inner();
        let dbpf = DBPF::read(&mut Cursor::new(&bytes)).unwrap();
        let entry = dbpf.get_entry(&compat_stamp_tgi()).unwrap();
        let raw = dbpf.read_entry(&mut Cursor::new(&bytes), entry).unwrap();
        let entries = stamp_in(&raw);
        assert_eq!(entries[0].1, "1.2.3");
    }

    /// Needs a real large-city save: set `AVENUE_REAL_REGION` to a region folder that holds one.
    #[test]
    #[ignore = "needs AVENUE_REAL_REGION to name a region folder with a real large city"]
    fn written_tile_record_keys_match_a_real_large_city_save() {
        let Some(dir) = std::env::var_os("AVENUE_REAL_REGION") else { return };
        let real = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("sc4")))
            .find(|p| crate::convert::stitch::read_tile_terrain(&StdFs, p).is_ok_and(|t| t.vertices() == (257, 257)))
            .expect("a large city (257 vertices a side) in AVENUE_REAL_REGION");
        let bytes = std::fs::read(real).unwrap();
        let dbpf = DBPF::read(&mut Cursor::new(&bytes)).unwrap();
        // Every key the giant tile writes for a 257-vertex city must exist, under the same type, group and instance,
        // in the real save.
        for (tgi, _) in crate::convert::stitch::encode_tile_terrain_records(&TileTerrain::flat(256, 0.0)) {
            assert!(dbpf.get_entry(&tgi).is_some(), "the real save has no record {tgi:?}");
        }
    }

    #[test]
    fn a_giant_tile_carries_the_stamp_and_a_vanilla_one_does_not() {
        let meta = GiantTileMeta {
            tile_x: 0,
            tile_y: 0,
            size: BlockSize::CLASSIC,
            name: "Giant".to_owned(),
            base_elevation: 250.0,
            host_version: String::new(),
            established: None,
        };
        let mut buf = Cursor::new(Vec::new());
        write_unfounded_tile(&mut buf, &meta.clone(), &flat_giant()).unwrap();
        let bytes = buf.into_inner();
        let dbpf = DBPF::read(&mut Cursor::new(&bytes)).unwrap();
        assert!(dbpf.get_entry(&compat_stamp_tgi()).is_some());
        // A city of an original size is written without one.
        let small = GiantTileMeta { size: BlockSize::new(4, 4).unwrap(), ..meta };
        let mut buf = Cursor::new(Vec::new());
        let terrain = crate::convert::stitch::StitchedTerrain {
            vertices_x: 257,
            vertices_z: 257,
            altitudes: vec![0.0; 257 * 257],
            flags: vec![0; 257 * 257],
            water: vec![[0.0; 8]; 257 * 257],
            ..flat_giant()
        };
        write_unfounded_tile(&mut buf, &small, &terrain).unwrap();
        let bytes = buf.into_inner();
        let dbpf = DBPF::read(&mut Cursor::new(&bytes)).unwrap();
        assert!(dbpf.get_entry(&compat_stamp_tgi()).is_none());
    }

    #[test]
    fn the_edge_records_hold_the_border_altitudes() {
        let mut t = flat_giant();
        t.altitudes[GIANT_VERTICES + 5] = 7.0; // z = 1, x = 5: the row z = 0 is untouched
        t.altitudes[512] = 9.0; // z = 0, x = 512: end of edge 1 and start of edge 2
        let records = encode_terrain_records(&t);
        let edge = |n: u32| records.iter().find(|(k, _)| k.instance_id == n).unwrap().1.clone();
        let f = |b: &[u8], i: usize| f32::from_le_bytes(b[6 + i * 4..10 + i * 4].try_into().unwrap());
        assert_eq!(f(&edge(101), 512), 9.0);
        assert_eq!(f(&edge(102), 0), 9.0);
        assert_eq!(f(&edge(100), 1), 0.0);
        assert_eq!(f(&edge(100), 0), 0.0);
        assert_eq!(u32::from_le_bytes(edge(100)[2..6].try_into().unwrap()), 513);
    }

    fn bmp_pixels(bmp: &[u8]) -> (u32, u32, Vec<[u8; 3]>) {
        assert_eq!(&bmp[..2], b"BM");
        let w = u32::from_le_bytes(bmp[18..22].try_into().unwrap());
        let h = u32::from_le_bytes(bmp[22..26].try_into().unwrap());
        assert_eq!(u16::from_le_bytes(bmp[28..30].try_into().unwrap()), 24);
        let start = u32::from_le_bytes(bmp[10..14].try_into().unwrap()) as usize;
        let row = (w * 3).next_multiple_of(4) as usize;
        let mut px = Vec::new();
        for y in 0..h as usize {
            for x in 0..w as usize {
                let o = start + y * row + x * 3;
                px.push([bmp[o + 2], bmp[o + 1], bmp[o]]);
            }
        }
        (w, h, px)
    }

    #[test]
    fn the_config_bitmap_is_one_white_giant_city() {
        let dir = crate::convert::test_support::tempdir().unwrap();
        let path = dir.path().join("config.bmp");
        write_giant_config_bmp(&StdFs, &path, BlockSize::CLASSIC).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes, giant_config_bmp(BlockSize::CLASSIC));
        let (w, h, px) = bmp_pixels(&bytes);
        assert_eq!((w, h), (8, 8));
        assert_eq!(px.len(), 64);
        assert!(px.iter().all(|p| *p == [255, 255, 255]));
        // The file size in the header matches the file.
        assert_eq!(u32::from_le_bytes(bytes[2..6].try_into().unwrap()) as usize, bytes.len());
    }

    #[test]
    fn painting_the_block_white_keeps_the_other_pixels() {
        // A 16 x 16 bitmap of blue pixels, top-down rows stored bottom-up.
        let blue = [0u8, 0, 255];
        let mut src = giant_config_bmp(BlockSize::CLASSIC);
        src.truncate(54);
        src[18..22].copy_from_slice(&16u32.to_le_bytes());
        src[22..26].copy_from_slice(&16u32.to_le_bytes());
        for _ in 0..256 {
            src.extend_from_slice(&[blue[2], blue[1], blue[0]]);
        }
        let painted = paint_block(&src, 8, 0, BlockSize::CLASSIC).unwrap();
        let (w, h, px) = bmp_pixels(&painted);
        assert_eq!((w, h), (16, 16));
        // Rows are stored bottom-up, so image row 0 is the last stored row.
        let at = |x: usize, y: usize| px[(15 - y) * 16 + x];
        assert_eq!(at(8, 0), [255, 255, 255]);
        assert_eq!(at(15, 7), [255, 255, 255]);
        assert_eq!(at(7, 0), blue);
        assert_eq!(at(8, 8), blue);
        assert!(paint_block(&src, 12, 0, BlockSize::CLASSIC).is_err());
        assert!(paint_block(b"not a bitmap", 0, 0, BlockSize::CLASSIC).is_err());
    }

    /// A flat giant terrain, built without going through the stitch.
    pub(super) fn flat_giant() -> crate::convert::stitch::StitchedTerrain {
        let n = GIANT_VERTICES * GIANT_VERTICES;
        crate::convert::stitch::StitchedTerrain {
            vertices_x: GIANT_VERTICES,
            vertices_z: GIANT_VERTICES,
            terrain_type: 0,
            misc_value: 0.0,
            min_height: 0.0,
            max_height: 0.0,
            altitudes: vec![0.0; n],
            flags: vec![0; n],
            water: vec![[0.0; 8]; n],
            conflicts: Vec::new(),
            empty_vertices: 0,
        }
    }
}

fn flat_giant() -> crate::convert::stitch::StitchedTerrain {
    stitching::flat_giant()
}

/// The `(mod, version, reason)` entries of the compatibility stamp record `raw`, as the host reads them.
fn stamp_in(raw: &[u8]) -> Vec<(String, String, String)> {
    crate::convert::compat::decode_compat_stamp(raw)
        .expect("a well-formed compatibility stamp")
        .into_iter()
        .map(|e| (e.mod_id, e.version, e.reason))
        .collect()
}

mod policy {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn no_class_appears_twice() {
        let mut seen = HashSet::new();
        for e in POLICY_TABLE {
            assert!(seen.insert(e.clsid), "class {:#010x} ({}) is listed twice", e.clsid, e.name);
        }
        assert_eq!(seen.len(), policy_count());
    }

    #[test]
    fn unknown_classes_have_no_policy() {
        assert_eq!(policy_for(0xdead_beef), None);
        assert_eq!(policy_for(0), None);
        assert_eq!(policy_for(u32::MAX), None);
    }

    fn all(ids: &[u32], want: ClassPolicy) {
        for &id in ids {
            assert_eq!(policy_for(id), Some(want), "class {id:#010x}");
        }
    }

    #[test]
    fn placed_objects_are_transplanted() {
        all(
            &[
                0xc9bd_5d4a, // lot
                0xa9bd_882d, // building
                0xc9c0_5c6e, // network
                0x2977_aa47, // prop
                0xa9c0_5c85, // flora
                0x49c0_5c8f, // foundation
                0x49c0_5c9f, // retaining wall
                0xc97f_987c, // lot base texture
                0xca16_374f, // subway
                0x49c0_5b9f, // pipe
                0xc9c0_5c5d, // power line
                0x49cc_1bcd, // bridge
                0x8a4b_d52b, // tunnel
            ],
            ClassPolicy::Transplant,
        );
    }

    #[test]
    fn managers_and_simulators_are_singletons() {
        all(
            &[
                0x8990_c372, // the city
                0x298f_9b2d, // zone manager
                0x498f_9b01, // zone developer
                0x098f_964d, // occupant manager
                0xc990_bd46, // network manager
                0x6990_c1aa, // traffic simulator
                0x4990_c013, // residential simulator
                0xe98f_9525, // terrain
                0xa98f_9d3b, // vehicle manager
                0x4a1b_664e, // automata script system
                0xaa38_36fb, // tutorial system
            ],
            ClassPolicy::Singleton,
        );
    }

    #[test]
    fn derived_state_is_rebuilt() {
        all(
            &[0x49b9_e602, 0x49b9_e603, 0x49b9_e605, 0x2966_78f7, 0xe990_bffc, 0xaa31_3c9f, 0x0a13_4f24],
            ClassPolicy::Rebuild,
        );
    }

    #[test]
    fn transient_entities_are_dropped() {
        all(
            &[
                0x896e_75af, // pedestrian
                0xaa9f_4a3d, // bus
                0x8a41_625a, // train
                0x29d2_5f1d, // fire
                0x4a38_206d, // riot
                0x4a1d_bbbf, // MySim
                0x8a09_f5f4, // advice
                0x2977_aa49, // visual effect
            ],
            ClassPolicy::Drop,
        );
    }

    #[test]
    fn every_policy_has_classes_and_the_counts_add_up() {
        let t = classes_with(ClassPolicy::Transplant).count();
        let s = classes_with(ClassPolicy::Singleton).count();
        let r = classes_with(ClassPolicy::Rebuild).count();
        let d = classes_with(ClassPolicy::Drop).count();
        assert!(t > 0 && s > 0 && r > 0 && d > 0);
        assert_eq!(t + s + r + d, policy_count());
    }

    #[test]
    fn the_city_parts_are_all_singletons() {
        // The fifty-odd parts the city record writes, in the order it writes them.
        let parts = [
            0x89ef_a536u32,
            0x0990_c38a,
            0x4990_bd93,
            0x098f_964d,
            0xa990_bd10,
            0x298f_9b2d,
            0x498f_9b01,
            0x2990_62c0,
            0x89c4_8f47,
            0xe9a6_cd3b,
            0xea09_d4ae,
            0xaa20_49a1,
            0xea23_0a28,
            0xaa3f_e6bc,
            0xa990_bfe0,
            0x2990_c142,
            0x2990_c1e5,
            0x0990_bdd8,
            0xe990_be01,
            0x8990_be7a,
            0x8990_c080,
            0x8990_c09a,
            0x2990_bff2,
            0x2990_c05a,
            0xe990_c045,
            0xc990_c034,
            0xa990_c022,
            0xe990_c18e,
            0xc990_c0a4,
            0xa990_c08e,
            0x0990_c075,
            0x6990_c04f,
            0x8990_c065,
            0x0990_c005,
            0x4990_c013,
            0x6990_c1aa,
            0x2990_c1bc,
            0x0a41_3481,
            0x4a1b_664e,
            0xca14_ca03,
            0x6a0f_82b2,
            0xa98f_9d3b,
            0xc98f_9d17,
            0xc98f_9d4a,
            0xa98f_9d28,
            0x4a0d_d616,
            0xaa38_36fb,
            0xe98f_9525,
            0xa7e7_f929,
            0xead4_ba36,
            0x0bb1_4381,
            0xc990_bd46,
        ];
        assert_eq!(parts.len(), 52);
        all(&parts, ClassPolicy::Singleton);
    }
}

/// Whole conversions of blocks of every shape: the classic 8×8, larger squares, rectangles and the whole region,
/// from region folders of saves on disk, modded ones included.
mod blocks {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use super::*;
    use crate::convert::config_bmp::{
        ANCHOR, BODY, CityLocation, block_colour, block_colours, read_locations, region_size, region_size_of_file,
    };
    use crate::convert::driver::{ConversionError, ConversionRequest, OutputMode, SourceTile, TileContent, convert};
    use crate::convert::policy::{UnknownClasses, policy_for_lenient};
    use crate::convert::scan::{MAX_BLOCK_UNITS, MAX_CITY_CELLS, REGIONAL_GROUP, REGIONAL_TYPE};
    use crate::convert::seam::{EdgeMask, NetType, SeamAction, SeamLayout};
    use crate::convert::source::{read_source_tile, write_source_fixture_with_records};
    use crate::convert::state::SourceCityState;
    use crate::convert::stitch::{giant_stamp_reason, read_tile_terrain};
    use crate::convert::verify::{LotRect, verify_giant_city};

    const ROAD: NetType = NetType(1);
    /// A network type no original exemplar uses, as a plugin's custom network would carry.
    const CUSTOM_NET: NetType = NetType(0xee);

    fn size(w: i32, h: i32) -> BlockSize {
        BlockSize::new(w, h).unwrap()
    }

    /// A source city of `units` region units at `(x, y)` with a road across its middle row, a lot and a zone patch.
    fn source(name: &str, x: i32, y: i32, units: i32, serial: u32) -> (RegionTile, SourceTile) {
        let cells = units as usize * 64;
        let last = (cells - 1) as u16;
        let mid = (cells / 2) as u16;
        let ew = EdgeMask::EAST | EdgeMask::WEST;
        let tile = tile(name, x, y, units);
        let source = SourceTile {
            terrain: TileTerrain::flat(cells, 100.0),
            state: SourceCityState {
                name: name.to_owned(),
                city_serial_number: serial,
                funds: 10_000,
                outstanding_bond_principal: 0,
                date: 500,
                birth_date: 100,
                population: 1_000,
                taxes: BTreeMap::from([(0, 9.0)]),
                available_ordinances: BTreeSet::new(),
                enacted_ordinances: BTreeSet::new(),
            },
            content: TileContent {
                lots: vec![LotRect { id: 1, x: 3, z: 3, width: 2, depth: 2 }],
                zone_cells: vec![(10, 10, 1), (11, 10, 1)],
                network_cells: (0..=last).map(|cx| (ROAD, cx, mid, ew)).collect(),
                neighbor_connections: vec![(0, mid), (last, mid)],
                ..TileContent::default()
            },
            flora: Vec::new(),
        };
        (tile, source)
    }

    /// Cities of `units` units tiling a `w` × `h` block at the region's origin.
    fn uniform(w: i32, h: i32, units: i32) -> Vec<(RegionTile, SourceTile)> {
        let mut out = Vec::new();
        for y in (0..h).step_by(units as usize) {
            for x in (0..w).step_by(units as usize) {
                out.push(source(&format!("c{x}_{y}"), x, y, units, out.len() as u32 + 1));
            }
        }
        out
    }

    fn request(cities: &[(RegionTile, SourceTile)], spec: BlockSpec, name: &str) -> ConversionRequest {
        let tiles: Vec<RegionTile> = cities.iter().map(|(t, _)| t.clone()).collect();
        let plan = plan_block(&tiles, spec).unwrap();
        // The plan keeps the order the cities were given.
        ConversionRequest::new(plan, cities.iter().map(|(_, s)| s.clone()).collect(), name)
    }

    /// The `giant_city` entries of the stamp in the tile at `path`; empty when the tile carries no stamp.
    fn stamp_entries(path: &Path) -> Vec<(String, String, String)> {
        let bytes = std::fs::read(path).unwrap();
        let dbpf = DBPF::read(&mut Cursor::new(&bytes)).unwrap();
        let Some(entry) = dbpf.get_entry(&compat_stamp_tgi()) else { return Vec::new() };
        let raw = dbpf.read_entry(&mut Cursor::new(&bytes), entry).unwrap();
        stamp_in(&raw)
    }

    /// Converts `cities` over `spec` into an isolated region and checks what every block must hold: the terrain's
    /// vertex counts, the regional record (established, with the summed population, when a source was founded),
    /// the build plan, the stamp, the `config.bmp` and the city's invariants. The region folder
    /// lives as long as the returned directory.
    fn convert_and_check(
        cities: &[(RegionTile, SourceTile)],
        spec: BlockSpec,
    ) -> (crate::convert::test_support::TempDir, crate::convert::driver::ConversionOutput) {
        let dir = crate::convert::test_support::tempdir().unwrap();
        let req = request(cities, spec, "Giant");
        let out = convert(&StdFs, &req, dir.path(), &OutputMode::Isolated).unwrap();
        let (cells_x, cells_z) = spec.size.cells();
        assert_eq!((out.stitched.vertices_x, out.stitched.vertices_z), (cells_x + 1, cells_z + 1));
        assert_eq!(out.stitched.altitudes.len(), (cells_x + 1) * (cells_z + 1));
        assert_eq!(out.snapshot.cells(), (cells_x, cells_z));
        assert_eq!(verify_giant_city(&out.snapshot), Ok(()));

        let back = read_tile_terrain(&StdFs, &out.tile_path).unwrap();
        assert_eq!(back.vertices(), (cells_x + 1, cells_z + 1));
        assert_eq!(back.altitudes, out.stitched.altitudes);
        let bytes = std::fs::read(&out.tile_path).unwrap();
        let rec = read_regional_record_from(&mut Cursor::new(&bytes)).unwrap();
        // Founded sources make an established giant city, which the region shows with their summed population.
        let founded = cities.iter().any(|(_, s)| s.is_founded());
        let population: u64 = cities.iter().map(|(_, s)| s.state.population).sum();
        assert_eq!(
            (rec.tile_x, rec.tile_y, rec.size_x, rec.size_y, rec.established, u64::from(rec.population)),
            (0, 0, spec.size.width(), spec.size.height(), u8::from(founded), if founded { population } else { 0 })
        );
        let plan = crate::convert::build_plan::read_build_plan(&StdFs, &out.tile_path).unwrap();
        assert_eq!(plan.is_some(), founded, "founded sources leave a build plan");
        assert_eq!(plan.unwrap_or_default(), out.build_plan);
        let stamp = stamp_entries(&out.tile_path);
        assert_eq!(stamp.len(), 1);
        assert_eq!(stamp[0].0, "giant_city");
        assert_eq!(stamp[0].2, format!("city of {cells_x}x{cells_z} cells"));

        let config = std::fs::read(&out.config_path).unwrap();
        assert_eq!(region_size(&config).unwrap(), spec.size);
        assert_eq!(read_locations(&config).unwrap(), vec![CityLocation { x: 0, y: 0, size: spec.size }]);
        (dir, out)
    }

    #[test]
    fn block_sizes_are_any_rectangle_up_to_the_u16_cell_limit() {
        assert_eq!(BlockSize::default(), BlockSize::CLASSIC);
        assert_eq!(BlockSize::CLASSIC.cells(), (512, 512));
        assert_eq!(size(12, 12).cells(), (768, 768));
        assert_eq!(size(16, 16).vertices(), (1025, 1025));
        assert_eq!(size(10, 6).cells(), (640, 384));
        assert_eq!(size(MAX_BLOCK_UNITS, 1).cells().0, MAX_CITY_CELLS);
        // Every cell coordinate of the widest city fits a u16, and so does its last vertex.
        assert!(u16::try_from(MAX_CITY_CELLS).is_ok());
        assert_eq!(MAX_CITY_CELLS, 65_472);
        for (w, h) in [(0, 8), (8, 0), (-1, 4), (MAX_BLOCK_UNITS + 1, 1), (1, MAX_BLOCK_UNITS + 1)] {
            assert_eq!(BlockSize::new(w, h), Err(BlockError::InvalidSize { width: w, height: h }));
        }
        // Only the original's three squares are vanilla; everything else needs the mod.
        for units in [1, 2, 4] {
            assert!(size(units, units).is_vanilla());
        }
        for (w, h) in [(3, 3), (8, 8), (4, 2), (5, 4), (12, 12), (1, 2)] {
            assert!(size(w, h).needs_giant_city_mod(), "{w}x{h}");
        }
    }

    #[test]
    fn the_classic_8x8_block_converts_as_before() {
        let (_dir, out) = convert_and_check(&uniform(8, 8, 4), BlockSpec::classic(0, 0));
        // The classic config.bmp stays the white 8x8 bitmap the region already reads.
        assert_eq!(std::fs::read(&out.config_path).unwrap(), giant_config_bmp(BlockSize::CLASSIC));
        assert_eq!(stamp_entries(&out.tile_path)[0].2, "city of 512x512 cells");
        // One road crossing per inner seam row: two cities per row, two rows.
        let crosses = out.seam_actions.iter().filter(|a| matches!(a, SeamAction::CrossSeamDrag { .. })).count();
        assert_eq!(crosses, 2);
    }

    #[test]
    fn a_12x12_block_of_nine_large_cities_converts() {
        let (_dir, out) = convert_and_check(&uniform(12, 12, 4), BlockSpec::new(0, 0, size(12, 12)));
        assert_eq!(out.transplant.tiles.len(), 9);
        assert_eq!(out.transplant.tiles[8].offset_cells, (512, 512));
        assert_eq!(out.transplant.tiles[8].offset_metres, (8192.0, 8192.0));
        // Three cities per row: two seams crossed in each of three rows.
        let crosses = out.seam_actions.iter().filter(|a| matches!(a, SeamAction::CrossSeamDrag { .. })).count();
        assert_eq!(crosses, 6);
        // Neighbour connections survive only on the 768-cell border.
        assert!(out.snapshot.neighbor_connections.iter().all(|&(x, z)| x == 0 || x == 767 || z == 0 || z == 767));
        assert_eq!(out.snapshot.neighbor_connections.len(), 6);
    }

    #[test]
    fn a_16x16_block_of_sixteen_large_cities_converts() {
        let (_dir, out) = convert_and_check(&uniform(16, 16, 4), BlockSpec::new(0, 0, size(16, 16)));
        assert_eq!(out.snapshot.lots.len(), 16);
        let last = out.snapshot.lots.last().unwrap();
        assert_eq!((last.x, last.z), (768 + 3, 768 + 3));
        assert_eq!(stamp_entries(&out.tile_path)[0].2, "city of 1024x1024 cells");
    }

    #[test]
    fn a_10x6_rectangle_of_mixed_cities_converts() {
        let mut cities = vec![source("a", 0, 0, 4, 1), source("b", 4, 0, 4, 2)];
        for (i, (x, y)) in [(8, 0), (8, 2), (8, 4), (0, 4), (2, 4), (4, 4), (6, 4)].into_iter().enumerate() {
            cities.push(source(&format!("m{i}"), x, y, 2, 10 + i as u32));
        }
        let (_dir, out) = convert_and_check(&cities, BlockSpec::new(0, 0, size(10, 6)));
        assert_eq!(stamp_entries(&out.tile_path)[0].2, "city of 640x384 cells");
        // The edge strips of a rectangular city: columns hold 385 vertices, rows 641.
        let records = encode_terrain_records(&out.stitched);
        let strip = |n: u32| {
            let bytes = &records.iter().find(|(k, _)| k.instance_id == n).unwrap().1;
            u32::from_le_bytes(bytes[2..6].try_into().unwrap())
        };
        assert_eq!([strip(100), strip(101), strip(102), strip(103)], [385, 641, 385, 641]);
        // The medium at (8, 4) owns the far corner of the giant city.
        let place = out.transplant.tiles.iter().find(|t| t.name == "m2").unwrap();
        assert_eq!(place.offset_cells, (512, 256));
        // Every source's road row lands inside the city and the neighbour rule follows the rectangle's border.
        assert!(out.snapshot.neighbor_connections.iter().all(|&(x, z)| x == 0 || x == 639 || z == 0 || z == 383));
    }

    #[test]
    fn a_rectangle_seam_layout_has_seams_both_ways() {
        let layout = SeamLayout::uniform(size(10, 6), 2);
        assert_eq!(layout.cells(), (640, 384));
        let pairs = layout.internal_pairs();
        // Four vertical seams of 384 cells and two horizontal ones of 640.
        assert_eq!(pairs.len(), 4 * 384 + 2 * 640);
        assert!(pairs.contains(&((511, 383), (512, 383))));
        assert!(pairs.contains(&((639, 255), (639, 256))));
        assert!(SeamLayout::uniform(size(10, 6), 16).internal_pairs().is_empty());
    }

    /// A region of 12×8 units holding a city on every 4×4 square and nothing else; the whole region becomes one city.
    #[test]
    fn the_whole_region_converts_into_one_city() {
        let src = crate::convert::test_support::tempdir().unwrap();
        let region = size(12, 8);
        // The region's own config.bmp: six blue 4x4 cities.
        let blue = BlockSize::square(4).unwrap();
        let mut config = giant_config_bmp(region);
        for (x, y) in [(0, 0), (4, 0), (8, 0), (0, 4), (4, 4), (8, 4)] {
            config = paint_block(&config, x, y, blue).unwrap();
        }
        assert_eq!(read_locations(&config).unwrap().len(), 6);
        std::fs::write(src.path().join("config.bmp"), &config).unwrap();
        let cities = uniform(12, 8, 4);
        let mut tiles = Vec::new();
        for (t, s) in &cities {
            let path = src.path().join(format!("{}.sc4", t.name));
            let rec = RegionalRecord {
                city_name: t.name.clone(),
                established: 1,
                ..RegionalRecord::unfounded(t.tile_x, t.tile_y, t.size_x, 250.0)
            };
            let key = TGI { type_id: REGIONAL_TYPE, group_id: REGIONAL_GROUP, instance_id: 0 };
            write_source_fixture_with_records(&StdFs, &path, s, &[(key, encode_regional_record(&rec))]).unwrap();
            tiles.push(path);
        }
        let scan = scan_region_dir(&StdFs, src.path()).unwrap();
        assert_eq!(scan.tiles.len(), 6);
        let spec = BlockSpec::full_region(region_size_of_file(&StdFs, &src.path().join("config.bmp")).unwrap());
        assert_eq!(spec.size, region);
        let plan = plan_block(&scan.tiles, spec).unwrap();
        let sources = plan.tiles.iter().map(|p| read_source_tile(&StdFs, &p.tile.path).unwrap()).collect();
        let req = ConversionRequest::new(plan, sources, "Metropolis");

        let dst = crate::convert::test_support::tempdir().unwrap();
        let out = convert(&StdFs, &req, dst.path(), &OutputMode::KeepOthers { source_region: src.path().to_owned() })
            .unwrap();
        assert_eq!((out.stitched.vertices_x, out.stitched.vertices_z), (769, 513));
        let painted = std::fs::read(dst.path().join("config.bmp")).unwrap();
        assert_eq!(read_locations(&painted).unwrap(), vec![CityLocation { x: 0, y: 0, size: region }]);
        assert_eq!(stamp_entries(&out.tile_path)[0].2, "city of 768x512 cells");
        for path in tiles {
            assert!(!dst.path().join(path.file_name().unwrap()).exists());
        }
    }

    #[test]
    fn a_block_larger_than_the_region_is_refused_before_anything_is_written() {
        let src = crate::convert::test_support::tempdir().unwrap();
        std::fs::write(src.path().join("config.bmp"), giant_config_bmp(size(8, 8))).unwrap();
        let req = request(&uniform(12, 12, 4), BlockSpec::new(0, 0, size(12, 12)), "Giant");
        let dst = crate::convert::test_support::tempdir().unwrap();
        let err = convert(&StdFs, &req, dst.path(), &OutputMode::KeepOthers { source_region: src.path().to_owned() });
        assert!(matches!(err, Err(ConversionError::OutsideRegion { region_width: 8, block_width: 12, .. })), "{err:?}");
        assert_eq!(std::fs::read_dir(dst.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_stamp_names_the_exact_cell_dimensions() {
        for (w, h, reason) in [
            (8, 8, "city of 512x512 cells"),
            (12, 12, "city of 768x768 cells"),
            (16, 16, "city of 1024x1024 cells"),
            (10, 6, "city of 640x384 cells"),
            (1, 9, "city of 64x576 cells"),
            (4, 2, "city of 256x128 cells"),
        ] {
            assert_eq!(giant_stamp_reason(size(w, h)), reason);
            let raw = giant_stamp("1.0.0", size(w, h));
            let entries = stamp_in(&raw);
            assert_eq!(entries, vec![("giant_city".to_owned(), "1.0.0".to_owned(), reason.to_owned())]);
        }
    }

    /// A block of an original size is an ordinary city: no stamp, the original's colour in `config.bmp`.
    #[test]
    fn a_vanilla_sized_block_is_written_without_a_stamp() {
        let cities = uniform(4, 4, 2);
        let dir = crate::convert::test_support::tempdir().unwrap();
        let req = request(&cities, BlockSpec::new(0, 0, size(4, 4)), "Merged");
        let out = convert(&StdFs, &req, dir.path(), &OutputMode::Isolated).unwrap();
        assert!(stamp_entries(&out.tile_path).is_empty());
        let config = std::fs::read(&out.config_path).unwrap();
        assert_eq!(read_locations(&config).unwrap(), vec![CityLocation { x: 0, y: 0, size: size(4, 4) }]);
        assert_eq!(block_colours(size(4, 4)), vec![[0, 0, 255]]);
        let bytes = std::fs::read(&out.tile_path).unwrap();
        let rec = read_regional_record_from(&mut Cursor::new(&bytes)).unwrap();
        assert_eq!((rec.size_x, rec.size_y), (4, 4));
    }

    #[test]
    fn a_terrain_that_does_not_fit_the_block_is_not_written() {
        let meta = GiantTileMeta {
            tile_x: 0,
            tile_y: 0,
            size: size(10, 6),
            name: "Giant".to_owned(),
            base_elevation: 250.0,
            host_version: String::new(),
            established: None,
        };
        let err = write_unfounded_tile(&mut Cursor::new(Vec::new()), &meta, &flat_giant()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    /// The records a modded city's save carries besides the game's own: custom exemplars, plugin records, records
    /// that share the terrain's group, an empty record and a large compressible one.
    fn modded_records() -> Vec<(TGI, Vec<u8>)> {
        let exemplar = 0x6534_284a;
        vec![
            (TGI { type_id: exemplar, group_id: 0x1234_5678, instance_id: 0xdead_0001 }, b"EQZB1###custom".to_vec()),
            (TGI { type_id: exemplar, group_id: 0xa8fb_d372, instance_id: 0x5000_0001 }, vec![7; 300]),
            (TGI { type_id: 0x2977_aa47, group_id: 0x8aa0_0000, instance_id: 42 }, vec![1, 2, 3]),
            (TGI { type_id: 0xc9c0_5c6e, group_id: 0x0bad_f00d, instance_id: 9 }, vec![0xee; 64]),
            (TGI { type_id: 0x8a91_e7e0, group_id: 0xe98f_9525, instance_id: 77 }, vec![9; 10]),
            (TGI { type_id: 0x0bad_c0de, group_id: 0, instance_id: 0 }, Vec::new()),
            (TGI { type_id: 0x4a8f_9c3e, group_id: 0x4a8f_9c3e, instance_id: 1 }, vec![0; 100_000]),
            (TGI { type_id: 0x5c4a_6e10, group_id: 0x0000_0001, instance_id: 1 }, b"not the converter's".to_vec()),
        ]
    }

    /// Writes `cities` as a region folder of full saves (regional record, terrain, state, content), each with
    /// `extra` records too.
    fn write_region(dir: &Path, cities: &[(RegionTile, SourceTile)], extra: &[(TGI, Vec<u8>)]) {
        for (t, s) in cities {
            let rec = RegionalRecord {
                city_name: t.name.clone(),
                established: 1,
                ..RegionalRecord::unfounded_block(t.tile_x, t.tile_y, t.size_x, t.size_y, 250.0)
            };
            let key = TGI { type_id: REGIONAL_TYPE, group_id: REGIONAL_GROUP, instance_id: 0 };
            let mut records = vec![(key, encode_regional_record(&rec))];
            records.extend_from_slice(extra);
            write_source_fixture_with_records(&StdFs, &dir.join(format!("{}.sc4", t.name)), s, &records).unwrap();
        }
    }

    /// Scans `dir`, plans `spec` and reads every source city back from disk.
    fn request_from_disk(dir: &Path, spec: BlockSpec) -> ConversionRequest {
        let scan = scan_region_dir(&StdFs, dir).unwrap();
        assert!(scan.skipped.is_empty(), "{:?}", scan.skipped);
        let plan = plan_block(&scan.tiles, spec).unwrap();
        let sources = plan.tiles.iter().map(|p| read_source_tile(&StdFs, &p.tile.path).unwrap()).collect();
        ConversionRequest::new(plan, sources, "Giant")
    }

    #[test]
    fn modded_cities_with_extra_records_convert_like_clean_ones() {
        let mut cities = uniform(10, 6, 2);
        // A plugin's custom network crossing the seam at x = 128 in the first row of cities.
        let ew = EdgeMask::EAST | EdgeMask::WEST;
        cities[0].1.content.network_cells.push((CUSTOM_NET, 127, 5, ew));
        cities[1].1.content.network_cells.push((CUSTOM_NET, 0, 5, ew));
        let spec = BlockSpec::new(0, 0, size(10, 6));

        let clean = crate::convert::test_support::tempdir().unwrap();
        write_region(clean.path(), &cities, &[]);
        let modded = crate::convert::test_support::tempdir().unwrap();
        write_region(modded.path(), &cities, &modded_records());

        // Every source reads back exactly as written, extra records or not.
        let modded_req = request_from_disk(modded.path(), spec);
        for (placed, read) in modded_req.plan.tiles.iter().zip(&modded_req.sources) {
            let (_, written) = cities.iter().find(|(t, _)| t.name == placed.tile.name).unwrap();
            assert_eq!(read, written);
        }
        let out_clean = crate::convert::test_support::tempdir().unwrap();
        let out_modded = crate::convert::test_support::tempdir().unwrap();
        let a =
            convert(&StdFs, &request_from_disk(clean.path(), spec), out_clean.path(), &OutputMode::Isolated).unwrap();
        let b = convert(&StdFs, &modded_req, out_modded.path(), &OutputMode::Isolated).unwrap();
        assert_eq!(a.stitched, b.stitched);
        assert_eq!(a.seam_actions, b.seam_actions);
        assert_eq!(crate::convert::verify::diff_snapshots(&a.snapshot, &b.snapshot), Vec::new());
        assert!(b.seam_actions.contains(&SeamAction::CrossSeamDrag {
            net_type: CUSTOM_NET,
            from: (127, 5),
            to: (128, 5)
        }));
        // The two tiles are the same file but for the creation and modification dates of the DBPF header.
        let (a, b) = (std::fs::read(&a.tile_path).unwrap(), std::fs::read(&b.tile_path).unwrap());
        assert_eq!((&a[..24], &a[32..]), (&b[..24], &b[32..]));
    }

    #[test]
    fn classes_a_plugin_added_are_skipped_unless_refused() {
        let plugin_class = 0x1bad_cafe;
        assert_eq!(policy_for(plugin_class), None);
        assert_eq!(policy_for_lenient(plugin_class), Some(ClassPolicy::Drop));
        // Listed classes keep their own policy under either rule.
        assert_eq!(policy_for_lenient(0xc9bd_5d4a), Some(ClassPolicy::Transplant));
        assert_eq!(UnknownClasses::Refuse.resolver()(plugin_class), None);
        assert_eq!(UnknownClasses::Drop.resolver()(plugin_class), Some(ClassPolicy::Drop));
        let req = request(&uniform(8, 8, 4), BlockSpec::classic(0, 0), "Giant");
        assert_eq!(req.unknown_classes, UnknownClasses::Drop);
        let dir = crate::convert::test_support::tempdir().unwrap();
        let out = convert(&StdFs, &req, dir.path(), &OutputMode::Isolated).unwrap();
        assert_eq!(out.transplant.resolver()(plugin_class), Some(ClassPolicy::Drop));
        let strict = ConversionRequest { unknown_classes: UnknownClasses::Refuse, ..req };
        let dir = crate::convert::test_support::tempdir().unwrap();
        let out = convert(&StdFs, &strict, dir.path(), &OutputMode::Isolated).unwrap();
        assert_eq!(out.transplant.resolver()(plugin_class), None);
    }

    #[test]
    fn a_rectangular_terrain_round_trips_through_the_tile() {
        let mut t = TileTerrain::flat_rect(640, 384, 50.0);
        t.set_altitude(639, 0, 7.0);
        t.set_altitude(0, 383, 9.0);
        t.set_flags(640, 384, LOCKED_FLAG);
        let tiles = vec![RegionTile { size_y: 6, ..tile("rect", 0, 0, 10) }];
        let plan = plan_block(&tiles, BlockSpec::new(0, 0, size(10, 6))).unwrap();
        let stitched = stitch(&plan, &[t.clone()]).unwrap();
        assert_eq!(stitched.altitudes, t.altitudes);
        let meta = GiantTileMeta::for_plan(&plan, "Rect");
        let mut buf = Cursor::new(Vec::new());
        write_unfounded_tile(&mut buf, &meta, &stitched).unwrap();
        let back = read_tile_terrain_from(&mut Cursor::new(buf.into_inner())).unwrap();
        assert_eq!(back, t);
    }

    #[test]
    fn a_terrain_count_its_records_cannot_hold_is_refused() {
        // A misc record claiming the widest city, with an altitude record of one value.
        let mut dbpf = avenue_dbpf::dbpf_writer::DBPFWriter::new(crate::convert::DBPF_TIMESTAMP);
        let mut buf = Cursor::new(Vec::new());
        let key = |type_id, instance_id| TGI { type_id, group_id: 0xe98f_9525, instance_id };
        let mut misc = 2u16.to_le_bytes().to_vec();
        for v in [65_473u32, 65_473, 0, 0, 0] {
            misc.extend_from_slice(&v.to_le_bytes());
        }
        dbpf.write_record(&mut buf, key(0x8a91_e7e3, 3), &misc).unwrap();
        let mut alt = 2u16.to_le_bytes().to_vec();
        alt.extend_from_slice(&1.0f32.to_le_bytes());
        dbpf.write_record(&mut buf, key(0xa9dd_6ff4, 1), &alt).unwrap();
        dbpf.flush(&mut buf, crate::convert::DBPF_TIMESTAMP).unwrap();
        let err = read_tile_terrain_from(&mut Cursor::new(buf.into_inner())).unwrap_err();
        assert!(matches!(err, StitchError::Record("terrain altitudes")), "{err:?}");
    }

    /// Neither the original game nor the region's classic giant rule may read a pixel of the general encoding as a
    /// city: no pixel has exactly one channel at 255, and none is white.
    #[test]
    fn the_general_encoding_is_invisible_to_the_original_reader() {
        for (w, h) in [(12, 12), (10, 6), (1, 5), (5, 1), (2, 1), (1, 2), (3, 3), (16, 16), (9, 8)] {
            for c in block_colours(size(w, h)) {
                let at_255: usize = c.iter().map(|&v| usize::from(v == u8::MAX)).sum();
                assert_eq!(at_255, 2, "{w}x{h}: {c:?}");
            }
        }
        assert_eq!(block_colour(size(12, 12), 0, 0), ANCHOR);
        assert_eq!(block_colour(size(12, 12), 5, 5), BODY);
    }

    #[test]
    fn config_bitmaps_round_trip_every_shape() {
        for (w, h) in [(1, 1), (2, 2), (4, 4), (8, 8), (12, 12), (16, 16), (10, 6), (6, 10), (1, 5), (5, 1), (2, 1)] {
            let s = size(w, h);
            let bmp = giant_config_bmp(s);
            assert_eq!(region_size(&bmp).unwrap(), s);
            assert_eq!(read_locations(&bmp).unwrap(), vec![CityLocation { x: 0, y: 0, size: s }], "{w}x{h}");
        }
    }

    /// Two giant cities side by side, offset by a row, and original cities around them all decode on their own.
    #[test]
    fn neighbouring_giant_cities_decode_separately() {
        let region = size(30, 20);
        let mut bmp = vec![];
        let mut first = true;
        for (x, y, s) in [
            (0, 0, size(12, 12)),
            (12, 1, size(10, 6)),
            (12, 7, size(1, 5)),
            (13, 7, size(5, 1)),
            (22, 0, BlockSize::CLASSIC),
            (0, 12, size(4, 4)),
            (4, 12, size(2, 2)),
            (6, 12, size(1, 1)),
        ] {
            if first {
                bmp = giant_config_bmp(region);
                // Start from a black region.
                let black = bmp.len() - 54;
                bmp[54..].copy_from_slice(&vec![0; black]);
                first = false;
            }
            bmp = paint_block(&bmp, x, y, s).unwrap();
        }
        let locations = read_locations(&bmp).unwrap();
        let mut got: Vec<(i32, i32, i32, i32)> =
            locations.iter().map(|l| (l.x, l.y, l.size.width(), l.size.height())).collect();
        got.sort_unstable();
        assert_eq!(
            got,
            vec![
                (0, 0, 12, 12),
                (0, 12, 4, 4),
                (4, 12, 2, 2),
                (6, 12, 1, 1),
                (12, 1, 10, 6),
                (12, 7, 1, 5),
                (13, 7, 5, 1),
                (22, 0, 8, 8),
            ]
        );
    }

    /// A 16-colour palette without the giant colours: the bitmap is rewritten as 24 bits with the same pixels.
    #[test]
    fn painting_an_indexed_bitmap_without_the_colours_rewrites_it_as_24_bits() {
        let (w, h) = (16u32, 16u32);
        let colours: [[u8; 3]; 3] = [[0, 0, 0], [0, 0, 255], [0, 255, 0]];
        let row = w.next_multiple_of(4);
        let mut bmp = b"BM".to_vec();
        let pixels = 54 + 16 * 4;
        for v in [pixels + row * h, 0, pixels, 40, w, h] {
            bmp.extend_from_slice(&v.to_le_bytes());
        }
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&8u16.to_le_bytes());
        for v in [0u32, row * h, 2835, 2835, 16, 0] {
            bmp.extend_from_slice(&v.to_le_bytes());
        }
        for i in 0..16 {
            let [r, g, b] = colours.get(i).copied().unwrap_or([9, 9, 9]);
            bmp.extend_from_slice(&[b, g, r, 0]);
        }
        // A blue 4x4 city in the top-left corner (rows bottom-up), green 2x2 at (14, 14), black elsewhere.
        for stored in 0..h {
            let y = h - 1 - stored;
            for x in 0..w {
                let index = if x < 4 && y < 4 {
                    1
                } else if x >= 14 && y >= 14 {
                    2
                } else {
                    0
                };
                bmp.push(index);
            }
        }
        assert_eq!(read_locations(&bmp).unwrap().len(), 2);
        let painted = paint_block(&bmp, 4, 0, size(10, 6)).unwrap();
        assert_eq!(u16::from_le_bytes(painted[28..30].try_into().unwrap()), 24);
        let mut got: Vec<_> = read_locations(&painted).unwrap();
        got.sort_by_key(|l| (l.x, l.y));
        assert_eq!(
            got,
            vec![
                CityLocation { x: 0, y: 0, size: size(4, 4) },
                CityLocation { x: 4, y: 0, size: size(10, 6) },
                CityLocation { x: 14, y: 14, size: size(2, 2) },
            ]
        );
    }

    #[test]
    fn painting_a_32_bit_bitmap_keeps_its_channel_order() {
        // A 32-bit BI_BITFIELDS bitmap with red in the low byte (an unusual but valid layout).
        let (w, h) = (12u32, 12u32);
        let mut bmp = b"BM".to_vec();
        let pixels = 54 + 12;
        for v in [pixels + w * h * 4, 0, pixels, 40, w, h] {
            bmp.extend_from_slice(&v.to_le_bytes());
        }
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&32u16.to_le_bytes());
        for v in [3u32, w * h * 4, 2835, 2835, 0, 0, 0x0000_00ff, 0x0000_ff00, 0x00ff_0000] {
            bmp.extend_from_slice(&v.to_le_bytes());
        }
        bmp.resize(pixels as usize + (w * h * 4) as usize, 0);
        let painted = paint_block(&bmp, 0, 0, size(12, 12)).unwrap();
        assert_eq!(read_locations(&painted).unwrap(), vec![CityLocation { x: 0, y: 0, size: size(12, 12) }]);
        // The anchor is the top-left pixel, stored in the last row: red 255 in the low byte, blue 255 above green.
        let at = pixels as usize + (11 * w * 4) as usize;
        assert_eq!(&painted[at..at + 4], &[255, 0, 255, 0]);
    }
}
