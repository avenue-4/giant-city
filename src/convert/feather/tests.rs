use std::path::PathBuf;

use super::*;
use crate::convert::scan::{BlockSize, BlockSpec, RegionTile, plan_block};
use crate::convert::stitch::stitch;

const SMALL: usize = 64;

fn city(name: &str, x: i32, y: i32, units: i32) -> RegionTile {
    RegionTile {
        path: PathBuf::from(format!("{name}.sc4")),
        name: name.to_owned(),
        tile_x: x,
        tile_y: y,
        size_x: units,
        size_y: units,
        established: true,
        base_elevation: 250.0,
        region: "Region".to_owned(),
    }
}

/// The plan of `cities` (`x`, `y`, `units`) covering a `w` × `h` block, with the stitch of their `terrains` before
/// and after feathering, and how many vertices moved.
fn feathered(
    cities: &[(i32, i32, i32)],
    (w, h): (i32, i32),
    terrains: &[TileTerrain],
) -> (StitchedTerrain, StitchedTerrain, usize) {
    let tiles: Vec<RegionTile> =
        cities.iter().enumerate().map(|(i, &(x, y, u))| city(&format!("c{i}"), x, y, u)).collect();
    let plan = plan_block(&tiles, BlockSpec::new(0, 0, BlockSize::new(w, h).unwrap())).unwrap();
    let before = stitch(&plan, terrains).unwrap();
    let mut after = before.clone();
    let moved = feather_seams(&plan, terrains, &mut after);
    (before, after, moved)
}

fn at(t: &StitchedTerrain, x: usize, z: usize) -> f32 {
    t.altitudes[z * t.vertices_x + x]
}

/// The steepest step between two neighbouring vertices of `t`, along x or z.
fn steepest(t: &StitchedTerrain) -> f32 {
    let mut worst = 0.0f32;
    for z in 0..t.vertices_z {
        for x in 0..t.vertices_x {
            if x + 1 < t.vertices_x {
                worst = worst.max((at(t, x + 1, z) - at(t, x, z)).abs());
            }
            if z + 1 < t.vertices_z {
                worst = worst.max((at(t, x, z + 1) - at(t, x, z)).abs());
            }
        }
    }
    worst
}

/// Indices of the vertices two or more cities share.
fn shared_vertices(cities: &[(i32, i32, i32)], t: &StitchedTerrain) -> Vec<usize> {
    let mut count = vec![0u8; t.altitudes.len()];
    for &(x, y, u) in cities {
        let (ox, oz, n) = (x as usize * SMALL, y as usize * SMALL, u as usize * SMALL + 1);
        for z in oz..oz + n {
            for v in &mut count[z * t.vertices_x + ox..z * t.vertices_x + ox + n] {
                *v += 1;
            }
        }
    }
    (0..count.len()).filter(|&i| count[i] > 1).collect()
}

const PAIR: [(i32, i32, i32); 2] = [(0, 0, 1), (1, 0, 1)];

/// Two cities left 40 m apart (270 m and 310 m) meet at the stitched middle, 290 m, with a 20 m cliff on each side
/// of the seam. The step is spread over a band of 10 cells (40 m / 4 m per cell) on each side: every row climbs
/// monotonically along the smoothstep, the same on both sides, by at most 3 m per cell, and the ground beyond the
/// band is untouched.
#[test]
fn a_forty_metre_cliff_is_spread_over_both_sides_of_the_seam() {
    let terrains = [TileTerrain::flat(SMALL, 270.0), TileTerrain::flat(SMALL, 310.0)];
    let (before, after, moved) = feathered(&PAIR, (2, 1), &terrains);
    assert_eq!(steepest(&before), 20.0);
    assert_eq!(moved, 18 * 65, "9 vertices on each side of the seam in every row");
    let steepest_after = steepest(&after);
    assert!(steepest_after <= 3.0 + 1e-4, "{steepest_after}");
    assert!(steepest_after >= 2.9, "{steepest_after}");
    for z in 0..after.vertices_z {
        assert_eq!(at(&after, 64, z), 290.0, "the seam keeps its stitched altitude");
        for x in 0..128 {
            assert!(at(&after, x + 1, z) >= at(&after, x, z), "row {z} falls at x = {x}");
            // Every row, the giant city's borders included, follows the same ramp.
            assert_eq!(at(&after, x, z).to_bits(), at(&after, x, 0).to_bits());
        }
        for x in (0..=54).chain(74..=128) {
            assert_eq!(at(&after, x, z).to_bits(), at(&before, x, z).to_bits(), "({x}, {z}) is outside the band");
        }
        for d in 1..10 {
            let (west, east) = (at(&after, 64 - d, z) - 270.0, 310.0 - at(&after, 64 + d, z));
            assert!((west - east).abs() <= 1e-3, "the ramp is symmetric: {west} vs {east}");
        }
        let (into_west, into_east) = (at(&after, 64, z) - at(&after, 63, z), at(&after, 65, z) - at(&after, 64, z));
        assert!((into_west - into_east).abs() <= 1e-3, "the slope is continuous across the seam");
    }
    assert_eq!((after.min_height, after.max_height), (270.0, 310.0));
}

/// A seam whose cities differ by no more than 0.5 m was reconciled by the stitch and stays exactly as it wrote it,
/// to the bit: nothing moves, not even the height range.
#[test]
fn reconciled_seams_are_left_exactly_as_stitched() {
    for east in [270.0, 270.3, 270.5] {
        let terrains = [TileTerrain::flat(SMALL, 270.0), TileTerrain::flat(SMALL, east)];
        let (before, after, moved) = feathered(&PAIR, (2, 1), &terrains);
        assert_eq!(moved, 0, "east at {east} m");
        assert_eq!(after, before);
        assert!(after.altitudes.iter().zip(&before.altitudes).all(|(a, b)| a.to_bits() == b.to_bits()));
    }
}

/// The limit is exactly half a metre and inclusive: a seam 0.49 m or 0.50 m apart is reconciled and untouched, one
/// 0.51 m apart is smoothed along all of its 65 rows, on both sides of the seam.
#[test]
fn the_reconciled_limit_is_half_a_metre_inclusive() {
    for (jump, smoothed) in [(0.49f32, false), (0.5, false), (0.51, true)] {
        let terrains = [TileTerrain::flat(SMALL, 270.0), TileTerrain::flat(SMALL, 270.0 + jump)];
        let (before, after, moved) = feathered(&PAIR, (2, 1), &terrains);
        assert_eq!(moved > 0, smoothed, "a jump of {jump} m moved {moved} vertices");
        if smoothed {
            for z in 0..after.vertices_z {
                assert_ne!(at(&after, 63, z), at(&before, 63, z), "row {z}, west of the seam");
                assert_ne!(at(&after, 65, z), at(&before, 65, z), "row {z}, east of the seam");
            }
        } else {
            assert_eq!(after, before, "a jump of {jump} m");
        }
    }
}

/// Along one seam, only the stretch where the cities disagree by more than 0.5 m is smoothed; the rows where they
/// were reconciled keep every vertex.
#[test]
fn only_the_unreconciled_stretch_of_a_seam_is_smoothed() {
    let mut east = TileTerrain::flat(SMALL, 270.4);
    for z in 0..20 {
        for x in 0..=SMALL {
            east.set_altitude(x, z, 300.0);
        }
    }
    let terrains = [TileTerrain::flat(SMALL, 270.0), east];
    let (before, after, moved) = feathered(&PAIR, (2, 1), &terrains);
    assert!(moved > 0);
    for z in 0..after.vertices_z {
        for x in 0..after.vertices_x {
            let (a, b) = (at(&after, x, z), at(&before, x, z));
            if z >= 20 {
                assert_eq!(a.to_bits(), b.to_bits(), "({x}, {z}) lies along the reconciled stretch");
            } else if (57..=71).contains(&x) && x != 64 {
                assert_ne!(a, b, "({x}, {z}) lies in the band of the 30 m cliff");
            }
        }
    }
}

/// Four cities meeting at one corner, at 270, 310, 250 and 330 m: the stitch gives the corner their mean, 290 m,
/// the seams beside it the means of their two cities (260 m and 320 m along one, 290 m along the other), and leaves
/// cliffs of up to 40 m. The seams ramp into the corner, every city blends both of its seams into each other, and
/// no step anywhere, across the seams or around the corner, is steep; the seams far from the corner keep their
/// stitched altitudes.
#[test]
fn four_cities_meeting_at_a_corner_blend_into_each_other() {
    let cities = [(0, 0, 1), (1, 0, 1), (0, 1, 1), (1, 1, 1)];
    let heights = [270.0, 310.0, 250.0, 330.0];
    let terrains: Vec<TileTerrain> = heights.iter().map(|&h| TileTerrain::flat(SMALL, h)).collect();
    let (before, after, moved) = feathered(&cities, (2, 2), &terrains);
    assert!(moved > 0);
    assert_eq!(at(&before, 63, 64), 260.0);
    assert_eq!(at(&after, 64, 64), 290.0, "the corner keeps its stitched altitude");
    for i in shared_vertices(&cities, &after) {
        let (x, z) = (i % after.vertices_x, i / after.vertices_x);
        if x.abs_diff(64) + z.abs_diff(64) >= MAX_RADIUS {
            assert_eq!(after.altitudes[i].to_bits(), before.altitudes[i].to_bits(), "seam vertex ({x}, {z})");
        }
    }
    // Along the seam between the two western cities, the ground climbs from 260 m into the corner at 290 m.
    for x in 40..64 {
        assert!(at(&after, x + 1, 64) >= at(&after, x, 64), "the seam falls at x = {x}");
    }
    assert!(steepest(&before) >= 40.0);
    let steepest_after = steepest(&after);
    assert!(steepest_after <= 4.0, "{steepest_after}");
    // Far from the corner, the rows across the north seam climb monotonically from 270 m to 310 m.
    for z in 0..40 {
        for x in 0..128 {
            assert!(at(&after, x + 1, z) >= at(&after, x, z), "row {z} falls at x = {x}");
        }
    }
    let (lo, hi) = after.altitudes.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(l, h), &a| (l.min(a), h.max(a)));
    assert_eq!((after.min_height, after.max_height), (lo, hi));
}

/// Two northern cities at 270 m agree along their seam, which the stitch reconciled; the two southern ones stand
/// 40 m higher. Near the corner, the reconciled seam rises with the cliff that crosses it, so the ground across it
/// stays level (no ditch along the seam), and away from the corner it is left exactly as stitched.
#[test]
fn a_reconciled_seam_rises_with_a_cliff_that_crosses_it() {
    let cities = [(0, 0, 1), (1, 0, 1), (0, 1, 1), (1, 1, 1)];
    let terrains: Vec<TileTerrain> =
        [270.0, 270.0, 310.0, 310.0].iter().map(|&h| TileTerrain::flat(SMALL, h)).collect();
    let (before, after, _) = feathered(&cities, (2, 2), &terrains);
    for z in 0..64 {
        let (west, seam, east) = (at(&after, 63, z), at(&after, 64, z), at(&after, 65, z));
        assert!((west - seam).abs() <= 1e-3 && (east - seam).abs() <= 1e-3, "row {z}: {west} {seam} {east}");
        if z <= 54 {
            assert_eq!(seam.to_bits(), at(&before, 64, z).to_bits(), "row {z} is beyond the cliff's reach");
        }
    }
    assert!(at(&after, 64, 60) > 270.0);
    let steepest_after = steepest(&after);
    assert!(steepest_after <= 3.0 + 1e-3, "{steepest_after}");
}

/// A large city whose east edge meets two smaller cities, the corner of each touching the middle of its edge: the
/// three blend without a crease at the junction.
#[test]
fn a_city_beside_two_smaller_ones_blends_at_the_junction() {
    let cities = [(0, 0, 2), (2, 0, 1), (2, 1, 1)];
    let terrains =
        [TileTerrain::flat(2 * SMALL, 270.0), TileTerrain::flat(SMALL, 310.0), TileTerrain::flat(SMALL, 330.0)];
    let (before, after, moved) = feathered(&cities, (3, 2), &terrains);
    assert!(moved > 0);
    assert_eq!(at(&after, 128, 64).to_bits(), at(&before, 128, 64).to_bits(), "the junction keeps its altitude");
    assert!(steepest(&before) >= 30.0);
    let steepest_after = steepest(&after);
    assert!(steepest_after <= 4.0, "{steepest_after}");
}

/// Ground under lots and networks is locked and never moves, even inside a band; the rest of the band still does.
#[test]
fn locked_ground_is_never_moved() {
    let mut west = TileTerrain::flat(SMALL, 270.0);
    west.set_flags(60, 10, LOCKED_FLAG);
    let terrains = [west, TileTerrain::flat(SMALL, 310.0)];
    let (_, after, _) = feathered(&PAIR, (2, 1), &terrains);
    assert_eq!(at(&after, 60, 10), 270.0);
    assert!(at(&after, 60, 11) > 270.0);
}

/// The band grows with the jump: an 8 m step is spread over the narrowest band of 4 cells, a 200 m one over the
/// widest of 16 cells, and in both the ground outside the band is untouched.
#[test]
fn the_band_grows_with_the_jump_and_stays_inside_each_city() {
    for (jump, radius) in [(8.0, 4), (200.0, 16)] {
        let terrains = [TileTerrain::flat(SMALL, 270.0), TileTerrain::flat(SMALL, 270.0 + jump)];
        let (before, after, _) = feathered(&PAIR, (2, 1), &terrains);
        for x in 0..after.vertices_x {
            let inside = x.abs_diff(64) < radius && x != 64;
            assert_eq!(at(&after, x, 30) != at(&before, x, 30), inside, "jump {jump} m, x = {x}");
        }
        let steepest_after = steepest(&after);
        assert!(steepest_after <= 0.75 * jump / radius as f32 + 1e-3, "jump {jump} m: {steepest_after}");
    }
}

#[test]
fn the_falloff_is_the_far_half_of_a_smoothstep() {
    assert_eq!(falloff(0.0), 1.0);
    assert_eq!(falloff(1.0), 0.0);
    assert_eq!(falloff(2.5), 0.0);
    for k in 0..100 {
        let t = k as f32 / 100.0;
        assert!(falloff(t + 0.01) <= falloff(t), "monotonic at {t}");
        let u = (1.0 + t) / 2.0;
        let smoothstep = u * u * (3.0 - 2.0 * u);
        assert!((falloff(t) - 2.0 * (1.0 - smoothstep)).abs() <= 1e-5, "at {t}");
    }
}
