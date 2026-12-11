//! Re-drag planning for the inner seams of a merged giant city.
//!
//! Two source cities that become neighbours inside the giant city were never connected: a road that ran to the edge
//! of one of them ends there. After the transplant, every pair of cells that straddles an inner seam is classified:
//!
//! * both cells carry the same network type and both pieces point across the seam: the two ends are joined with a
//!   2-cell drag across the seam;
//! * exactly one piece points across the seam: a 1-cell drag rebuilds a clean dead end there;
//! * neither points across (a road that runs alongside the seam, or ends before it): nothing is planned.
//!
//! The actions come out in a fixed order, so the same input always produces the same plan.

use std::collections::{BTreeMap, BTreeSet};

use crate::convert::scan::{BlockPlan, BlockSize, CELLS_PER_REGION_CELL};

/// A city cell of the giant city as `(x, z)`.
pub type Cell = (u16, u16);

/// The kind of a network (road, rail, street, highway, …), as the engine numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NetType(pub u8);

/// The sides of a cell a network piece connects to. `x` grows to the east and `z` to the south.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EdgeMask(u8);

impl EdgeMask {
    /// No side.
    pub const NONE: Self = Self(0);
    /// The north side (towards lower `z`).
    pub const NORTH: Self = Self(1);
    /// The east side (towards higher `x`).
    pub const EAST: Self = Self(2);
    /// The south side (towards higher `z`).
    pub const SOUTH: Self = Self(4);
    /// The west side (towards lower `x`).
    pub const WEST: Self = Self(8);
    /// A piece that connects on every side.
    pub const ALL: Self = Self(15);

    /// The mask from its bits; bits above the four sides are dropped.
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits & Self::ALL.0)
    }

    /// The bits: north 1, east 2, south 4, west 8.
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Whether every side of `other` is set in `self`.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether no side is set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for EdgeMask {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for EdgeMask {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// The cells of the giant city that hold a network piece, per network type, with the sides each piece connects to.
pub type NetworkCells = BTreeMap<(NetType, Cell), EdgeMask>;

/// What the network tool must do at a seam.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SeamAction {
    /// Drag `net_type` from `from` to `to`, two adjacent cells on both sides of the seam.
    CrossSeamDrag {
        /// The network type to drag.
        net_type: NetType,
        /// The cell the drag starts on.
        from: Cell,
        /// The cell the drag ends on.
        to: Cell,
    },
    /// Drag `net_type` over `cell` alone, so the tool rebuilds a clean dead end.
    DeadEndRedrag {
        /// The network type to drag.
        net_type: NetType,
        /// The cell to drag over.
        cell: Cell,
    },
}

/// Which source city owns each region unit of the block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeamLayout {
    block: BlockSize,
    /// One entry per region unit, row by row.
    owner: Vec<Option<u32>>,
}

impl SeamLayout {
    /// The layout of a planned block.
    pub fn from_plan(plan: &BlockPlan) -> Self {
        let rects: Vec<(i32, i32, i32, i32)> = plan
            .tiles
            .iter()
            .map(|t| {
                (t.tile.tile_x - plan.spec.origin_x, t.tile.tile_y - plan.spec.origin_y, t.tile.size_x, t.tile.size_y)
            })
            .collect();
        Self::from_rects(plan.spec.size, &rects)
    }

    /// The layout of cities given as `(x, y, width, height)` in region units relative to the block's corner. Units
    /// covered by no rectangle belong to no city; the parts of a rectangle outside the block are ignored.
    pub fn from_rects(block: BlockSize, rects: &[(i32, i32, i32, i32)]) -> Self {
        let (w, h) = (block.width(), block.height());
        let mut owner = vec![None; (w * h) as usize];
        for (i, &(x, y, rw, rh)) in rects.iter().enumerate() {
            for cy in y.max(0)..y.saturating_add(rh).min(h) {
                for cx in x.max(0)..x.saturating_add(rw).min(w) {
                    owner[(cy * w + cx) as usize] = Some(i as u32);
                }
            }
        }
        Self { block, owner }
    }

    /// The layout of square cities given as `(x, y, size)`; see [`Self::from_rects`].
    pub fn from_squares(block: BlockSize, squares: &[(i32, i32, i32)]) -> Self {
        let rects: Vec<_> = squares.iter().map(|&(x, y, size)| (x, y, size, size)).collect();
        Self::from_rects(block, &rects)
    }

    /// A block split into equal square cities of `size` region units, starting at its top-left corner; the last
    /// row and column are cut short when `size` does not divide the block.
    pub fn uniform(block: BlockSize, size: i32) -> Self {
        let step = size.max(1) as usize;
        let mut squares = Vec::new();
        for y in (0..block.height()).step_by(step) {
            for x in (0..block.width()).step_by(step) {
                squares.push((x, y, size));
            }
        }
        Self::from_squares(block, &squares)
    }

    /// The block the layout covers.
    pub const fn block(&self) -> BlockSize {
        self.block
    }

    /// City cells of the block along x and along z.
    pub const fn cells(&self) -> (usize, usize) {
        self.block.cells()
    }

    fn owner_at(&self, rx: i32, rz: i32) -> Option<u32> {
        self.owner[(rz * self.block.width() + rx) as usize]
    }

    /// Every pair of adjacent cells that lie in two different source cities, `(first, second)` with `first` on the
    /// lower-x (or lower-z) side, sorted.
    pub fn internal_pairs(&self) -> Vec<(Cell, Cell)> {
        let span = CELLS_PER_REGION_CELL;
        let (w, h) = (self.block.width(), self.block.height());
        let differ = |a: Option<u32>, b: Option<u32>| matches!((a, b), (Some(a), Some(b)) if a != b);
        let mut pairs = Vec::new();
        // Vertical seams: between unit columns `b - 1` and `b`, along every unit row `r`.
        for b in 1..w {
            for r in (0..h).filter(|&r| differ(self.owner_at(b - 1, r), self.owner_at(b, r))) {
                let edge = (b * span) as u16;
                pairs.extend((0..span).map(|k| ((edge - 1, (r * span + k) as u16), (edge, (r * span + k) as u16))));
            }
        }
        // Horizontal seams: between unit rows `b - 1` and `b`, along every unit column `r`.
        for b in 1..h {
            for r in (0..w).filter(|&r| differ(self.owner_at(r, b - 1), self.owner_at(r, b))) {
                let edge = (b * span) as u16;
                pairs.extend((0..span).map(|k| (((r * span + k) as u16, edge - 1), ((r * span + k) as u16, edge))));
            }
        }
        pairs.sort_unstable();
        pairs
    }
}

/// Classifies every inner seam cell pair against the network cells and returns the actions, sorted and without
/// duplicates.
pub fn plan_seam_actions(layout: &SeamLayout, cells: &NetworkCells) -> Vec<SeamAction> {
    let mut at: BTreeMap<Cell, Vec<(NetType, EdgeMask)>> = BTreeMap::new();
    for (&(net, cell), &mask) in cells {
        at.entry(cell).or_default().push((net, mask));
    }
    let empty: Vec<(NetType, EdgeMask)> = Vec::new();
    let mut actions = BTreeSet::new();
    for (a, b) in layout.internal_pairs() {
        // `a` is the west (or north) cell, so it reaches across through its east (or south) side.
        let (out_of_a, out_of_b) =
            if a.1 == b.1 { (EdgeMask::EAST, EdgeMask::WEST) } else { (EdgeMask::SOUTH, EdgeMask::NORTH) };
        let on_a = at.get(&a).unwrap_or(&empty);
        let on_b = at.get(&b).unwrap_or(&empty);
        let nets: BTreeSet<NetType> = on_a.iter().chain(on_b).map(|&(net, _)| net).collect();
        let mask_of = |on: &[(NetType, EdgeMask)], net| {
            on.iter().find(|&&(n, _)| n == net).map_or(EdgeMask::NONE, |&(_, mask)| mask)
        };
        for net_type in nets {
            let a_points = mask_of(on_a, net_type).contains(out_of_a);
            let b_points = mask_of(on_b, net_type).contains(out_of_b);
            match (a_points, b_points) {
                (true, true) => {
                    actions.insert(SeamAction::CrossSeamDrag { net_type, from: a, to: b });
                }
                (true, false) => {
                    actions.insert(SeamAction::DeadEndRedrag { net_type, cell: a });
                }
                (false, true) => {
                    actions.insert(SeamAction::DeadEndRedrag { net_type, cell: b });
                }
                (false, false) => {}
            }
        }
    }
    actions.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROAD: NetType = NetType(1);
    const RAIL: NetType = NetType(2);

    /// Pieces that connect on every side.
    fn cells(list: &[(NetType, Cell)]) -> NetworkCells {
        list.iter().map(|&(net, cell)| ((net, cell), EdgeMask::ALL)).collect()
    }

    fn masked(list: &[(NetType, Cell, EdgeMask)]) -> NetworkCells {
        list.iter().map(|&(net, cell, mask)| ((net, cell), mask)).collect()
    }

    const NS: EdgeMask = EdgeMask::from_bits(1 | 4);
    const EW: EdgeMask = EdgeMask::from_bits(2 | 8);

    #[test]
    fn two_by_two_has_two_inner_seams() {
        let pairs = SeamLayout::uniform(BlockSize::CLASSIC, 4).internal_pairs();
        assert_eq!(pairs.len(), 2 * 512);
        assert!(
            pairs
                .iter()
                .all(|&((ax, az), (bx, bz))| (ax == 255 && bx == 256 && az == bz)
                    || (az == 255 && bz == 256 && ax == bx))
        );
    }

    #[test]
    fn four_by_four_has_three_inner_seams_each_way() {
        let pairs = SeamLayout::uniform(BlockSize::CLASSIC, 2).internal_pairs();
        assert_eq!(pairs.len(), 6 * 512);
        let xs: BTreeSet<u16> = pairs.iter().filter(|p| p.0.1 == p.1.1).map(|p| p.1.0).collect();
        assert_eq!(xs.into_iter().collect::<Vec<_>>(), vec![128, 256, 384]);
    }

    #[test]
    fn a_single_city_has_no_inner_seam() {
        assert!(SeamLayout::uniform(BlockSize::CLASSIC, 8).internal_pairs().is_empty());
    }

    #[test]
    fn mixed_sizes_only_seam_where_two_cities_meet() {
        // One large city on the left half and four mediums on the right half.
        let layout =
            SeamLayout::from_squares(BlockSize::CLASSIC, &[(0, 0, 4), (4, 0, 2), (6, 0, 2), (4, 2, 2), (6, 2, 2)]);
        let pairs = layout.internal_pairs();
        // The seam at x = 256 only exists for the top 256 rows.
        assert!(pairs.contains(&((255, 0), (256, 0))));
        assert!(!pairs.contains(&((255, 300), (256, 300))));
    }

    #[test]
    fn road_crossing_the_seam_is_one_two_cell_drag() {
        let actions = plan_seam_actions(
            &SeamLayout::uniform(BlockSize::CLASSIC, 4),
            &cells(&[(ROAD, (255, 10)), (ROAD, (256, 10))]),
        );
        assert_eq!(actions, vec![SeamAction::CrossSeamDrag { net_type: ROAD, from: (255, 10), to: (256, 10) }]);
    }

    #[test]
    fn road_reaching_the_seam_from_one_side_is_a_dead_end() {
        let layout = SeamLayout::uniform(BlockSize::CLASSIC, 4);
        let west = plan_seam_actions(&layout, &cells(&[(ROAD, (255, 10))]));
        assert_eq!(west, vec![SeamAction::DeadEndRedrag { net_type: ROAD, cell: (255, 10) }]);
        let east = plan_seam_actions(&layout, &cells(&[(ROAD, (256, 10))]));
        assert_eq!(east, vec![SeamAction::DeadEndRedrag { net_type: ROAD, cell: (256, 10) }]);
    }

    #[test]
    fn different_types_on_both_sides_are_two_dead_ends() {
        let actions = plan_seam_actions(
            &SeamLayout::uniform(BlockSize::CLASSIC, 4),
            &cells(&[(ROAD, (255, 10)), (RAIL, (256, 10))]),
        );
        assert_eq!(
            actions,
            vec![
                SeamAction::DeadEndRedrag { net_type: ROAD, cell: (255, 10) },
                SeamAction::DeadEndRedrag { net_type: RAIL, cell: (256, 10) },
            ]
        );
    }

    #[test]
    fn z_seam_crosses_with_from_on_the_low_side() {
        let actions = plan_seam_actions(
            &SeamLayout::uniform(BlockSize::CLASSIC, 4),
            &cells(&[(RAIL, (7, 255)), (RAIL, (7, 256))]),
        );
        assert_eq!(actions, vec![SeamAction::CrossSeamDrag { net_type: RAIL, from: (7, 255), to: (7, 256) }]);
    }

    #[test]
    fn outer_border_and_interior_cells_produce_nothing() {
        let layout = SeamLayout::uniform(BlockSize::CLASSIC, 4);
        let c = cells(&[(ROAD, (0, 0)), (ROAD, (511, 100)), (ROAD, (100, 511)), (ROAD, (100, 100)), (ROAD, (254, 10))]);
        assert!(plan_seam_actions(&layout, &c).is_empty());
    }

    #[test]
    fn four_by_four_seams_all_work() {
        let layout = SeamLayout::uniform(BlockSize::CLASSIC, 2);
        let c = cells(&[
            (ROAD, (127, 5)),
            (ROAD, (128, 5)),
            (ROAD, (255, 9)),
            (ROAD, (256, 9)),
            (ROAD, (383, 9)),
            (ROAD, (384, 9)),
            (ROAD, (50, 383)),
            (ROAD, (50, 384)),
            (ROAD, (60, 127)),
        ]);
        let actions = plan_seam_actions(&layout, &c);
        let crosses = actions.iter().filter(|a| matches!(a, SeamAction::CrossSeamDrag { .. })).count();
        assert_eq!(crosses, 4);
        assert_eq!(actions.len(), 5);
        assert!(actions.contains(&SeamAction::DeadEndRedrag { net_type: ROAD, cell: (60, 127) }));
    }

    #[test]
    fn corner_cell_is_a_single_dead_end() {
        // (255, 255) touches an x seam and a z seam; the dead end is planned once.
        let actions = plan_seam_actions(&SeamLayout::uniform(BlockSize::CLASSIC, 4), &cells(&[(ROAD, (255, 255))]));
        assert_eq!(actions, vec![SeamAction::DeadEndRedrag { net_type: ROAD, cell: (255, 255) }]);
    }

    #[test]
    fn order_is_sorted_and_repeatable() {
        let layout = SeamLayout::uniform(BlockSize::CLASSIC, 4);
        let c = cells(&[(ROAD, (256, 40)), (ROAD, (255, 40)), (RAIL, (255, 3)), (ROAD, (9, 256)), (ROAD, (9, 255))]);
        let a = plan_seam_actions(&layout, &c);
        let mut sorted = a.clone();
        sorted.sort();
        assert_eq!(a, sorted);
        assert_eq!(a, plan_seam_actions(&layout, &c));
        assert_eq!(a.len(), 3);
    }

    #[test]
    fn parallel_roads_along_both_sides_of_a_seam_are_not_laddered() {
        let list: Vec<_> = (0..255u16).flat_map(|z| [(ROAD, (255, z), NS), (ROAD, (256, z), NS)]).collect();
        // Stops before the z seam at 255|256, so only the vertical seam is exercised.
        assert!(plan_seam_actions(&SeamLayout::uniform(BlockSize::CLASSIC, 4), &masked(&list)).is_empty());
    }

    #[test]
    fn road_pointing_out_on_one_side_is_one_dead_end() {
        let layout = SeamLayout::uniform(BlockSize::CLASSIC, 4);
        let c = masked(&[(ROAD, (255, 10), EW), (ROAD, (256, 10), NS)]);
        assert_eq!(plan_seam_actions(&layout, &c), vec![SeamAction::DeadEndRedrag { net_type: ROAD, cell: (255, 10) }]);
        let c = masked(&[(ROAD, (255, 10), NS), (ROAD, (256, 10), EW)]);
        assert_eq!(plan_seam_actions(&layout, &c), vec![SeamAction::DeadEndRedrag { net_type: ROAD, cell: (256, 10) }]);
    }

    #[test]
    fn road_ending_before_the_seam_without_outward_bit_plans_nothing() {
        // A road that runs east along row 10 and stops at column 255 without a bit pointing east.
        let c = masked(&[(ROAD, (254, 10), EW), (ROAD, (255, 10), EdgeMask::WEST)]);
        assert!(plan_seam_actions(&SeamLayout::uniform(BlockSize::CLASSIC, 4), &c).is_empty());
    }

    #[test]
    fn outward_on_both_sides_is_one_cross_drag() {
        let layout = SeamLayout::uniform(BlockSize::CLASSIC, 4);
        let c = masked(&[(ROAD, (255, 10), EdgeMask::WEST | EdgeMask::EAST), (ROAD, (256, 10), EW)]);
        assert_eq!(
            plan_seam_actions(&layout, &c),
            vec![SeamAction::CrossSeamDrag { net_type: ROAD, from: (255, 10), to: (256, 10) }]
        );
        // Across a z seam the pieces connect through south and north.
        let c = masked(&[(RAIL, (7, 255), NS), (RAIL, (7, 256), NS)]);
        assert_eq!(
            plan_seam_actions(&layout, &c),
            vec![SeamAction::CrossSeamDrag { net_type: RAIL, from: (7, 255), to: (7, 256) }]
        );
    }

    #[test]
    fn edge_masks_combine_and_drop_unknown_bits() {
        let m = EdgeMask::NORTH | EdgeMask::WEST;
        assert!(m.contains(EdgeMask::NORTH) && m.contains(EdgeMask::WEST) && !m.contains(EdgeMask::EAST));
        assert_eq!(EdgeMask::from_bits(0xff), EdgeMask::ALL);
        assert!(EdgeMask::NONE.is_empty() && !m.is_empty());
    }
}
