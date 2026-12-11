//! Stage 6: invariants a converted giant city must satisfy.
//!
//! [`verify_giant_city`] looks at a [`GiantCitySnapshot`], the lots, grids and connections read back from the
//! converted city, and reports every violation it finds rather than stopping at the first.
//!
//! The snapshot [`convert`](crate::convert::driver::convert) builds is a model of the inputs. What the engine really holds
//! after reloading the written city comes from a [`CityReloader`], and [`diff_snapshots`] lists where the two differ.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use crate::convert::driver::TransplantPlan;
use crate::convert::flora::FloraSummary;
use crate::convert::seam::{Cell, EdgeMask, NetType, NetworkCells, SeamAction, SeamLayout, plan_seam_actions};
use crate::convert::state::MergedCityState;
use crate::convert::stitch::StitchedTerrain;

/// A lot's rectangle, in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LotRect {
    /// The lot's id.
    pub id: u32,
    /// The lot's first cell, along x.
    pub x: u16,
    /// The lot's first cell, along z.
    pub z: u16,
    /// The lot's extent in cells, along x.
    pub width: u16,
    /// The lot's extent in cells, along z.
    pub depth: u16,
}

impl LotRect {
    /// Whether the lot is not empty and lies inside a city of `(width, depth)` cells.
    fn in_bounds(&self, (width, depth): (usize, usize)) -> bool {
        self.width > 0
            && self.depth > 0
            && usize::from(self.x) + usize::from(self.width) <= width
            && usize::from(self.z) + usize::from(self.depth) <= depth
    }

    fn cells(&self) -> impl Iterator<Item = (usize, usize)> + use<> {
        let (x, z, w, d) = (self.x as usize, self.z as usize, self.width as usize, self.depth as usize);
        (z..z + d).flat_map(move |cz| (x..x + w).map(move |cx| (cx, cz)))
    }

    fn contains(&self, x: usize, z: usize) -> bool {
        (usize::from(self.x)..usize::from(self.x) + usize::from(self.width)).contains(&x)
            && (usize::from(self.z)..usize::from(self.z) + usize::from(self.depth)).contains(&z)
    }
}

/// What the converted city looks like.
#[derive(Clone, Debug)]
pub struct GiantCitySnapshot {
    /// Where the inner seams lie; also the size of the city ([`SeamLayout::cells`]).
    pub layout: SeamLayout,
    /// Every lot of the city.
    pub lots: Vec<LotRect>,
    /// The lot each cell references, row by row (`z * width + x`).
    pub lot_grid: Vec<Option<u32>>,
    /// The zone type of each cell, row by row; 0 is unzoned.
    pub zone_grid: Vec<u8>,
    /// The per-type zone cell counts the zone manager reports.
    pub zone_counts: BTreeMap<u8, u32>,
    /// Cells that hold a network piece.
    pub network_cells: NetworkCells,
    /// Connections across inner seams, as `(type, first cell, second cell)`, in either order.
    pub seam_links: BTreeSet<(NetType, Cell, Cell)>,
    /// Cells where the city connects to a neighbouring city.
    pub neighbor_connections: Vec<Cell>,
    /// The terrain, when the snapshot knows it.
    pub terrain: Option<TerrainSummary>,
    /// The city-wide state, when the snapshot knows it.
    pub state: Option<MergedCityState>,
    /// The trees the flora simulator plants when the city is founded, when the snapshot knows them.
    pub flora: Option<FloraSummary>,
}

/// A compact description of the terrain of a city: its height range and a fingerprint of every vertex.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TerrainSummary {
    /// The lowest altitude of the terrain, in metres.
    pub min_height: f32,
    /// The highest altitude of the terrain, in metres.
    pub max_height: f32,
    /// A hash of every altitude, vertex flag and water value, so any change in the terrain changes it.
    pub fingerprint: u64,
}

impl TerrainSummary {
    /// Summarises stitched terrain.
    pub fn of(t: &StitchedTerrain) -> Self {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut feed = |bytes: &[u8]| {
            for &b in bytes {
                hash = (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        t.altitudes.iter().for_each(|a| feed(&a.to_le_bytes()));
        t.flags.iter().for_each(|f| feed(&f.to_le_bytes()));
        t.water.iter().flatten().for_each(|w| feed(&w.to_le_bytes()));
        Self { min_height: t.min_height, max_height: t.max_height, fingerprint: hash }
    }
}

impl GiantCitySnapshot {
    /// An empty giant city of the layout's size: no lots, no zones, no networks.
    pub fn empty(layout: SeamLayout) -> Self {
        let area = layout.cells().0 * layout.cells().1;
        Self {
            layout,
            lots: Vec::new(),
            lot_grid: vec![None; area],
            zone_grid: vec![0; area],
            zone_counts: BTreeMap::new(),
            network_cells: NetworkCells::new(),
            seam_links: BTreeSet::new(),
            neighbor_connections: Vec::new(),
            terrain: None,
            state: None,
            flora: None,
        }
    }

    /// City cells along x and along z.
    pub const fn cells(&self) -> (usize, usize) {
        self.layout.cells()
    }

    /// Cells in the city.
    pub const fn area(&self) -> usize {
        self.layout.cells().0 * self.layout.cells().1
    }
}

/// One broken invariant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvariantViolation {
    /// A lot is not inside the city.
    LotOutOfBounds {
        /// The lot's id.
        lot: u32,
        /// The lot's first cell, along x.
        x: u16,
        /// The lot's first cell, along z.
        z: u16,
        /// The lot's extent in cells, along x.
        width: u16,
        /// The lot's extent in cells, along z.
        depth: u16,
    },
    /// Several lots share one id.
    DuplicateLotId {
        /// The shared id.
        lot: u32,
    },
    /// The lot grid does not hold one entry per cell.
    LotGridSize {
        /// The number of cells of the city.
        expected: usize,
        /// The number of entries in the grid.
        actual: usize,
    },
    /// A cell of a lot does not reference that lot in the lot grid.
    LotGridMismatch {
        /// The lot's id.
        lot: u32,
        /// The cell, along x.
        x: usize,
        /// The cell, along z.
        z: usize,
        /// The lot the grid references there, if any.
        found: Option<u32>,
    },
    /// The lot grid references a lot at a cell the lot does not cover.
    LotGridStray {
        /// The referenced lot's id.
        lot: u32,
        /// The cell, along x.
        x: usize,
        /// The cell, along z.
        z: usize,
    },
    /// Two lots cover the same cell.
    LotOverlap {
        /// One lot's id.
        first: u32,
        /// The other lot's id.
        second: u32,
    },
    /// The zone grid does not hold one entry per cell.
    ZoneGridSize {
        /// The number of cells of the city.
        expected: usize,
        /// The number of entries in the grid.
        actual: usize,
    },
    /// The zone manager's cell count for a zone type disagrees with the zone grid.
    ZoneCountMismatch {
        /// The zone type.
        zone: u8,
        /// The count the zone manager holds.
        reported: u32,
        /// The count of cells in the grid.
        actual: u32,
    },
    /// A network reaches both sides of a seam but is not connected across it.
    UnmatchedSeamEdge {
        /// The network type.
        net_type: NetType,
        /// The cell on one side of the seam.
        from: Cell,
        /// The cell on the other side.
        to: Cell,
    },
    /// A network is linked across a seam though no piece of it points across.
    SpuriousSeamLink {
        /// The network type.
        net_type: NetType,
        /// The cell on one side of the seam.
        from: Cell,
        /// The cell on the other side.
        to: Cell,
    },
    /// A neighbour connection lies off the city's outer border.
    InnerNeighborConnection {
        /// The connection's cell, along x.
        x: u16,
        /// The connection's cell, along z.
        z: u16,
    },
    /// A terrain array holds a value that is not finite.
    TerrainNotFinite {
        /// Which array of the terrain.
        what: &'static str,
        /// Index of the first such value.
        index: usize,
    },
    /// The terrain's lowest height is above its highest.
    TerrainRangeInverted,
    /// Several cities lock a seam vertex at different altitudes.
    LockedSeamConflict {
        /// The vertex, along x.
        x: usize,
        /// The vertex, along z.
        z: usize,
    },
    /// A terrain array does not hold one value per vertex.
    TerrainSize {
        /// Which array of the terrain.
        what: &'static str,
        /// The number of vertices.
        expected: usize,
        /// The number of values in the array.
        actual: usize,
    },
}

impl fmt::Display for InvariantViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LotOutOfBounds { lot, x, z, width, depth } => {
                write!(f, "lot {lot} at ({x}, {z}) sized {width}x{depth} is not inside the city")
            }
            Self::DuplicateLotId { lot } => write!(f, "lot id {lot} is used by more than one lot"),
            Self::LotGridSize { expected, actual } => write!(f, "the lot grid has {actual} cells, expected {expected}"),
            Self::LotGridMismatch { lot, x, z, found } => {
                write!(f, "cell ({x}, {z}) of lot {lot} references {found:?} in the lot grid")
            }
            Self::LotGridStray { lot, x, z } => {
                write!(f, "cell ({x}, {z}) references lot {lot} in the lot grid, but that lot does not cover it")
            }
            Self::LotOverlap { first, second } => write!(f, "lots {first} and {second} overlap"),
            Self::ZoneGridSize { expected, actual } => {
                write!(f, "the zone grid has {actual} cells, expected {expected}")
            }
            Self::ZoneCountMismatch { zone, reported, actual } => {
                write!(f, "zone type {zone}: the manager counts {reported} cells, the grid has {actual}")
            }
            Self::UnmatchedSeamEdge { net_type, from, to } => write!(
                f,
                "network {net_type:?} reaches both sides of the seam at {from:?} / {to:?} but is not connected"
            ),
            Self::SpuriousSeamLink { net_type, from, to } => write!(
                f,
                "network {net_type:?} is linked across the seam at {from:?} / {to:?}, but no piece of it points across"
            ),
            Self::InnerNeighborConnection { x, z } => {
                write!(f, "neighbor connection at ({x}, {z}) is not on the outer border")
            }
            Self::TerrainNotFinite { what, index } => {
                write!(f, "the {what} of the terrain has a value that is not finite, the first at index {index}")
            }
            Self::TerrainRangeInverted => f.write_str("the height range of the terrain is inverted"),
            Self::LockedSeamConflict { x, z } => {
                write!(f, "seam vertex ({x}, {z}) is locked by several cities that disagree about its altitude")
            }
            Self::TerrainSize { what, expected, actual } => {
                write!(f, "the terrain {what} have {actual} values for {expected} vertices")
            }
        }
    }
}

impl std::error::Error for InvariantViolation {}

fn check_lots(s: &GiantCitySnapshot, out: &mut Vec<InvariantViolation>) {
    let (width, _) = s.cells();
    let mut ids = BTreeSet::new();
    let mut duplicated = BTreeSet::new();
    let mut owner: Vec<Option<u32>> = vec![None; s.area()];
    let mut overlaps = BTreeSet::new();
    let mut by_id: BTreeMap<u32, &LotRect> = BTreeMap::new();
    for lot in &s.lots {
        if !ids.insert(lot.id) && duplicated.insert(lot.id) {
            out.push(InvariantViolation::DuplicateLotId { lot: lot.id });
        }
        if !lot.in_bounds(s.cells()) {
            out.push(InvariantViolation::LotOutOfBounds {
                lot: lot.id,
                x: lot.x,
                z: lot.z,
                width: lot.width,
                depth: lot.depth,
            });
            continue;
        }
        by_id.entry(lot.id).or_insert(lot);
        for (x, z) in lot.cells() {
            match &mut owner[z * width + x] {
                slot @ None => *slot = Some(lot.id),
                Some(other) if *other != lot.id => {
                    overlaps.insert((lot.id.min(*other), lot.id.max(*other)));
                }
                Some(_) => {}
            }
        }
    }
    out.extend(overlaps.into_iter().map(|(first, second)| InvariantViolation::LotOverlap { first, second }));

    if s.lot_grid.len() != s.area() {
        out.push(InvariantViolation::LotGridSize { expected: s.area(), actual: s.lot_grid.len() });
        return;
    }
    for lot in by_id.values() {
        for (x, z) in lot.cells() {
            let found = s.lot_grid[z * width + x];
            if found != Some(lot.id) {
                out.push(InvariantViolation::LotGridMismatch { lot: lot.id, x, z, found });
            }
        }
    }
    for (i, cell) in s.lot_grid.iter().enumerate() {
        let Some(id) = *cell else { continue };
        let (x, z) = (i % width, i / width);
        if !by_id.get(&id).is_some_and(|l| l.contains(x, z)) {
            out.push(InvariantViolation::LotGridStray { lot: id, x, z });
        }
    }
}

fn check_zones(s: &GiantCitySnapshot, out: &mut Vec<InvariantViolation>) {
    if s.zone_grid.len() != s.area() {
        out.push(InvariantViolation::ZoneGridSize { expected: s.area(), actual: s.zone_grid.len() });
        return;
    }
    let mut actual: BTreeMap<u8, u32> = BTreeMap::new();
    for &z in s.zone_grid.iter().filter(|&&z| z != 0) {
        *actual.entry(z).or_default() += 1;
    }
    let zones: BTreeSet<u8> = actual.keys().chain(s.zone_counts.keys()).copied().filter(|&z| z != 0).collect();
    for zone in zones {
        let reported = s.zone_counts.get(&zone).copied().unwrap_or(0);
        let found = actual.get(&zone).copied().unwrap_or(0);
        if reported != found {
            out.push(InvariantViolation::ZoneCountMismatch { zone, reported, actual: found });
        }
    }
}

fn check_seams(s: &GiantCitySnapshot, out: &mut Vec<InvariantViolation>) {
    let mut planned = BTreeSet::new();
    for action in plan_seam_actions(&s.layout, &s.network_cells) {
        if let SeamAction::CrossSeamDrag { net_type, from, to } = action {
            planned.insert((net_type, from, to));
            if !s.seam_links.contains(&(net_type, from, to)) && !s.seam_links.contains(&(net_type, to, from)) {
                out.push(InvariantViolation::UnmatchedSeamEdge { net_type, from, to });
            }
        }
    }
    for &(net_type, from, to) in &s.seam_links {
        if !planned.contains(&(net_type, from, to)) && !planned.contains(&(net_type, to, from)) {
            out.push(InvariantViolation::SpuriousSeamLink { net_type, from, to });
        }
    }
}

/// Checks the stitched terrain: every grid holds one value per vertex, every value is finite, the height range is
/// not inverted, and no seam vertex is locked by several cities that disagree about it. Returns all violations
/// found.
pub fn check_terrain(t: &StitchedTerrain) -> Result<(), Vec<InvariantViolation>> {
    let mut out = Vec::new();
    let expected = t.vertices_x * t.vertices_z;
    for (what, actual) in [("altitudes", t.altitudes.len()), ("flags", t.flags.len()), ("water", t.water.len())] {
        if actual != expected && !(what == "water" && actual == 0) {
            out.push(InvariantViolation::TerrainSize { what, expected, actual });
        }
    }
    if let Some(index) = t.altitudes.iter().position(|a| !a.is_finite()) {
        out.push(InvariantViolation::TerrainNotFinite { what: "altitudes", index });
    }
    if let Some(index) = t.water.iter().flatten().position(|w| !w.is_finite()) {
        out.push(InvariantViolation::TerrainNotFinite { what: "water", index });
    }
    if !t.min_height.is_finite() || !t.max_height.is_finite() {
        out.push(InvariantViolation::TerrainNotFinite { what: "height range", index: 0 });
    } else if t.min_height > t.max_height {
        out.push(InvariantViolation::TerrainRangeInverted);
    }
    out.extend(
        t.conflicts.iter().filter(|c| c.both_locked).map(|c| InvariantViolation::LockedSeamConflict { x: c.x, z: c.z }),
    );
    if out.is_empty() { Ok(()) } else { Err(out) }
}

fn check_neighbors(s: &GiantCitySnapshot, out: &mut Vec<InvariantViolation>) {
    let (width, depth) = s.cells();
    let (last_x, last_z) = (width - 1, depth - 1);
    for &(x, z) in &s.neighbor_connections {
        let (x_at, z_at) = (usize::from(x), usize::from(z));
        let border = x_at == 0 || z_at == 0 || x_at == last_x || z_at == last_z;
        if !border || x_at > last_x || z_at > last_z {
            out.push(InvariantViolation::InnerNeighborConnection { x, z });
        }
    }
}

/// Checks every Stage 6 invariant. Returns all violations found.
pub fn verify_giant_city(s: &GiantCitySnapshot) -> Result<(), Vec<InvariantViolation>> {
    let mut out = Vec::new();
    check_lots(s, &mut out);
    check_zones(s, &mut out);
    check_seams(s, &mut out);
    check_neighbors(s, &mut out);
    if out.is_empty() { Ok(()) } else { Err(out) }
}

/// Why a converted city could not be read back.
#[derive(Debug)]
pub enum ReloadError {
    /// The engine could not load the city; the text says why.
    Failed(String),
    /// The city's files could not be read.
    Io(std::io::Error),
}

impl fmt::Display for ReloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(inner) => write!(f, "the city could not be reloaded: {inner}"),
            Self::Io(inner) => write!(f, "I/O error: {inner}"),
        }
    }
}

impl std::error::Error for ReloadError {}

impl From<std::io::Error> for ReloadError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Loads a converted city in the engine and reports what it holds, independently of what the converter planned.
pub trait CityReloader {
    /// Opens the giant city at `tile` of `fs`, applies the transplant and the seam actions, and reads the result
    /// back.
    fn snapshot(
        &self,
        fs: &dyn crate::convert::fs::RegionFs,
        tile: &Path,
        transplant: &TransplantPlan,
        seams: &[SeamAction],
    ) -> Result<GiantCitySnapshot, ReloadError>;
}

/// Which side of a comparison holds something the other lacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    /// Expected, but the reloaded city lacks it.
    Missing,
    /// Present in the reloaded city, but not expected.
    Unexpected,
}

/// One way the reloaded city differs from the expected one.
#[derive(Clone, Debug, PartialEq)]
pub enum Difference {
    /// A lot rectangle (matched by position and size, never by id) that is missing or unexpected.
    Lot {
        /// The lot's first cell, along x.
        x: u16,
        /// The lot's first cell, along z.
        z: u16,
        /// The lot's extent in cells, along x.
        width: u16,
        /// The lot's extent in cells, along z.
        depth: u16,
        /// Which side has the lot.
        presence: Presence,
    },
    /// A zoned cell whose zone type differs (0 is unzoned).
    Zone {
        /// The cell, along x.
        x: u16,
        /// The cell, along z.
        z: u16,
        /// The zone type expected.
        expected: u8,
        /// The zone type found.
        actual: u8,
    },
    /// A network piece that is missing, unexpected, or connects on different sides.
    NetCell {
        /// The network type.
        net_type: NetType,
        /// The cell.
        cell: Cell,
        /// The sides expected; `None` for no piece.
        expected: Option<EdgeMask>,
        /// The sides found; `None` for no piece.
        actual: Option<EdgeMask>,
    },
    /// A connection across a seam that is missing or unexpected.
    SeamLink {
        /// The network type.
        net_type: NetType,
        /// The cell on one side of the seam.
        from: Cell,
        /// The cell on the other side.
        to: Cell,
        /// Which side has the connection.
        presence: Presence,
    },
    /// The terrain differs, or one side has no terrain to compare.
    Terrain {
        /// The terrain expected, if any.
        expected: Option<TerrainSummary>,
        /// The terrain found, if any.
        actual: Option<TerrainSummary>,
    },
    /// The trees differ (their count, places or data), or one side has no trees to compare.
    Flora {
        /// The trees expected, if any.
        expected: Option<FloraSummary>,
        /// The trees found, if any.
        actual: Option<FloraSummary>,
    },
    /// A field of the city-wide state differs.
    State {
        /// The name of the field.
        field: &'static str,
    },
    /// A neighbour connection that is missing or unexpected.
    Neighbor {
        /// The connection's cell.
        cell: Cell,
        /// Which side has the connection.
        presence: Presence,
    },
    /// The cities have different sizes, in cells along x and z.
    Dimensions {
        /// The size expected.
        expected: (usize, usize),
        /// The size found.
        actual: (usize, usize),
    },
}

fn diff_sets<T: Ord + Clone>(expected: &BTreeSet<T>, actual: &BTreeSet<T>, mut push: impl FnMut(T, Presence)) {
    expected.difference(actual).for_each(|t| push(t.clone(), Presence::Missing));
    actual.difference(expected).for_each(|t| push(t.clone(), Presence::Unexpected));
}

/// Lists every difference between the `expected` city and the `actual` one read back from the engine.
///
/// Lots are matched by `(x, z, width, depth)`, because the engine hands out its own ids; two lots of the same
/// rectangle count as two. Everything else is compared as sorted sets, so the order of the lists never matters.
pub fn diff_snapshots(expected: &GiantCitySnapshot, actual: &GiantCitySnapshot) -> Vec<Difference> {
    let mut out = Vec::new();
    if expected.cells() != actual.cells() {
        out.push(Difference::Dimensions { expected: expected.cells(), actual: actual.cells() });
    }
    let width = expected.cells().0;

    let count = |s: &GiantCitySnapshot| {
        let mut m: BTreeMap<(u16, u16, u16, u16), usize> = BTreeMap::new();
        for l in &s.lots {
            *m.entry((l.x, l.z, l.width, l.depth)).or_default() += 1;
        }
        m
    };
    let (want, have) = (count(expected), count(actual));
    for key in want.keys().chain(have.keys()).collect::<BTreeSet<_>>() {
        let (w, h) = (want.get(key).copied().unwrap_or(0), have.get(key).copied().unwrap_or(0));
        let (x, z, width, depth) = *key;
        for _ in h..w {
            out.push(Difference::Lot { x, z, width, depth, presence: Presence::Missing });
        }
        for _ in w..h {
            out.push(Difference::Lot { x, z, width, depth, presence: Presence::Unexpected });
        }
    }

    for i in 0..expected.zone_grid.len().max(actual.zone_grid.len()) {
        let at = |g: &[u8]| g.get(i).copied().unwrap_or(0);
        let (e, a) = (at(&expected.zone_grid), at(&actual.zone_grid));
        if e != a {
            out.push(Difference::Zone { x: (i % width) as u16, z: (i / width) as u16, expected: e, actual: a });
        }
    }

    let keys: BTreeSet<_> = expected.network_cells.keys().chain(actual.network_cells.keys()).collect();
    for &(net_type, cell) in keys {
        let (e, a) = (
            expected.network_cells.get(&(net_type, cell)).copied(),
            actual.network_cells.get(&(net_type, cell)).copied(),
        );
        if e != a {
            out.push(Difference::NetCell { net_type, cell, expected: e, actual: a });
        }
    }

    // A link is the same link whichever end is named first.
    let links = |s: &GiantCitySnapshot| -> BTreeSet<(NetType, Cell, Cell)> {
        s.seam_links.iter().map(|&(n, a, b)| (n, a.min(b), a.max(b))).collect()
    };
    diff_sets(&links(expected), &links(actual), |(net_type, from, to), presence| {
        out.push(Difference::SeamLink { net_type, from, to, presence });
    });

    if expected.terrain != actual.terrain {
        out.push(Difference::Terrain { expected: expected.terrain, actual: actual.terrain });
    }
    if expected.flora != actual.flora {
        out.push(Difference::Flora { expected: expected.flora, actual: actual.flora });
    }

    match (&expected.state, &actual.state) {
        (None, None) => {}
        (Some(e), Some(a)) => {
            let fields: [(&'static str, bool); 8] = [
                ("treasury", e.treasury != a.treasury),
                ("date", e.date != a.date),
                ("birth_date", e.birth_date != a.birth_date),
                ("population", e.population != a.population),
                ("taxes", e.taxes != a.taxes),
                ("available_ordinances", e.available_ordinances != a.available_ordinances),
                ("enacted_ordinances", e.enacted_ordinances != a.enacted_ordinances),
                ("city_serial_number", e.city_serial_number != a.city_serial_number),
            ];
            out.extend(
                fields.into_iter().filter(|&(_, differs)| differs).map(|(field, _)| Difference::State { field }),
            );
        }
        _ => out.push(Difference::State { field: "state" }),
    }

    let neighbours = |s: &GiantCitySnapshot| s.neighbor_connections.iter().copied().collect::<BTreeSet<Cell>>();
    diff_sets(&neighbours(expected), &neighbours(actual), |cell, presence| {
        out.push(Difference::Neighbor { cell, presence });
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::scan::BlockSize;
    use crate::convert::stitch::SeamConflict;

    const ROAD: NetType = NetType(1);
    /// Cells a side of the classic block.
    const GIANT_CELLS: usize = 512;
    /// Cells in the classic block.
    const GIANT_AREA: usize = GIANT_CELLS * GIANT_CELLS;

    fn lot(id: u32, x: u16, z: u16, width: u16, depth: u16) -> LotRect {
        LotRect { id, x, z, width, depth }
    }

    /// Adds `lot` to the snapshot with a matching grid.
    fn add(s: &mut GiantCitySnapshot, l: LotRect) {
        for (x, z) in l.cells() {
            s.lot_grid[z * GIANT_CELLS + x] = Some(l.id);
        }
        s.lots.push(l);
    }

    fn valid() -> GiantCitySnapshot {
        let mut s = GiantCitySnapshot::empty(SeamLayout::uniform(BlockSize::CLASSIC, 4));
        add(&mut s, lot(1, 10, 10, 4, 4));
        add(&mut s, lot(2, 254, 100, 4, 4)); // straddles the seam: still one lot
        for i in 0..20 {
            s.zone_grid[i] = 2;
        }
        s.zone_counts.insert(2, 20);
        s.network_cells.insert((ROAD, (255, 9)), EdgeMask::ALL);
        s.network_cells.insert((ROAD, (256, 9)), EdgeMask::ALL);
        s.seam_links.insert((ROAD, (255, 9), (256, 9)));
        s.neighbor_connections.extend([(0, 40), (511, 3), (7, 0), (7, 511)]);
        s
    }

    #[test]
    fn a_valid_city_passes() {
        assert_eq!(verify_giant_city(&valid()), Ok(()));
        assert_eq!(verify_giant_city(&GiantCitySnapshot::empty(SeamLayout::uniform(BlockSize::CLASSIC, 2))), Ok(()));
    }

    #[test]
    fn lot_past_the_edge_is_caught() {
        let mut s = valid();
        s.lots.push(lot(3, 510, 5, 4, 2));
        assert!(verify_giant_city(&s).unwrap_err().contains(&InvariantViolation::LotOutOfBounds {
            lot: 3,
            x: 510,
            z: 5,
            width: 4,
            depth: 2
        }));
    }

    #[test]
    fn lot_at_the_last_cell_is_fine_and_empty_lot_is_not() {
        let mut s = valid();
        add(&mut s, lot(3, 511, 511, 1, 1));
        assert_eq!(verify_giant_city(&s), Ok(()));
        s.lots.push(lot(4, 20, 20, 0, 3));
        assert!(matches!(verify_giant_city(&s).unwrap_err()[..], [InvariantViolation::LotOutOfBounds { lot: 4, .. }]));
    }

    #[test]
    fn overlapping_lots_are_caught() {
        let mut s = valid();
        add(&mut s, lot(3, 12, 12, 4, 4));
        let errs = verify_giant_city(&s).unwrap_err();
        assert!(errs.contains(&InvariantViolation::LotOverlap { first: 1, second: 3 }));
    }

    #[test]
    fn duplicate_lot_id_is_caught() {
        let mut s = valid();
        s.lots.push(lot(1, 300, 300, 2, 2));
        assert!(verify_giant_city(&s).unwrap_err().contains(&InvariantViolation::DuplicateLotId { lot: 1 }));
    }

    #[test]
    fn lot_grid_missing_a_cell_is_caught() {
        let mut s = valid();
        s.lot_grid[10 * GIANT_CELLS + 10] = None;
        assert_eq!(
            verify_giant_city(&s).unwrap_err(),
            vec![InvariantViolation::LotGridMismatch { lot: 1, x: 10, z: 10, found: None }]
        );
    }

    #[test]
    fn lot_grid_with_a_stray_reference_is_caught() {
        let mut s = valid();
        s.lot_grid[200 * GIANT_CELLS + 200] = Some(1);
        s.lot_grid[201 * GIANT_CELLS + 200] = Some(99);
        let errs = verify_giant_city(&s).unwrap_err();
        assert!(errs.contains(&InvariantViolation::LotGridStray { lot: 1, x: 200, z: 200 }));
        assert!(errs.contains(&InvariantViolation::LotGridStray { lot: 99, x: 200, z: 201 }));
    }

    #[test]
    fn wrong_grid_sizes_are_caught() {
        let mut s = valid();
        s.lot_grid.truncate(10);
        s.zone_grid.truncate(10);
        let errs = verify_giant_city(&s).unwrap_err();
        assert!(errs.contains(&InvariantViolation::LotGridSize { expected: GIANT_AREA, actual: 10 }));
        assert!(errs.contains(&InvariantViolation::ZoneGridSize { expected: GIANT_AREA, actual: 10 }));
    }

    #[test]
    fn zone_count_mismatch_is_caught() {
        let mut s = valid();
        s.zone_counts.insert(2, 19);
        s.zone_counts.insert(5, 4);
        let errs = verify_giant_city(&s).unwrap_err();
        assert_eq!(
            errs,
            vec![
                InvariantViolation::ZoneCountMismatch { zone: 2, reported: 19, actual: 20 },
                InvariantViolation::ZoneCountMismatch { zone: 5, reported: 4, actual: 0 },
            ]
        );
    }

    #[test]
    fn inner_seam_neighbor_connection_is_caught() {
        let mut s = valid();
        s.neighbor_connections.push((256, 100));
        s.neighbor_connections.push((100, 100));
        assert_eq!(
            verify_giant_city(&s).unwrap_err(),
            vec![
                InvariantViolation::InnerNeighborConnection { x: 256, z: 100 },
                InvariantViolation::InnerNeighborConnection { x: 100, z: 100 },
            ]
        );
    }

    #[test]
    fn unmatched_seam_road_is_caught() {
        let mut s = valid();
        s.seam_links.clear();
        assert_eq!(
            verify_giant_city(&s).unwrap_err(),
            vec![InvariantViolation::UnmatchedSeamEdge { net_type: ROAD, from: (255, 9), to: (256, 9) }]
        );
    }

    #[test]
    fn a_link_in_either_order_counts_and_dead_ends_are_not_unmatched() {
        let mut s = valid();
        s.seam_links.clear();
        s.seam_links.insert((ROAD, (256, 9), (255, 9)));
        s.network_cells.insert((ROAD, (255, 77)), EdgeMask::ALL); // one-sided: a dead end
        assert_eq!(verify_giant_city(&s), Ok(()));
    }

    #[test]
    fn all_violations_are_reported_together() {
        let mut s = valid();
        s.lots.push(lot(3, 600, 0, 1, 1));
        s.zone_counts.insert(2, 1);
        s.neighbor_connections.push((100, 100));
        assert_eq!(verify_giant_city(&s).unwrap_err().len(), 3);
    }

    #[test]
    fn seam_check_is_not_tautological() {
        // Built by hand, not from `plan_seam_actions`: two roads that meet across the seam, and no link.
        let mut s = GiantCitySnapshot::empty(SeamLayout::uniform(BlockSize::CLASSIC, 4));
        let east = EdgeMask::EAST | EdgeMask::WEST;
        s.network_cells.insert((ROAD, (255, 40)), east);
        s.network_cells.insert((ROAD, (256, 40)), east);
        assert!(matches!(
            verify_giant_city(&s).unwrap_err()[0],
            InvariantViolation::UnmatchedSeamEdge { from: (255, 40), to: (256, 40), .. }
        ));
        s.seam_links.insert((ROAD, (255, 40), (256, 40)));
        assert_eq!(verify_giant_city(&s), Ok(()));
    }

    #[test]
    fn spurious_seam_link_is_caught() {
        let mut s = valid();
        s.seam_links.insert((ROAD, (255, 300), (256, 300)));
        assert_eq!(
            verify_giant_city(&s).unwrap_err(),
            vec![InvariantViolation::SpuriousSeamLink { net_type: ROAD, from: (255, 300), to: (256, 300) }]
        );
        // Roads that run alongside the seam plan nothing, so a link between them is spurious too.
        let mut s = GiantCitySnapshot::empty(SeamLayout::uniform(BlockSize::CLASSIC, 4));
        let ns = EdgeMask::NORTH | EdgeMask::SOUTH;
        s.network_cells.insert((ROAD, (255, 5)), ns);
        s.network_cells.insert((ROAD, (256, 5)), ns);
        s.seam_links.insert((ROAD, (255, 5), (256, 5)));
        assert!(matches!(verify_giant_city(&s).unwrap_err()[..], [InvariantViolation::SpuriousSeamLink { .. }]));
    }

    fn terrain() -> StitchedTerrain {
        StitchedTerrain {
            vertices_x: 2,
            vertices_z: 1,
            terrain_type: 0,
            misc_value: 0.0,
            min_height: 1.0,
            max_height: 2.0,
            altitudes: vec![1.0, 2.0],
            flags: vec![0, 0],
            water: vec![[0.0; 8]; 2],
            conflicts: Vec::new(),
            empty_vertices: 0,
        }
    }

    #[test]
    fn terrain_with_non_finite_or_inverted_range_is_caught() {
        assert_eq!(check_terrain(&terrain()), Ok(()));

        let mut t = terrain();
        t.altitudes[1] = f32::NAN;
        assert_eq!(
            check_terrain(&t).unwrap_err(),
            vec![InvariantViolation::TerrainNotFinite { what: "altitudes", index: 1 }]
        );

        let mut t = terrain();
        t.water[1][3] = f32::INFINITY;
        assert_eq!(
            check_terrain(&t).unwrap_err(),
            vec![InvariantViolation::TerrainNotFinite { what: "water", index: 11 }]
        );

        let mut t = terrain();
        (t.min_height, t.max_height) = (5.0, 2.0);
        assert_eq!(check_terrain(&t).unwrap_err(), vec![InvariantViolation::TerrainRangeInverted]);

        let mut t = terrain();
        let locked = SeamConflict { x: 256, z: 10, a: 100.0, b: 105.0, resolved: 102.5, both_locked: true };
        t.conflicts = vec![locked, SeamConflict { x: 3, z: 4, both_locked: false, ..locked }];
        assert_eq!(check_terrain(&t).unwrap_err(), vec![InvariantViolation::LockedSeamConflict { x: 256, z: 10 }]);
    }

    #[test]
    fn diff_normalises_lot_ids() {
        let a = valid();
        let mut b = valid();
        // Same rectangles, different ids and order.
        b.lots = vec![lot(77, 254, 100, 4, 4), lot(5, 10, 10, 4, 4)];
        assert_eq!(diff_snapshots(&a, &b), Vec::new());
        b.lots[0].width = 5;
        assert_eq!(
            diff_snapshots(&a, &b),
            vec![
                Difference::Lot { x: 254, z: 100, width: 4, depth: 4, presence: Presence::Missing },
                Difference::Lot { x: 254, z: 100, width: 5, depth: 4, presence: Presence::Unexpected },
            ]
        );
    }

    #[test]
    fn diff_compares_sets_regardless_of_order_and_link_direction() {
        let a = valid();
        let mut b = valid();
        b.seam_links = BTreeSet::from([(ROAD, (256, 9), (255, 9))]);
        b.neighbor_connections.reverse();
        assert_eq!(diff_snapshots(&a, &b), Vec::new());
        b.seam_links.clear();
        b.zone_grid[3] = 0;
        b.neighbor_connections.push((9, 0));
        b.network_cells.insert((ROAD, (255, 9)), EdgeMask::EAST);
        let d = diff_snapshots(&a, &b);
        assert!(d.contains(&Difference::SeamLink {
            net_type: ROAD,
            from: (255, 9),
            to: (256, 9),
            presence: Presence::Missing
        }));
        assert!(d.contains(&Difference::Zone { x: 3, z: 0, expected: 2, actual: 0 }));
        assert!(d.contains(&Difference::Neighbor { cell: (9, 0), presence: Presence::Unexpected }));
        assert!(d.contains(&Difference::NetCell {
            net_type: ROAD,
            cell: (255, 9),
            expected: Some(EdgeMask::ALL),
            actual: Some(EdgeMask::EAST)
        }));
    }

    /// A city whose trees came back different, or did not come back, is reported, so a conversion cannot lose trees
    /// unnoticed.
    #[test]
    fn diff_reports_trees_that_differ_or_are_missing() {
        use crate::convert::flora::FloraTree;
        let trees = [FloraTree::new(1, [10.0, 260.0, 20.0]), FloraTree::new(2, [30.0, 261.0, 40.0])];
        let mut a = valid();
        a.flora = Some(FloraSummary::of(&trees));
        let mut b = a.clone();
        assert_eq!(diff_snapshots(&a, &b), Vec::new());
        b.flora = Some(FloraSummary::of(&trees[..1]));
        assert_eq!(diff_snapshots(&a, &b), vec![Difference::Flora { expected: a.flora, actual: b.flora }]);
        b.flora = None;
        assert_eq!(diff_snapshots(&a, &b), vec![Difference::Flora { expected: a.flora, actual: None }]);
    }
}
