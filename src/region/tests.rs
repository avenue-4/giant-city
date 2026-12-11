use std::path::Path;

use super::*;
use crate::convert::fs::MemFs;
use crate::fixtures::{ROAD, write_region};

const REGION: &str = "/region";
const OUT: &str = "/out";

fn run_on(fs: &MemFs, request: &ConvertRequest, cells: &NetworkCells) -> Result<RunReport, RunError> {
    run(fs, Path::new(REGION), Path::new(OUT), request, cells, 7, "")
}

fn whole(name: &str) -> ConvertRequest {
    ConvertRequest { block: BlockChoice::FullRegion, name: name.to_owned(), keep_others: true, ..Default::default() }
}

#[test]
fn a_founded_region_converts_into_one_verified_mega_city() {
    let fs = MemFs::new();
    write_region(&fs, Path::new(REGION), 8, 8, 4, true);
    let report = run_on(&fs, &whole("Mega City"), &Vec::new()).unwrap();
    assert_eq!((report.sources, report.skipped), (4, 0));
    assert_eq!(report.spec.size, BlockSize::CLASSIC);
    assert_eq!(report.output.tile_path, Path::new("/out/City - Mega City.sc4"));
    // The four cities are gone from the copy, which holds the mega city and the region's config.bmp.
    let mut names: Vec<String> =
        fs.list(Path::new(OUT)).unwrap().iter().map(|e| e.path.file_name().unwrap().to_string_lossy().into()).collect();
    names.sort();
    assert_eq!(names, ["City - Mega City.sc4", "config.bmp"]);
    // The plan rides in the tile as the mod's record; the replay reads it back in game.
    assert_eq!(report.output.build_plan.name, "Mega City");
    assert_eq!(report.output.build_plan.funds, 40_000);
    assert!(!report.output.build_plan.networks.is_empty());
    let text = report.to_string();
    assert!(text.starts_with("giant city of 8x8 region units (512x512 cells) at (0, 0) from 4 cities\n"), "{text}");
    // The staging folder named after the job is gone.
    assert!(fs.paths().iter().all(|p| !p.to_string_lossy().contains(".converting-")));
}

#[test]
fn the_network_cells_the_host_read_replace_the_saved_pieces() {
    let fs = MemFs::new();
    write_region(&fs, Path::new(REGION), 8, 8, 4, true);
    // The host read one north-south road cell (north and south sides) in the first city and nothing else there.
    let cells = vec![("City - c0_0.sc4".to_owned(), vec![NetworkCell { x: 5, z: 6, network: 0, edges: 2 | 8 }])];
    let report = run_on(&fs, &whole("Mega City"), &cells).unwrap();
    let in_first: Vec<_> =
        report.output.build_plan.networks.iter().filter(|&&(_, x, z, _)| x < 256 && z < 256).copied().collect();
    assert_eq!(in_first, vec![(ROAD, 5, 6, EdgeMask::NORTH | EdgeMask::SOUTH)]);
    // The other cities keep the pieces their saves hold.
    assert!(report.output.build_plan.networks.iter().any(|&(_, x, z, _)| x >= 256 || z >= 256));
}

#[test]
fn network_cells_map_the_hosts_sides_onto_the_converters() {
    let piece = |edges| NetworkCell { x: 1, z: 2, network: 3, edges }.piece().unwrap().3;
    assert_eq!(piece(1), EdgeMask::WEST);
    assert_eq!(piece(2), EdgeMask::NORTH);
    assert_eq!(piece(4), EdgeMask::EAST);
    assert_eq!(piece(8), EdgeMask::SOUTH);
    assert_eq!(piece(0xf0), EdgeMask::NONE);
    assert_eq!(NetworkCell { x: 70_000, ..Default::default() }.piece(), None);
    assert_eq!(NetworkCell { z: 70_000, ..Default::default() }.piece(), None);
    assert_eq!(NetworkCell { x: 9, z: 4, network: 6, edges: 0 }.piece().unwrap().0, NetType(6));
}

#[test]
fn an_unfounded_region_becomes_an_unfounded_giant_city_without_a_plan() {
    let fs = MemFs::new();
    write_region(&fs, Path::new(REGION), 8, 8, 4, false);
    let report = run_on(&fs, &ConvertRequest::default(), &Vec::new()).unwrap();
    assert!(report.output.build_plan.is_empty());
    assert_eq!(report.output.tile_path, Path::new("/out/City - Giant City.sc4"));
    // Isolated: only the giant city and its own config.bmp.
    assert_eq!(fs.list(Path::new(OUT)).unwrap().len(), 2);
}

#[test]
fn the_block_is_found_from_the_cities_or_must_be_chosen() {
    let fs = MemFs::new();
    // A 16x16 region whose 8x8 corner is covered: the classic block there is the only one.
    write_region(&fs, Path::new(REGION), 16, 8, 4, false);
    let report = run_on(&fs, &ConvertRequest::default(), &Vec::new()).unwrap();
    assert_eq!((report.spec.origin_x, report.spec.origin_y), (0, 0));

    // Blocks of 4x4 units: four are covered, so one must be named.
    let fs = MemFs::new();
    write_region(&fs, Path::new(REGION), 16, 8, 4, false);
    let four = ConvertRequest { block: BlockChoice::Units { width: 4, height: 4 }, ..Default::default() };
    let err = run_on(&fs, &four, &Vec::new()).unwrap_err().to_string();
    assert!(err.starts_with("4 blocks of 4x4 region units are covered; choose one with --origin X,Y"), "{err}");
    let chosen = ConvertRequest { origin: Some((4, 4)), ..four };
    assert_eq!(run_on(&fs, &chosen, &Vec::new()).unwrap().sources, 1);

    // A block the region does not hold.
    let outside = ConvertRequest { origin: Some((12, 12)), ..ConvertRequest::default() };
    let err = run_on(&MemFs::new(), &outside, &Vec::new());
    assert!(err.is_err());
    let fs = MemFs::new();
    write_region(&fs, Path::new(REGION), 16, 8, 4, false);
    let err = run_on(&fs, &outside, &Vec::new()).unwrap_err().to_string();
    assert_eq!(err, "the block of 8x8 units at (12, 12) does not fit the region");
    let nowhere = ConvertRequest { block: BlockChoice::Units { width: 12, height: 12 }, ..ConvertRequest::default() };
    let err = run_on(&fs, &nowhere, &Vec::new()).unwrap_err().to_string();
    assert_eq!(err, "no block of 12x12 region units is covered by the region's cities");
}

#[test]
fn a_bad_request_is_refused_before_anything_is_read_or_written() {
    let fs = MemFs::new();
    write_region(&fs, Path::new(REGION), 8, 8, 4, false);
    let before = fs.paths();
    for (request, want) in [
        (ConvertRequest { name: "a/b".to_owned(), ..Default::default() }, "cannot name a city file"),
        (ConvertRequest { name: String::new(), ..Default::default() }, "cannot name a city file"),
        (
            ConvertRequest { block: BlockChoice::FullRegion, origin: Some((0, 0)), ..Default::default() },
            "an origin cannot be given",
        ),
        (
            ConvertRequest { block: BlockChoice::Units { width: 17, height: 1 }, ..Default::default() },
            "a city side spans at most 16 region units, not 17x1",
        ),
        (
            ConvertRequest { block: BlockChoice::Units { width: 1, height: 17 }, ..Default::default() },
            "a city side spans at most 16 region units, not 1x17",
        ),
        (
            ConvertRequest { block: BlockChoice::Units { width: 0, height: 4 }, ..Default::default() },
            "a city side spans at most 16 region units, not 0x4",
        ),
    ] {
        let err = run_on(&fs, &request, &Vec::new()).unwrap_err().to_string();
        assert!(err.contains(want), "{err}");
    }
    let err = run(&fs, Path::new(REGION), Path::new("/region/inside"), &ConvertRequest::default(), &Vec::new(), 1, "")
        .unwrap_err()
        .to_string();
    assert!(err.contains("outside the source region"), "{err}");
    assert_eq!(fs.paths(), before);
}

#[test]
fn the_whole_region_needs_its_config_bitmap() {
    let fs = MemFs::new();
    write_region(&fs, Path::new(REGION), 8, 8, 4, false);
    fs.remove(Path::new("/region/config.bmp")).unwrap();
    let err = run_on(&fs, &whole("Mega"), &Vec::new()).unwrap_err().to_string();
    assert!(err.contains("needs the region's config.bmp"), "{err}");
}

#[test]
fn the_reloader_refuses_a_tile_the_region_does_not_place() {
    let fs = MemFs::new();
    write_region(&fs, Path::new(REGION), 8, 8, 4, true);
    let report = run_on(&fs, &whole("Mega City"), &Vec::new()).unwrap();
    let reloader = RegionReloader::default();
    let transplant = &report.output.transplant;
    assert!(reloader.snapshot(&fs, &report.output.tile_path, transplant, &report.output.seam_actions).is_ok());
    // Moved into a region whose config.bmp has no city there.
    fs.write(
        Path::new("/out/config.bmp"),
        &crate::convert::config_bmp::giant_config_bmp(BlockSize::new(4, 4).unwrap()),
    )
    .unwrap();
    let err = reloader.snapshot(&fs, &report.output.tile_path, transplant, &report.output.seam_actions).unwrap_err();
    assert!(err.to_string().contains("places no city of 8x8 units at (0, 0)"), "{err}");
}
