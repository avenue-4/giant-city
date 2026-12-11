//! The region converter: turns a rectangular block of region units into one giant city.
//!
//! The block can be any `w` × `h` region units (64 city cells each): the classic 8×8 block (512×512 cells, the
//! default), larger squares such as 12×12 (768×768) or 16×16 (1024×1024), rectangles such as 10×6 (640×384), or the
//! whole region, up to [`scan::MAX_BLOCK_UNITS`] units a side. A block of an original size (a square of 1, 2 or 4
//! units) becomes an ordinary city; every other size is stamped as needing the `giant_city` mod.
//!
//! The pure, offline part of the converter lives here:
//!
//! * [`scan`]: reads the cities of a region directory and checks that a set of them covers the block exactly, giving
//!   each source city its offset inside the giant city.
//! * [`stitch`]: joins the terrain and water of the source cities into one vertex grid, resolving the seams, and
//!   writes the result as an unfounded city tile.
//! * [`feather`]: smooths the seams the stitch could not reconcile, spreading each step over a band on both sides.
//! * [`thumbnail`]: draws the region-view pictures of the giant city from its stitched terrain, so the region view
//!   shows one merged city with its relief and water instead of a default tile repeated over every unit.
//! * [`config_bmp`]: paints the block as one city in the region's `config.bmp`, and reads city locations back.
//! * [`seam`]: plans the network drags that join the roads and rails of two merged cities along an inner seam.
//! * [`source`]: reads one source city (terrain, state, placed content and trees) from its save.
//! * [`founded`]: reads the state and lots of a city the game founded and saved, from the game's own records.
//! * [`flora`]: reads the trees of a source city, moves them into the giant city on its ground, and writes them
//!   where the game plants them when the giant city is founded.
//! * [`state`]: merges the city-wide state (treasury, dates, taxes, ordinances) of the source cities.
//! * [`verify`]: checks the invariants a converted giant city must satisfy.
//! * [`driver`]: runs the stages in order and produces the files and plans the engine applies.
//! * [`build_plan`]: what the game builds when the giant city is first opened, so its founded sources' content is
//!   there again.
//! * [`policy`]: says what happens to every serializable class when a city is transplanted into the giant city.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "every value cast here is a city cell, a region unit, a vertex count or a colour channel, bounded by \
              65 473 (the widest giant city's vertices a side)"
)]

pub mod build_plan;
pub mod compat;
pub mod config_bmp;
pub mod driver;
pub mod feather;
pub mod flora;
pub mod founded;
pub mod fs;
pub mod png;
pub mod policy;
pub mod scan;
pub mod seam;
pub mod source;
pub mod state;
pub mod stitch;
pub mod thumbnail;
pub mod verify;

/// Metres along one side of a city cell.
pub const CELL_METERS: f32 = 16.0;

/// A shift in whole cells, in metres, as `(dx_metres, dz_metres)`.
pub fn cells_to_meters(dx: i32, dz: i32) -> (f32, f32) {
    // Cell offsets stay far below 2^24, so the conversion to `f32` is exact.
    (dx as f32 * CELL_METERS, dz as f32 * CELL_METERS)
}

/// The creation and modification time the converter writes into every DBPF header: a constant, so the same region
/// converts to the same bytes on every machine and target.
pub const DBPF_TIMESTAMP: u32 = 0;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
