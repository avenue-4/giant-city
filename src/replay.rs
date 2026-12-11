//! Builds the content of the founded cities a giant city was converted from again, the first time the giant city
//! opens.
//!
//! The converter writes the giant city as an unfounded tile carrying its build plan in the mod's own record
//! ([`crate::convert::compat::BUILD_PLAN`]). When the game opens such a tile it makes a new city on the tile's terrain,
//! with the tile's trees; the mod then reads the plan and builds it with the game's own tools, inside one bulk
//! bracket so the game defers its model and connection rebuilds until the end:
//!
//! 1. every network is dragged again: each straight run of connected pieces is one drag, a piece joined to none of
//!    its own kind is a drag of one cell; then the drags along the inner seams join the source cities' networks;
//! 2. every lot of a known lot configuration is placed again over the same cells with the same facing;
//! 3. every zoned lot nothing grew on is zoned again over its own cells, and zoned cells no lot holds are zoned as
//!    rectangles a player would drag;
//! 4. the city takes the giant city's name and the latest date of its source cities, is founded, and holds the
//!    merged treasury.
//!
//! A command the game refuses (a lot configuration no plugin provides any more, a piece the terrain no longer
//! takes) is skipped by the game; the rest is built. What no command can express (a network kind the drag tool does
//! not lay, a zone that cannot be painted) is counted as skipped here.

use std::collections::{BTreeMap, BTreeSet};

use avenue_mod_api::{
    CellXZ, Command, Date, Edge, LotCommand, LotConfigId, MAX_ZONE_CELLS, Money, NetworkCommand, NetworkKind,
    WorldEditCommand, ZoneKind,
};

use crate::convert::build_plan::BuildPlan;
use crate::convert::founded::LotBuild;
use crate::convert::seam::{Cell, EdgeMask, NetType};

/// The request number of every lot the replay places.
pub const REPLAY_REQUEST: u32 = 0x6763_0001;

/// The most bytes of a city name the game takes.
const CITY_NAME_BYTES: usize = avenue_mod_api::command::CITY_NAME_BYTES;

/// What the replay could not express as a command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Skipped {
    /// Drags of a network the drag tool does not lay.
    pub networks: usize,
    /// Lots with a facing that names no side.
    pub lots: usize,
    /// Zone areas of a zone that cannot be painted.
    pub zones: usize,
}

/// The commands that build a plan, in the order they run, and what was left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Replay {
    /// `BeginBulk`, the drags, the lot placements, the zone areas, `FoundCity`, `EndBulk`.
    pub commands: Vec<Command>,
    /// Network drags among the commands.
    pub networks: usize,
    /// Lot placements among the commands.
    pub lots: usize,
    /// Zone commands among the commands.
    pub zones: usize,
    /// What could not be expressed.
    pub skipped: Skipped,
}

/// The straight drags that lay `pieces` again. A run of pieces joined side to side (each one connecting towards the
/// next, the next one back) is one drag, east-west or north-south; a piece in no run of its kind is a drag of its
/// own cell. Pieces that share a cell but not a kind are dragged apart, each with its own network type.
pub fn network_drags(pieces: &[(NetType, u16, u16, EdgeMask)]) -> Vec<(NetType, Cell, Cell)> {
    let mut sides: BTreeMap<(NetType, u16, u16), EdgeMask> = BTreeMap::new();
    for &(net, x, z, mask) in pieces {
        let entry = sides.entry((net, x, z)).or_default();
        *entry = EdgeMask::from_bits(entry.bits() | mask.bits());
    }
    let has = |net, x, z, side| sides.get(&(net, x, z)).is_some_and(|m: &EdgeMask| m.contains(side));
    let joins_east =
        |net, x: u16, z| x < u16::MAX && has(net, x, z, EdgeMask::EAST) && has(net, x + 1, z, EdgeMask::WEST);
    let joins_south =
        |net, x, z: u16| z < u16::MAX && has(net, x, z, EdgeMask::SOUTH) && has(net, x, z + 1, EdgeMask::NORTH);
    let mut drags = Vec::new();
    let mut in_a_run = BTreeSet::new();
    for &(net, x, z) in sides.keys() {
        if joins_east(net, x, z) && !(x > 0 && joins_east(net, x - 1, z)) {
            let mut end = x;
            while joins_east(net, end, z) {
                end += 1;
            }
            in_a_run.extend((x..=end).map(|cx| (net, cx, z)));
            drags.push((net, (x, z), (end, z)));
        }
        if joins_south(net, x, z) && !(z > 0 && joins_south(net, x, z - 1)) {
            let mut end = z;
            while joins_south(net, x, end) {
                end += 1;
            }
            in_a_run.extend((z..=end).map(|cz| (net, x, cz)));
            drags.push((net, (x, z), (x, end)));
        }
    }
    drags.extend(sides.keys().filter(|k| !in_a_run.contains(*k)).map(|&(net, x, z)| (net, (x, z), (x, z))));
    drags
}

/// The rectangles that zone `cells` again, the way a player drags zones: from the first cell left (row by row), as
/// far east as the same zone goes, then as far south as the whole row of it goes.
pub fn zone_rects(cells: &[(u16, u16, u8)]) -> Vec<(u8, Cell, Cell)> {
    let mut left: BTreeMap<(u16, u16), u8> = cells.iter().map(|&(x, z, zone)| ((z, x), zone)).collect();
    let mut rects = Vec::new();
    while let Some((&(z, x), &zone)) = left.first_key_value() {
        let same = |left: &BTreeMap<(u16, u16), u8>, cx: u16, cz: u16| left.get(&(cz, cx)) == Some(&zone);
        let mut x2 = x;
        while x2 < u16::MAX && same(&left, x2 + 1, z) {
            x2 += 1;
        }
        let mut z2 = z;
        while z2 < u16::MAX && (x..=x2).all(|cx| same(&left, cx, z2 + 1)) {
            z2 += 1;
        }
        for cz in z..=z2 {
            for cx in x..=x2 {
                left.remove(&(cz, cx));
            }
        }
        rects.push((zone, (x, z), (x2, z2)));
    }
    rects
}

/// The cell the game's lot placement centres a lot of `lot`'s size on so that it covers exactly `lot`'s cells.
fn lot_anchor(lot: &LotBuild) -> Cell {
    (lot.x + lot.width / 2, lot.z + lot.depth / 2)
}

/// The last cell of `lot`, its south-east corner.
fn last_cell(lot: &LotBuild) -> Cell {
    (lot.x + lot.width.saturating_sub(1), lot.z + lot.depth.saturating_sub(1))
}

fn cell((x, z): Cell) -> CellXZ {
    CellXZ { x: i32::from(x), z: i32::from(z) }
}

/// The calendar date of the game's day number `day_number` (a julian day number): day of the month, month
/// (1 = January, as the game reports it) and year.
pub fn date_of(day_number: u32) -> Date {
    if day_number == 0 {
        return Date::default();
    }
    // Richards' algorithm for the Gregorian calendar, in integers.
    let f = i64::from(day_number) + 1401 + (((4 * i64::from(day_number) + 274_277) / 146_097) * 3) / 4 - 38;
    let e = 4 * f + 3;
    let h = 5 * ((e % 1461) / 4) + 2;
    let day = (h % 153) / 5 + 1;
    let month = (h / 153 + 2) % 12 + 1;
    let year = e / 1461 - 4716 + (14 - month) / 12;
    Date {
        day_number,
        day: u8::try_from(day).unwrap_or(1),
        month: u8::try_from(month).unwrap_or(1),
        year: u32::try_from(year).unwrap_or(0),
    }
}

/// `name` as a name the game takes: one line of at most the game's length, the default when nothing is left.
fn city_name(name: &str) -> String {
    let line: String = name.chars().filter(|c| !c.is_control()).collect();
    let mut end = line.len().min(CITY_NAME_BYTES);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    let name = line[..end].trim();
    if name.is_empty() { crate::region::DEFAULT_NAME.to_owned() } else { name.to_owned() }
}

/// The commands that build `plan` (see the module's documentation).
pub fn replay_commands(plan: &BuildPlan) -> Replay {
    let mut out = Replay { commands: vec![Command::WorldEdit(WorldEditCommand::BeginBulk)], ..Replay::default() };
    let drags = network_drags(&plan.networks).into_iter().chain(plan.seam_drags.iter().copied());
    for (net, from, to) in drags {
        match NetworkKind::from_index(net.0).filter(|k| k.is_draggable()) {
            Some(kind) => {
                out.commands.push(Command::Network(NetworkCommand::Drag { kind, from: cell(from), to: cell(to) }));
                out.networks += 1;
            }
            None => out.skipped.networks += 1,
        }
    }
    for lot in plan.lots.iter().filter(|l| l.configuration != 0) {
        match Edge::from_index(usize::from(lot.facing)) {
            Some(facing) => {
                out.commands.push(Command::Lots(LotCommand::PlopLot {
                    request: REPLAY_REQUEST,
                    lot: LotConfigId(lot.configuration),
                    cell: cell(lot_anchor(lot)),
                    facing,
                }));
                out.lots += 1;
            }
            None => out.skipped.lots += 1,
        }
    }
    let lot_cells = |l: &LotBuild| {
        let (x, z, width, depth) = (l.x, l.z, l.width, l.depth);
        (z..z + depth).flat_map(move |cz| (x..x + width).map(move |cx| (cx, cz)))
    };
    let under_lots: BTreeSet<Cell> = plan.lots.iter().flat_map(lot_cells).collect();
    // Each empty zoned lot is zoned alone, over its own cells, so the zone developer finds the lots the source city
    // had; zoned cells no lot holds are zoned as rectangles.
    let empty_lots = plan
        .lots
        .iter()
        .filter(|l| l.configuration == 0 && l.is_zoned())
        .map(|l| (l.zone_type, (l.x, l.z), last_cell(l)));
    let loose: Vec<(u16, u16, u8)> =
        plan.zones.iter().copied().filter(|&(x, z, _)| !under_lots.contains(&(x, z))).collect();
    for (zone, (x1, z1), (x2, z2)) in empty_lots.chain(zone_rects(&loose)) {
        // A fresh city has no zones: unzoned cells need nothing.
        if zone == ZoneKind::None.index() {
            continue;
        }
        let Some(zone) = ZoneKind::from_index(zone).filter(|z| z.is_placeable()) else {
            out.skipped.zones += 1;
            continue;
        };
        let cells: Vec<CellXZ> = (z1..=z2).flat_map(|z| (x1..=x2).map(move |x| cell((x, z)))).collect();
        for part in cells.chunks(MAX_ZONE_CELLS) {
            out.commands.push(Command::Lots(LotCommand::PlaceZoneCells {
                zone,
                cells: part.to_vec(),
                auto_streets: false,
            }));
            out.zones += 1;
        }
    }
    out.commands.push(Command::WorldEdit(WorldEditCommand::FoundCity {
        name: city_name(&plan.name),
        funds: Money(plan.funds.max(0)),
        date: date_of(plan.date),
    }));
    out.commands.push(Command::WorldEdit(WorldEditCommand::EndBulk));
    out
}

#[cfg(test)]
mod tests;
