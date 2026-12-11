//! Smoothing of the seams the stitch could not reconcile.
//!
//! Two source cities whose ground was never made to match meet with a step along their shared edge. The stitch
//! ([`crate::convert::stitch`]) gives every shared vertex one altitude (the mean of the cities' values, or the locked one),
//! which leaves a cliff between that vertex and the next row inside each city. [`feather_seams`] spreads the step
//! over a band on each side of the seam, so the ground climbs from one city's height to the other's smoothly.
//!
//! A shared vertex is *unreconciled* when the cities holding it disagree by more than [`RECONCILED_JUMP`]. A seam
//! whose cities all agree that closely was reconciled by the stitch and is left exactly as it wrote it, to the bit;
//! only unreconciled vertices, and the ground within reach of them, move.
//!
//! **Falloff.** A correction `c` made at a seam fades with the distance `d` (in cells) from it as `c · g(d / R)`,
//!
//! ```text
//! g(t) = 1 − 1.5 t + 0.5 t³   for t < 1,   0 beyond.
//! ```
//!
//! `g(0) = 1`, `g(1) = 0`, `g'(1) = 0`, and `g` never rises: it is the far half of a smoothstep ramp. Two cities
//! meeting with a jump `J` that the stitch resolved to its middle (a correction of `J / 2` on each side) get exactly
//! the smoothstep from one height to the other over `2 R` cells: monotonic, with the same slope on both sides of the
//! seam, and a steepest step of `0.75 J / R` per cell. The radius grows with the correction, one cell per
//! [`METRES_PER_RADIUS_CELL`] metres of the jump it stands for (so the steepest step stays near 3 m per cell),
//! between [`MIN_RADIUS`] and [`MAX_RADIUS`] cells and never more than half the city: a band stays inside the city
//! that owns it, and a small step never reaches far into the city or its water.
//!
//! **Junctions.** Where three or four cities meet, the stitch gives the junction the mean of all of them, while the
//! seam beside it holds the mean of its two cities only, which leaves a step along the seam itself. When the
//! junction is unreconciled, every seam leading into it first ramps, with the same falloff along the seam, from its
//! own altitude to the junction's. Locked seam vertices keep their altitude.
//!
//! **Blending.** Inside each city, the four edges are combined as a Coons patch (a Boolean sum): the edges' terms
//! are added and, at every corner where two shared edges meet, the corner's correction times the falloff along both
//! edges is taken away once. On every shared vertex the result equals the correction there (the seam's altitude
//! minus the city's own), so the smoothed ground meets every seam exactly, and a city blends the two seams of each
//! of its corners without a crease, a reconciled seam that runs into a cliff included. An edge on the giant city's
//! outer border is shared with no city: it holds no correction and takes no corner term, its vertices are smoothed
//! like the inside, and the border follows the ramp of the seam that reaches it.
//!
//! Locked vertices (under lots and networks) never move. Only altitudes change; flags and water stay as stitched.

use std::collections::{HashMap, HashSet};

use crate::convert::scan::{BlockPlan, PlacedTile};
use crate::convert::stitch::{LOCKED_FLAG, StitchedTerrain, TileTerrain};

/// The largest disagreement between cities, in metres, at a shared vertex that counts as reconciled.
pub const RECONCILED_JUMP: f32 = 0.5;
/// The narrowest band, in cells from a seam.
pub const MIN_RADIUS: usize = 4;
/// The widest band, in cells from a seam.
pub const MAX_RADIUS: usize = 16;
/// Metres of jump per cell of band radius.
pub const METRES_PER_RADIUS_CELL: f32 = 4.0;

/// How much of a correction is left at `t` band radii from where it was made.
fn falloff(t: f32) -> f32 {
    if t >= 1.0 { 0.0 } else { 1.0 - 1.5 * t + 0.5 * t * t * t }
}

/// The band radius, in cells, of a correction of `c` metres: half of a jump of `2 c`.
fn radius_for(c: f32) -> usize {
    ((2.0 * c.abs() / METRES_PER_RADIUS_CELL).ceil() as usize).clamp(MIN_RADIUS, MAX_RADIUS)
}

/// One city's altitude at a vertex.
#[derive(Clone, Copy, Default)]
struct Holder {
    city: usize,
    altitude: f32,
    locked: bool,
}

/// The cities holding a vertex on the edge of at least one city.
#[derive(Clone, Copy, Default)]
struct Holders {
    count: usize,
    each: [Holder; 4],
}

impl Holders {
    fn of(&self) -> &[Holder] {
        &self.each[..self.count]
    }

    fn shared(&self) -> bool {
        self.count > 1
    }

    fn unreconciled(&self) -> bool {
        let lo = self.of().iter().map(|h| h.altitude).fold(f32::INFINITY, f32::min);
        let hi = self.of().iter().map(|h| h.altitude).fold(f32::NEG_INFINITY, f32::max);
        hi - lo > RECONCILED_JUMP
    }

    /// The altitude the two cities `a` and `b` alone would give the vertex: a locked value wins, else the mean.
    fn pair_altitude(&self, a: usize, b: usize) -> Option<f32> {
        let find = |city| self.of().iter().find(|h| h.city == city).copied();
        let (a, b) = (find(a)?, find(b)?);
        Some(match (a.locked, b.locked) {
            (true, false) => a.altitude,
            (false, true) => b.altitude,
            _ => ((f64::from(a.altitude) + f64::from(b.altitude)) / 2.0) as f32,
        })
    }
}

/// Where one source city lies in the giant city's vertex grid.
#[derive(Clone, Copy)]
struct Frame {
    ox: usize,
    oz: usize,
    vx: usize,
    vz: usize,
    giant_x: usize,
}

impl Frame {
    /// The frame of `placed`, or `None` when its terrain does not fit where the plan puts it (the stitch refuses
    /// such a city first).
    fn of(placed: &PlacedTile, terrain: &TileTerrain, giant: &StitchedTerrain) -> Option<Self> {
        let ox = usize::try_from(placed.offset_cells.0).ok()?;
        let oz = usize::try_from(placed.offset_cells.1).ok()?;
        let (vx, vz) = terrain.vertices();
        let fits = vx >= 2
            && vz >= 2
            && terrain.altitudes.len() == vx * vz
            && ox + vx <= giant.vertices_x
            && oz + vz <= giant.vertices_z;
        fits.then_some(Self { ox, oz, vx, vz, giant_x: giant.vertices_x })
    }

    fn giant(&self, x: usize, z: usize) -> usize {
        (self.oz + z) * self.giant_x + self.ox + x
    }

    fn local(&self, x: usize, z: usize) -> usize {
        z * self.vx + x
    }

    /// Every vertex on the city's four edges, once.
    fn perimeter(&self) -> impl Iterator<Item = (usize, usize)> + use<> {
        let (last_x, last_z) = (self.vx - 1, self.vz - 1);
        let rows = (0..self.vx).flat_map(move |x| [(x, 0), (x, last_z)]);
        let columns = (1..last_z).flat_map(move |z| [(0, z), (last_x, z)]);
        rows.chain(columns)
    }
}

/// The seam vertices of `giant` that ramp towards an unreconciled junction, with their new altitudes.
fn junction_ramps(holders: &HashMap<usize, Holders>, giant: &StitchedTerrain) -> HashMap<usize, f32> {
    let (width, depth) = (giant.vertices_x, giant.vertices_z);
    let mut ramps = HashMap::new();
    for (&g, h) in holders {
        if h.count != 2 || giant.flags[g] & LOCKED_FLAG != 0 {
            continue;
        }
        let (x, z) = (g % width, g / width);
        let (a, b) = (h.each[0].city, h.each[1].city);
        let same_seam = |p: usize| holders.get(&p).is_some_and(|n| n.shared() && n.pair_altitude(a, b).is_some());
        // A seam vertex lies on a seam along z when its neighbours along z hold the same two cities, else along x.
        let along_z = (z > 0 && same_seam(g - width)) || (z + 1 < depth && same_seam(g + width));
        let steps: [(isize, usize); 2] =
            if along_z { [(-1, z), (1, depth - 1 - z)] } else { [(-1, x), (1, width - 1 - x)] };
        let stride = if along_z { width } else { 1 };
        let mut ramp = 0.0f32;
        for (sign, room) in steps {
            for k in 1..=MAX_RADIUS.min(room) {
                let p = g.wrapping_add_signed(sign * (k * stride) as isize);
                let Some(next) = holders.get(&p).filter(|n| n.shared() && n.pair_altitude(a, b).is_some()) else {
                    break;
                };
                if next.count == 2 {
                    continue;
                }
                // A junction: ramp towards it when it is unreconciled and within reach.
                if next.unreconciled()
                    && let Some(own) = next.pair_altitude(a, b)
                {
                    let delta = giant.altitudes[p] - own;
                    let radius = radius_for(delta);
                    if k < radius {
                        ramp += delta * falloff(k as f32 / radius as f32);
                    }
                }
                break;
            }
        }
        if ramp != 0.0 {
            ramps.insert(g, giant.altitudes[g] + ramp);
        }
    }
    ramps
}

/// One edge of a source city: the correction of each of its vertices and how far it reaches.
struct Edge {
    /// Whether another city holds the edge between its corners, so its corrections are constraints.
    shared: bool,
    corrections: Vec<f32>,
    radius: f32,
}

impl Edge {
    /// The edge through the vertices `along`, whose band may reach `across` cells into the city. A vertex's
    /// correction is the seam's altitude minus the city's own, where the vertex is shared and either unreconciled
    /// or ramped towards a junction; elsewhere it is 0.
    fn new(
        along: impl Iterator<Item = (usize, usize)>,
        across: usize,
        frame: &Frame,
        own: &TileTerrain,
        holders: &HashMap<usize, Holders>,
        ramped: &HashSet<usize>,
        giant: &StitchedTerrain,
    ) -> Self {
        let along: Vec<(usize, usize)> = along.collect();
        let last = along.len() - 1;
        let mut shared = false;
        let mut corrections = Vec::with_capacity(along.len());
        for (k, &(x, z)) in along.iter().enumerate() {
            let g = frame.giant(x, z);
            let h = holders[&g];
            shared |= h.shared() && k != 0 && k != last;
            let active = h.shared() && (h.unreconciled() || ramped.contains(&g));
            corrections.push(if active { giant.altitudes[g] - own.altitudes[frame.local(x, z)] } else { 0.0 });
        }
        if !shared {
            // An outer border, or an edge only facing empty units: nothing to meet.
            corrections.fill(0.0);
        }
        let largest = corrections.iter().fold(0.0f32, |m, c| m.max(c.abs()));
        let radius = radius_for(largest).min(across / 2).max(1);
        Self { shared, corrections, radius: radius as f32 }
    }

    fn is_idle(&self) -> bool {
        self.corrections.iter().all(|&c| c == 0.0)
    }

    /// The falloff at `d` cells from the edge.
    fn weight(&self, d: usize) -> f32 {
        falloff(d as f32 / self.radius)
    }
}

/// Smooths the seams of `giant`, the stitch of the cities of `plan` whose own terrains are `terrains` (in the
/// plan's order), and returns how many vertices moved. When none moved, `giant` is left exactly as it was.
pub fn feather_seams(plan: &BlockPlan, terrains: &[TileTerrain], giant: &mut StitchedTerrain) -> usize {
    let frames: Vec<Option<Frame>> =
        plan.tiles.iter().zip(terrains).map(|(placed, terrain)| Frame::of(placed, terrain, giant)).collect();
    let mut holders: HashMap<usize, Holders> = HashMap::new();
    for (city, (frame, terrain)) in frames.iter().zip(terrains).enumerate() {
        let Some(frame) = frame else { continue };
        for (x, z) in frame.perimeter() {
            let local = frame.local(x, z);
            let h = holders.entry(frame.giant(x, z)).or_default();
            if h.count < h.each.len() {
                h.each[h.count] = Holder {
                    city,
                    altitude: terrain.altitudes[local],
                    locked: terrain.flags.get(local).is_some_and(|f| f & LOCKED_FLAG != 0),
                };
                h.count += 1;
            }
        }
    }
    let ramps = junction_ramps(&holders, giant);
    let mut moved = 0;
    for (&g, &altitude) in &ramps {
        if altitude.to_bits() != giant.altitudes[g].to_bits() {
            giant.altitudes[g] = altitude;
            moved += 1;
        }
    }
    let ramped: HashSet<usize> = ramps.into_keys().collect();
    for (frame, terrain) in frames.iter().zip(terrains) {
        if let Some(frame) = frame {
            moved += feather_city(frame, terrain, &holders, &ramped, giant);
        }
    }
    if moved > 0 {
        let (lo, hi) = frames.iter().flatten().fold((f32::INFINITY, f32::NEG_INFINITY), |range, f| {
            (0..f.vz).fold(range, |(lo, hi), z| {
                let row = &giant.altitudes[f.giant(0, z)..f.giant(0, z) + f.vx];
                row.iter().fold((lo, hi), |(lo, hi), &a| (lo.min(a), hi.max(a)))
            })
        });
        (giant.min_height, giant.max_height) = (lo, hi);
    }
    moved
}

/// Smooths the seams of one city into its own vertices; returns how many moved.
fn feather_city(
    frame: &Frame,
    own: &TileTerrain,
    holders: &HashMap<usize, Holders>,
    ramped: &HashSet<usize>,
    giant: &mut StitchedTerrain,
) -> usize {
    let (last_x, last_z) = (frame.vx - 1, frame.vz - 1);
    let edge = |along: &mut dyn Iterator<Item = (usize, usize)>, across: usize, giant: &StitchedTerrain| {
        Edge::new(along, across, frame, own, holders, ramped, giant)
    };
    let west = edge(&mut (0..frame.vz).map(|z| (0, z)), last_x, giant);
    let east = edge(&mut (0..frame.vz).map(|z| (last_x, z)), last_x, giant);
    let north = edge(&mut (0..frame.vx).map(|x| (x, 0)), last_z, giant);
    let south = edge(&mut (0..frame.vx).map(|x| (x, last_z)), last_z, giant);
    if [&west, &east, &north, &south].iter().all(|e| e.is_idle()) {
        return 0;
    }
    let mut moved = 0;
    for z in 0..frame.vz {
        let (wn, ws) = (north.weight(z), south.weight(last_z - z));
        for x in 0..frame.vx {
            let g = frame.giant(x, z);
            if holders.get(&g).is_some_and(Holders::shared) || giant.flags[g] & LOCKED_FLAG != 0 {
                continue;
            }
            let (ww, we) = (west.weight(x), east.weight(last_x - x));
            let mut c = west.corrections[z] * ww
                + east.corrections[z] * we
                + north.corrections[x] * wn
                + south.corrections[x] * ws;
            if west.shared && north.shared {
                c -= west.corrections[0] * ww * wn;
            }
            if east.shared && north.shared {
                c -= east.corrections[0] * we * wn;
            }
            if west.shared && south.shared {
                c -= west.corrections[last_z] * ww * ws;
            }
            if east.shared && south.shared {
                c -= east.corrections[last_z] * we * ws;
            }
            if c == 0.0 {
                continue;
            }
            let altitude = own.altitudes[frame.local(x, z)] + c;
            if altitude.to_bits() != giant.altitudes[g].to_bits() {
                giant.altitudes[g] = altitude;
                moved += 1;
            }
        }
    }
    moved
}

#[cfg(test)]
mod tests;
