use avenue_mod_api::{
    CellXZ, Command, Edge, LotCommand, LotConfigId, NetworkCommand, NetworkKind, WorldEditCommand, ZoneKind,
};

use super::*;
use crate::convert::founded::PLOPPED_ZONE;

const ROAD: NetType = NetType(0);
const RAIL: NetType = NetType(1);
const EW: EdgeMask = EdgeMask::from_bits(2 | 8);

fn at(x: i32, z: i32) -> CellXZ {
    CellXZ { x, z }
}

fn lot(configuration: u32, x: u16, z: u16, width: u16, depth: u16, facing: u8, zone_type: u8) -> LotBuild {
    LotBuild { configuration, x, z, width, depth, facing, zone_type, wealth: 1 }
}

#[test]
fn a_connected_run_is_one_drag_and_a_lone_piece_a_drag_of_its_cell() {
    let mut pieces: Vec<_> = (3..=7).map(|x| (ROAD, x, 2, EW)).collect();
    pieces.push((ROAD, 20, 20, EdgeMask::NONE));
    // A run north-south.
    pieces.push((RAIL, 9, 1, EdgeMask::SOUTH));
    pieces.push((RAIL, 9, 2, EdgeMask::NORTH | EdgeMask::SOUTH));
    pieces.push((RAIL, 9, 3, EdgeMask::NORTH));
    let drags = network_drags(&pieces);
    assert_eq!(drags, vec![(ROAD, (3, 2), (7, 2)), (RAIL, (9, 1), (9, 3)), (ROAD, (20, 20), (20, 20))]);
}

#[test]
fn pieces_that_do_not_face_each_other_are_not_joined() {
    // The east piece does not connect back west: two separate pieces.
    let pieces = [(ROAD, 1, 1, EdgeMask::EAST), (ROAD, 2, 1, EdgeMask::EAST)];
    assert_eq!(network_drags(&pieces), vec![(ROAD, (1, 1), (1, 1)), (ROAD, (2, 1), (2, 1))]);
    // Two kinds in one cell are dragged apart.
    let pieces = [(ROAD, 1, 1, EW), (RAIL, 1, 1, EW)];
    assert_eq!(network_drags(&pieces).len(), 2);
    // The sides of a piece listed twice add up.
    let pieces = [(ROAD, 1, 1, EdgeMask::EAST), (ROAD, 1, 1, EdgeMask::WEST), (ROAD, 2, 1, EdgeMask::WEST)];
    assert_eq!(network_drags(&pieces), vec![(ROAD, (1, 1), (2, 1))]);
}

#[test]
fn zones_are_dragged_as_rectangles_of_one_zone() {
    let mut cells = Vec::new();
    for z in 0..3 {
        for x in 0..4 {
            cells.push((x, z, 1));
        }
    }
    cells.push((4, 0, 1)); // a longer first row: its own strip
    cells.push((0, 5, 6)); // another zone
    let rects = zone_rects(&cells);
    assert_eq!(rects, vec![(1, (0, 0), (4, 0)), (1, (0, 1), (3, 2)), (6, (0, 5), (0, 5))]);
    let covered: usize =
        rects.iter().map(|&(_, (x1, z1), (x2, z2))| usize::from(x2 - x1 + 1) * usize::from(z2 - z1 + 1)).sum();
    assert_eq!(covered, cells.len());
}

#[test]
fn day_numbers_become_calendar_dates() {
    let d = date_of(2_451_545);
    assert_eq!((d.day_number, d.year, d.month, d.day), (2_451_545, 2000, 1, 1));
    let d = date_of(2_451_604); // 2000-02-29, a leap day
    assert_eq!((d.year, d.month, d.day), (2000, 2, 29));
    let d = date_of(2_451_605);
    assert_eq!((d.year, d.month, d.day), (2000, 3, 1));
    let d = date_of(2_415_385); // the eve of 1901
    assert_eq!((d.year, d.month, d.day), (1900, 12, 31));
    assert_eq!(date_of(0), Date::default());
}

#[test]
fn city_names_are_one_line_within_the_games_length() {
    assert_eq!(city_name("Mega City"), "Mega City");
    assert_eq!(city_name("a\nb"), "ab");
    assert_eq!(city_name("  "), crate::region::DEFAULT_NAME);
    let long = "é".repeat(40); // 80 bytes
    let cut = city_name(&long);
    assert_eq!(cut.len(), 64);
    assert!(long.starts_with(&cut));
}

#[test]
fn a_plan_replays_inside_one_bulk_bracket_in_the_games_order() {
    let plan = BuildPlan {
        name: "Giant".to_owned(),
        funds: 12_345,
        population: 10,
        date: 2_451_545,
        networks: (0..3).map(|x| (ROAD, x, 0, EW)).chain([(NetType(4), 5, 5, EdgeMask::NONE)]).collect(),
        seam_drags: vec![(ROAD, (255, 10), (256, 10))],
        zones: vec![(10, 10, 1), (11, 10, 1), (21, 21, 1), (30, 30, 0), (40, 30, 11)],
        lots: vec![
            lot(0x1234, 20, 20, 3, 2, 2, PLOPPED_ZONE),
            lot(0, 10, 12, 2, 2, 0, 1),
            lot(0x99, 40, 40, 1, 1, 9, 1),
        ],
        dropped_classes: Vec::new(),
    };
    let replay = replay_commands(&plan);
    let want = vec![
        Command::WorldEdit(WorldEditCommand::BeginBulk),
        Command::Network(NetworkCommand::Drag { kind: NetworkKind::Road, from: at(0, 0), to: at(2, 0) }),
        Command::Network(NetworkCommand::Drag { kind: NetworkKind::Road, from: at(255, 10), to: at(256, 10) }),
        Command::Lots(LotCommand::PlopLot {
            request: REPLAY_REQUEST,
            lot: LotConfigId(0x1234),
            cell: at(21, 21),
            facing: Edge::East,
        }),
        // The empty zoned lot over its own cells.
        Command::Lots(LotCommand::PlaceZoneCells {
            zone: ZoneKind::ResidentialLow,
            cells: vec![at(10, 12), at(11, 12), at(10, 13), at(11, 13)],
            auto_streets: false,
        }),
        // Loose zoned cells; (21, 21) lies under the placed lot.
        Command::Lots(LotCommand::PlaceZoneCells {
            zone: ZoneKind::ResidentialLow,
            cells: vec![at(10, 10), at(11, 10)],
            auto_streets: false,
        }),
        Command::WorldEdit(WorldEditCommand::FoundCity {
            name: "Giant".to_owned(),
            funds: Money(12_345),
            date: date_of(2_451_545),
        }),
        Command::WorldEdit(WorldEditCommand::EndBulk),
    ];
    assert_eq!(replay.commands, want);
    assert_eq!((replay.networks, replay.lots, replay.zones), (2, 1, 2));
    // The pipe is not dragged, the lot facing 9 names no side, an airport zone cannot be painted; unzoned cells
    // need nothing.
    assert_eq!(replay.skipped, Skipped { networks: 1, lots: 1, zones: 1 });
    assert!(replay.commands.iter().all(|c| c.check().is_ok()));
}

#[test]
fn a_zone_larger_than_one_command_is_split_and_a_debt_is_founded_at_zero() {
    let cells: Vec<(u16, u16, u8)> = (0..100).flat_map(|z| (0..50).map(move |x| (x, z, 4))).collect();
    let plan = BuildPlan { name: "G".to_owned(), funds: -5, zones: cells, ..BuildPlan::default() };
    let replay = replay_commands(&plan);
    let sizes: Vec<usize> = replay
        .commands
        .iter()
        .filter_map(|c| match c {
            Command::Lots(LotCommand::PlaceZoneCells { cells, .. }) => Some(cells.len()),
            _ => None,
        })
        .collect();
    assert_eq!(sizes, vec![MAX_ZONE_CELLS, 5_000 - MAX_ZONE_CELLS]);
    assert!(replay.commands.contains(&Command::WorldEdit(WorldEditCommand::FoundCity {
        name: "G".to_owned(),
        funds: Money(0),
        date: Date::default(),
    })));
    assert!(replay.commands.iter().all(|c| c.check().is_ok()));
}
