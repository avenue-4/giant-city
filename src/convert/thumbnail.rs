//! The region-view pictures of a converted city.
//!
//! The region view draws every city from two pictures its save carries, PNG files in records of type
//! [`THUMBNAIL_TYPE`] and group [`THUMBNAIL_GROUP`]:
//!
//! * the image (instance [`IMAGE_INSTANCE`]): the city as the region camera sees it, its ground in relief, its water,
//!   and the earth skirt of its two front edges down to altitude 0;
//! * the mask (instance [`MASK_INSTANCE`]), the same size: its blue channel is how much of each pixel the city covers,
//!   its green channel the two-pixel outline of the city's ground the selection highlight draws, and its red channel
//!   the one-pixel outline the region grid draws. Both outlines run inside the ground, along its four edges only.
//!
//! The game draws these pictures from the city's 3D view when it saves a city. A city the game never saved has none,
//! and the region view then draws its default art instead: the art of one flat unit-sized tile, which a city spanning
//! several region units repeats over every unit, a flat green field with an outline and an earth wall at every unit.
//! The converter therefore draws the giant city's pictures itself, from the stitched terrain, with the projection the
//! region camera uses: one picture of the whole city, with no line or wall between the units it spans.
//!
//! Over that drawing go the pictures the source cities carried in their saves ([`composite_source_pictures`]): each
//! one unchanged, where the region view drew it before the conversion, so the region looks exactly as it did, its
//! tile lines included; the drawing only shows where no source city had a picture.
//!
//! The projection is the region view's: one region unit along the city's x axis moves a ground point
//! [`X_PER_UNIT_X`] pixels right and [`Y_PER_UNIT_X`] down, one unit along z [`X_PER_UNIT_Z`] right (that is, left)
//! and [`Y_PER_UNIT_Z`] down; the camera looks down at 30 degrees, so a metre of altitude lifts a point by the ground
//! scale times the cosine of 30 degrees. The city's left corner sits one pixel into the picture and its front corner,
//! at altitude 0, on the picture's bottom edge, where the region view anchors every city picture.

use std::io::{Cursor, Read, Seek};
use std::path::Path;

use avenue_dbpf::dbpf::{DBPF, TGI};

use crate::convert::fs::RegionFs;
use crate::convert::scan::{BlockSize, CELLS_PER_REGION_CELL};
use crate::convert::stitch::StitchedTerrain;

/// Record type of the region-view pictures: PNG files.
pub const THUMBNAIL_TYPE: u32 = 0x8a24_82b9;
/// Group of the pictures and of the string records that name their file type.
pub const THUMBNAIL_GROUP: u32 = 0x4a24_82bb;
/// Record type of the string records that name each picture's file, at the picture's instance plus one.
pub const STRING_RECORD_TYPE: u32 = 0x2026_960b;
/// Instance of the city's image.
pub const IMAGE_INSTANCE: u32 = 0;
/// Instance of the city's mask.
pub const MASK_INSTANCE: u32 = 2;
/// The largest picture record the game reads, in bytes. A larger picture is not written, and the region view keeps
/// its default art for the city.
pub const MAX_PICTURE_BYTES: usize = 4_999_999;
/// The sea level of every city, in metres: the level the game's shipped terrain tuning sets. The retail regions
/// record a base elevation of 0 for their cities, so the pictures fall back to this level when a city names none.
pub const STANDARD_SEA_LEVEL: f32 = 250.0;

/// The sea level the pictures draw for a city whose regional record names `base_elevation`: that elevation when it
/// is above 0, else [`STANDARD_SEA_LEVEL`].
pub fn sea_level_for(base_elevation: f32) -> f32 {
    if base_elevation > 0.0 { base_elevation } else { STANDARD_SEA_LEVEL }
}

/// The file name the game records for each picture (the temporary file it encodes them through); its extension tells
/// the reader the pictures are PNG files.
pub const PICTURE_FILE_NAME: &str = "Temp.png";

/// Pixels right a step of one region unit along the city's x axis moves a ground point.
pub const X_PER_UNIT_X: f32 = 90.51;
/// Pixels down a step of one region unit along the city's x axis moves a ground point.
pub const Y_PER_UNIT_X: f32 = 18.75;
/// Pixels right (negative: left) a step of one region unit along the city's z axis moves a ground point.
pub const X_PER_UNIT_Z: f32 = -37.49;
/// Pixels down a step of one region unit along the city's z axis moves a ground point.
pub const Y_PER_UNIT_Z: f32 = 45.25;
/// Metres along one side of a region unit (64 cells of 16 metres).
pub const METRES_PER_UNIT: f32 = 1024.0;

/// The mask's channel of the city's coverage (blue).
pub const MASK_COVER_SHIFT: u32 = 0;
/// The mask's channel of the selection outline (green).
pub const MASK_SELECTION_SHIFT: u32 = 8;
/// The mask's channel of the grid outline (red).
pub const MASK_GRID_SHIFT: u32 = 16;

/// Samples per pixel along each axis: the pictures are drawn at twice their size and averaged down, four samples per
/// pixel, as the game averages four shifted renders of the city.
const SAMPLES: usize = 2;
/// How much the shading exaggerates the slopes, so the gentle relief of a whole region still shows at one picture
/// pixel per region-view pixel.
const RELIEF: f32 = 3.0;
/// Half the width of the grid outline and of the selection outline, in pixels. Only the half inside the ground is
/// kept, so the outlines are one and two pixels wide.
const GRID_HALF_WIDTH: f32 = 1.0;
const SELECTION_HALF_WIDTH: f32 = 2.0;

/// Pixels a metre of altitude lifts a point: the ground scale (the length of a unit step, 97.97 pixels per 1024
/// metres) times the cosine of the camera's 30 degree pitch, `sqrt(3) / 2`. Only `sqrt` is used, which IEEE 754
/// rounds exactly, so native and wasm32 builds draw the same pixels.
pub fn pixels_per_metre() -> f32 {
    (X_PER_UNIT_X * X_PER_UNIT_X + X_PER_UNIT_Z * X_PER_UNIT_Z).sqrt() / METRES_PER_UNIT * (3.0f32.sqrt() / 2.0)
}

/// A picture of `width` × `height` pixels, row by row, each pixel `0xAARRGGBB`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    /// Width in pixels.
    pub width: usize,
    /// Height in pixels.
    pub height: usize,
    /// The pixels, row by row, `width * height` of them.
    pub pixels: Vec<u32>,
}

impl Picture {
    /// The pixel at column `x` of row `y`.
    pub fn pixel(&self, x: usize, y: usize) -> u32 {
        self.pixels[y * self.width + x]
    }

    /// The picture as an 8-bit RGBA PNG file, which the game's image reader decodes; `None` for an empty picture.
    pub fn to_png(&self) -> Option<Vec<u8>> {
        crate::convert::png::encode_argb(self.width, self.height, &self.pixels)
    }
}

/// The two region-view pictures of a city, of the same size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegionThumbnail {
    /// The city as the region view draws it.
    pub image: Picture,
    /// How much of each pixel the city covers, with its selection and grid outlines.
    pub mask: Picture,
}

/// Where the region camera shows the points of a city, in the pixels of its pictures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThumbnailProjection {
    /// The city's size in region units along x and along z.
    units: (f32, f32),
    /// Rows above the city's back corner at altitude 0: room for the highest ground.
    top: f32,
    /// Pixels a metre of altitude lifts a point.
    lift: f32,
    /// The pictures' width and height in pixels.
    pub width: usize,
    /// The pictures' height in pixels.
    pub height: usize,
}

impl ThumbnailProjection {
    /// The projection of a city of `size` whose ground rises at most `rise` pixels above its back corner at altitude
    /// 0. The pictures are as wide as the city's ground plus one pixel on each side, and as tall as its ground plus
    /// that rise.
    pub fn new(size: BlockSize, rise: f32) -> Self {
        let units = (size.width() as f32, size.height() as f32);
        let ground = units.0 * Y_PER_UNIT_X + units.1 * Y_PER_UNIT_Z;
        let span = units.0 * X_PER_UNIT_X - units.1 * X_PER_UNIT_Z;
        let height = (rise.max(0.0) + ground).ceil() as usize;
        Self {
            units,
            top: height as f32 - ground,
            lift: pixels_per_metre(),
            width: (span + 2.0).ceil() as usize,
            height,
        }
    }

    /// The picture position (column, row, in pixels, fractional) of the point `x` cells along the city's x axis and
    /// `z` cells along its z axis, `altitude` metres high.
    pub fn point(&self, x: f32, z: f32, altitude: f32) -> [f32; 2] {
        let unit = CELLS_PER_REGION_CELL as f32;
        let (gx, gz) = (x / unit, z / unit);
        [
            1.0 + gx * X_PER_UNIT_X + (gz - self.units.1) * X_PER_UNIT_Z,
            self.top + gx * Y_PER_UNIT_X + gz * Y_PER_UNIT_Z - altitude * self.lift,
        ]
    }
}

/// The colours the pictures are painted with, red, green, blue.
mod palette {
    pub const GRASS_LOW: [f32; 3] = [82.0, 92.0, 54.0];
    pub const GRASS_HIGH: [f32; 3] = [70.0, 80.0, 46.0];
    pub const BEACH: [f32; 3] = [150.0, 140.0, 102.0];
    pub const ROCK: [f32; 3] = [116.0, 106.0, 92.0];
    pub const WATER_SHALLOW: [f32; 3] = [92.0, 118.0, 152.0];
    pub const WATER_DEEP: [f32; 3] = [58.0, 76.0, 130.0];
    /// The earth skirt of the front-left edge (lit) and of the front-right edge (in shade), at the top and at
    /// altitude 0.
    pub const SKIRT_LEFT: [[f32; 3]; 2] = [[112.0, 104.0, 98.0], [78.0, 80.0, 80.0]];
    pub const SKIRT_RIGHT: [[f32; 3]; 2] = [[64.0, 60.0, 58.0], [36.0, 37.0, 38.0]];
    /// The water of a front edge's cross-section, lit and in shade.
    pub const SKIRT_WATER_LEFT: [f32; 3] = [80.0, 100.0, 148.0];
    pub const SKIRT_WATER_RIGHT: [f32; 3] = [60.0, 78.0, 122.0];
}

/// The ground and water of a city, per vertex.
struct Ground<'a> {
    terrain: &'a StitchedTerrain,
    /// Metres of water over each vertex (0 on dry ground).
    depth: Vec<f32>,
}

impl<'a> Ground<'a> {
    /// The ground of `terrain`, with water wherever its water record says so and wherever the ground lies below
    /// `sea_level`.
    fn new(terrain: &'a StitchedTerrain, sea_level: f32) -> Self {
        let depth = (0..terrain.altitudes.len())
            .map(|i| {
                let recorded = terrain.water.get(i).map_or(0.0, |w| w[0]);
                let recorded = if recorded.is_finite() { recorded } else { 0.0 };
                recorded.max(sea_level - terrain.altitudes[i]).max(0.0)
            })
            .collect();
        Self { terrain, depth }
    }

    fn index(&self, x: usize, z: usize) -> usize {
        z * self.terrain.vertices_x + x
    }

    /// The altitude of the ground (under any water) at vertex `(x, z)`, never below 0.
    fn ground(&self, x: usize, z: usize) -> f32 {
        self.terrain.altitudes[self.index(x, z)].max(0.0)
    }

    /// The altitude of the surface at vertex `(x, z)`: the water's when the vertex is under water.
    fn surface(&self, x: usize, z: usize) -> f32 {
        self.ground(x, z) + self.depth[self.index(x, z)]
    }

    /// The colour of the surface at vertex `(x, z)`, shaded by the slope of the ground there.
    fn colour(&self, x: usize, z: usize, sea_level: f32) -> [f32; 3] {
        let depth = self.depth[self.index(x, z)];
        let (vx, vz) = (self.terrain.vertices_x, self.terrain.vertices_z);
        let alt = |x: usize, z: usize| self.ground(x, z);
        let cell = METRES_PER_UNIT / CELLS_PER_REGION_CELL as f32;
        let (x0, x1, z0, z1) = (x.saturating_sub(1), (x + 1).min(vx - 1), z.saturating_sub(1), (z + 1).min(vz - 1));
        let dx = (alt(x1, z) - alt(x0, z)) / (cell * (x1 - x0).max(1) as f32);
        let dz = (alt(x, z1) - alt(x, z0)) / (cell * (z1 - z0).max(1) as f32);
        if depth > 0.0 {
            let deep = smoothstep(2.0, 60.0, depth);
            let water = mix(palette::WATER_SHALLOW, palette::WATER_DEEP, deep);
            // The last metre of water over a beach shows the sand through it.
            return mix(palette::BEACH, water, smoothstep(0.0, 1.5, depth));
        }
        let height = alt(x, z) - sea_level;
        let slope = (dx * dx + dz * dz).sqrt();
        let grass = mix(palette::GRASS_LOW, palette::GRASS_HIGH, smoothstep(20.0, 250.0, height));
        let rocky = mix(grass, palette::ROCK, smoothstep(0.35, 0.8, slope));
        let land = mix(palette::BEACH, rocky, smoothstep(1.0, 6.0, height));
        let grain = grain(x, z);
        scale(land, shade(dx * RELIEF, dz * RELIEF) * grain)
    }
}

/// How bright a surface of slopes `dx` and `dz` (metres up per metre along x and z) is under a sun at the back-left
/// of the region view, high in the sky: 1 for flat ground.
fn shade(dx: f32, dz: f32) -> f32 {
    const SUN: [f32; 3] = [-0.55, 0.78, -0.30];
    let n = [-dx, 1.0, -dz];
    let n_len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    let lit = (n[0] * SUN[0] + n[1] * SUN[1] + n[2] * SUN[2]) / n_len;
    (0.55 + 0.45 * lit.max(0.0) / SUN[1]).clamp(0.35, 1.3)
}

/// A faint, fixed variation of brightness per vertex, the grain of the grass the game's terrain texture shows.
fn grain(x: usize, z: usize) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9e37_79b1) ^ (z as u32).wrapping_mul(0x85eb_ca77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    0.96 + f32::from((h & 0xff) as u8) / 255.0 * 0.08
}

fn smoothstep(lo: f32, hi: f32, v: f32) -> f32 {
    let t = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn scale(c: [f32; 3], k: f32) -> [f32; 3] {
    c.map(|v| v * k)
}

/// A sample: drawn by anything.
const COVERED: u8 = 1;
/// A sample: the city's ground or water surface shows there (not a skirt).
const SURFACE: u8 = 2;
/// A sample: on the grid outline.
const GRID: u8 = 4;
/// A sample: on the selection outline.
const SELECTION: u8 = 8;

/// The pictures drawn at [`SAMPLES`] times their size.
struct Canvas {
    width: usize,
    height: usize,
    colour: Vec<[u8; 3]>,
    flags: Vec<u8>,
}

impl Canvas {
    fn new(width: usize, height: usize) -> Self {
        let (width, height) = (width * SAMPLES, height * SAMPLES);
        Self { width, height, colour: vec![[0; 3]; width * height], flags: vec![0; width * height] }
    }

    /// The sample range `lo..hi` covers, along an axis of `len` samples.
    fn span(lo: f32, hi: f32, len: usize) -> std::ops::Range<usize> {
        let a = lo.floor().max(0.0) as usize;
        let b = (hi.ceil().max(0.0) as usize).min(len);
        a.min(b)..b
    }

    /// Fills the triangle `p` (in picture pixels), its colour mixed from the colours `c` of its corners, and marks
    /// its samples `flags`. What the triangle covers replaces what was drawn there before.
    fn fill(&mut self, p: [[f32; 2]; 3], c: [[f32; 3]; 3], flags: u8) {
        let k = SAMPLES as f32;
        let p = p.map(|q| [q[0] * k, q[1] * k]);
        let edge =
            |a: [f32; 2], b: [f32; 2], s: [f32; 2]| (b[0] - a[0]) * (s[1] - a[1]) - (b[1] - a[1]) * (s[0] - a[0]);
        let area = edge(p[0], p[1], p[2]);
        if area.abs() < 1e-6 {
            return;
        }
        let xs = Self::span(
            p.iter().map(|q| q[0]).fold(f32::INFINITY, f32::min),
            p.iter().map(|q| q[0]).fold(f32::NEG_INFINITY, f32::max),
            self.width,
        );
        let ys = Self::span(
            p.iter().map(|q| q[1]).fold(f32::INFINITY, f32::min),
            p.iter().map(|q| q[1]).fold(f32::NEG_INFINITY, f32::max),
            self.height,
        );
        for y in ys {
            for x in xs.clone() {
                let s = [x as f32 + 0.5, y as f32 + 0.5];
                let w0 = edge(p[1], p[2], s) / area;
                let w1 = edge(p[2], p[0], s) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                    continue;
                }
                let i = y * self.width + x;
                self.colour[i] = std::array::from_fn(|ch| {
                    (c[0][ch] * w0 + c[1][ch] * w1 + c[2][ch] * w2).round().clamp(0.0, 255.0) as u8
                });
                self.flags[i] = (self.flags[i] & !SURFACE) | COVERED | flags;
            }
        }
    }

    /// Fills the quadrilateral `p` (corners in order) as two triangles.
    fn fill_quad(&mut self, p: [[f32; 2]; 4], c: [[f32; 3]; 4], flags: u8) {
        self.fill([p[0], p[1], p[2]], [c[0], c[1], c[2]], flags);
        self.fill([p[0], p[2], p[3]], [c[0], c[2], c[3]], flags);
    }

    /// Marks `flag` on the samples within `half_width` pixels of the segment `a`–`b` (in picture pixels).
    fn stroke(&mut self, a: [f32; 2], b: [f32; 2], half_width: f32, flag: u8) {
        let k = SAMPLES as f32;
        let (a, b, r) = ([a[0] * k, a[1] * k], [b[0] * k, b[1] * k], half_width * k);
        let xs = Self::span(a[0].min(b[0]) - r, a[0].max(b[0]) + r, self.width);
        let ys = Self::span(a[1].min(b[1]) - r, a[1].max(b[1]) + r, self.height);
        let d = [b[0] - a[0], b[1] - a[1]];
        let len2 = (d[0] * d[0] + d[1] * d[1]).max(1e-12);
        for y in ys {
            for x in xs.clone() {
                let s = [x as f32 + 0.5, y as f32 + 0.5];
                let t = (((s[0] - a[0]) * d[0] + (s[1] - a[1]) * d[1]) / len2).clamp(0.0, 1.0);
                let (ex, ey) = (s[0] - (a[0] + d[0] * t), s[1] - (a[1] + d[1] * t));
                if ex * ex + ey * ey <= r * r {
                    self.flags[y * self.width + x] |= flag;
                }
            }
        }
    }

    /// The pictures, each pixel the average of its samples: the image's colour over the covered samples (opaque
    /// where anything covers it), the mask's channels the share of covered samples and of outline samples on the
    /// ground surface.
    fn pictures(&self) -> RegionThumbnail {
        let (width, height) = (self.width / SAMPLES, self.height / SAMPLES);
        let mut image = Vec::with_capacity(width * height);
        let mut mask = Vec::with_capacity(width * height);
        let per_pixel = (SAMPLES * SAMPLES) as u32;
        let level = |n: u32| n * 255 / per_pixel;
        for py in 0..height {
            for px in 0..width {
                let (mut covered, mut grid, mut selection, mut sum) = (0u32, 0u32, 0u32, [0u32; 3]);
                for sy in 0..SAMPLES {
                    for sx in 0..SAMPLES {
                        let i = (py * SAMPLES + sy) * self.width + px * SAMPLES + sx;
                        let f = self.flags[i];
                        if f & COVERED != 0 {
                            covered += 1;
                            for (s, &c) in sum.iter_mut().zip(&self.colour[i]) {
                                *s += u32::from(c);
                            }
                        }
                        if f & SURFACE != 0 {
                            grid += u32::from(f & GRID != 0);
                            selection += u32::from(f & SELECTION != 0);
                        }
                    }
                }
                image.push(if covered == 0 {
                    0
                } else {
                    let [r, g, b] = sum.map(|s| (s + covered / 2) / covered);
                    0xff00_0000 | r << 16 | g << 8 | b
                });
                mask.push(
                    level(grid) << MASK_GRID_SHIFT
                        | level(selection) << MASK_SELECTION_SHIFT
                        | level(covered) << MASK_COVER_SHIFT,
                );
            }
        }
        RegionThumbnail {
            image: Picture { width, height, pixels: image },
            mask: Picture { width, height, pixels: mask },
        }
    }
}

/// The ground of `terrain` for a city of `size`; `None` when the terrain does not have the vertices of a city of that
/// size.
fn ground_of(terrain: &StitchedTerrain, size: BlockSize, sea_level: f32) -> Option<Ground<'_>> {
    let (vx, vz) = size.vertices();
    let fits = (terrain.vertices_x, terrain.vertices_z) == (vx, vz) && terrain.altitudes.len() == vx * vz;
    fits.then(|| Ground::new(terrain, sea_level))
}

/// The projection of the pictures of `ground`, tall enough for its highest point.
fn projection_of(ground: &Ground<'_>, size: BlockSize) -> ThumbnailProjection {
    let (vx, vz) = size.vertices();
    let flat = ThumbnailProjection::new(size, 0.0);
    let mut rise = 0f32;
    for z in 0..vz {
        for x in 0..vx {
            rise = rise.max(flat.top - flat.point(x as f32, z as f32, ground.surface(x, z))[1]);
        }
    }
    ThumbnailProjection::new(size, rise)
}

/// The projection [`render_region_thumbnail`] draws the pictures of a city of `size` with, for the same terrain and
/// sea level; `None` when the terrain does not have the vertices of a city of that size.
pub fn thumbnail_projection(terrain: &StitchedTerrain, size: BlockSize, sea_level: f32) -> Option<ThumbnailProjection> {
    ground_of(terrain, size, sea_level).map(|g| projection_of(&g, size))
}

/// Draws the region-view pictures of a city of `size` with the ground and water of `terrain`, whose sea lies at
/// `sea_level` metres. `None` when the terrain does not have the vertices of a city of that size.
pub fn render_region_thumbnail(terrain: &StitchedTerrain, size: BlockSize, sea_level: f32) -> Option<RegionThumbnail> {
    let (vx, vz) = size.vertices();
    let ground = ground_of(terrain, size, sea_level)?;
    let view = projection_of(&ground, size);
    let mut canvas = Canvas::new(view.width, view.height);
    let at = |x: usize, z: usize, altitude: f32| view.point(x as f32, z as f32, altitude);

    // The ground, back to front: rows of growing z, each of growing x, the nearer triangle of a cell last.
    let colours: Vec<[f32; 3]> =
        (0..vz).flat_map(|z| (0..vx).map(move |x| (x, z))).map(|(x, z)| ground.colour(x, z, sea_level)).collect();
    let colour = |x: usize, z: usize| colours[z * vx + x];
    for z in 0..vz - 1 {
        for x in 0..vx - 1 {
            let corner =
                |dx: usize, dz: usize| (at(x + dx, z + dz, ground.surface(x + dx, z + dz)), colour(x + dx, z + dz));
            let [(a, ca), (b, cb), (c, cc), (d, cd)] = [corner(0, 0), corner(1, 0), corner(1, 1), corner(0, 1)];
            canvas.fill([a, b, c], [ca, cb, cc], SURFACE);
            canvas.fill([a, c, d], [ca, cc, cd], SURFACE);
        }
    }

    // The two front edges' skirts, from the surface down to altitude 0: earth below the ground, water above it.
    let skirt = |canvas: &mut Canvas, edge: &[(usize, usize)], earth: [[f32; 3]; 2], water: [f32; 3]| {
        for pair in edge.windows(2) {
            let [(x0, z0), (x1, z1)] = [pair[0], pair[1]];
            let (g0, g1) = (ground.ground(x0, z0), ground.ground(x1, z1));
            let (s0, s1) = (ground.surface(x0, z0), ground.surface(x1, z1));
            canvas.fill_quad(
                [at(x0, z0, g0), at(x1, z1, g1), at(x1, z1, 0.0), at(x0, z0, 0.0)],
                [earth[0], earth[0], earth[1], earth[1]],
                0,
            );
            if s0 > g0 || s1 > g1 {
                canvas.fill_quad([at(x0, z0, s0), at(x1, z1, s1), at(x1, z1, g1), at(x0, z0, g0)], [water; 4], 0);
            }
        }
    };
    let front_left: Vec<(usize, usize)> = (0..vx).map(|x| (x, vz - 1)).collect();
    let front_right: Vec<(usize, usize)> = (0..vz).map(|z| (vx - 1, z)).collect();
    skirt(&mut canvas, &front_left, palette::SKIRT_LEFT, palette::SKIRT_WATER_LEFT);
    skirt(&mut canvas, &front_right, palette::SKIRT_RIGHT, palette::SKIRT_WATER_RIGHT);

    // The outlines along the ground's four edges.
    let back: Vec<(usize, usize)> = (0..vx).map(|x| (x, 0)).collect();
    let left: Vec<(usize, usize)> = (0..vz).map(|z| (0, z)).collect();
    for edge in [&back, &left, &front_left, &front_right] {
        for pair in edge.windows(2) {
            let [(x0, z0), (x1, z1)] = [pair[0], pair[1]];
            let (a, b) = (at(x0, z0, ground.surface(x0, z0)), at(x1, z1, ground.surface(x1, z1)));
            canvas.stroke(a, b, SELECTION_HALF_WIDTH, SELECTION);
            canvas.stroke(a, b, GRID_HALF_WIDTH, GRID);
        }
    }
    Some(canvas.pictures())
}

impl Picture {
    /// The picture in a PNG file, as the region view reads it; `None` when the file is not a picture.
    pub fn from_png(bytes: &[u8]) -> Option<Self> {
        let (width, height, pixels) = crate::convert::png::decode_argb(bytes)?;
        (width > 0 && height > 0 && pixels.len() == width * height).then_some(Self { width, height, pixels })
    }
}

/// Reads the region-view pictures a city's save carries (the image and the mask, of the same size); `None` when the
/// save has none, a record is larger than the game reads, or the two pictures differ in size.
pub fn read_city_pictures_from<R: Read + Seek>(reader: &mut R) -> Option<RegionThumbnail> {
    let dbpf = DBPF::read(reader).ok()?;
    let mut picture = |instance_id| {
        let tgi = TGI { type_id: THUMBNAIL_TYPE, group_id: THUMBNAIL_GROUP, instance_id };
        let entry = dbpf.get_entry(&tgi)?;
        if entry.size as usize > MAX_PICTURE_BYTES {
            return None;
        }
        Picture::from_png(&dbpf.read_entry(reader, entry).ok()?)
    };
    let image = picture(IMAGE_INSTANCE)?;
    let mask = picture(MASK_INSTANCE)?;
    ((image.width, image.height) == (mask.width, mask.height)).then_some(RegionThumbnail { image, mask })
}

/// [`read_city_pictures_from`] the city file at `path` of `fs`.
pub fn read_city_pictures(fs: &dyn RegionFs, path: &Path) -> Option<RegionThumbnail> {
    read_city_pictures_from(&mut Cursor::new(fs.read(path).ok()?))
}

/// The pictures of one source city of a giant city, and where the city lay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcePictures {
    /// The region unit of the city's back corner, counted from the giant city's.
    pub unit: (i32, i32),
    /// The city's size in region units, along x and along y.
    pub extent: (i32, i32),
    /// The city's region-view pictures.
    pub pictures: RegionThumbnail,
}

/// Where the region view anchors the picture of a city whose back corner is at region unit `unit` and that spans
/// `extent` units: the column of its left corner and the row of its front corner, at altitude 0. A picture's
/// bottom-left pixel sits there.
pub fn region_anchor(unit: (i32, i32), extent: (i32, i32)) -> (f32, f32) {
    let front = (unit.1 + extent.1) as f32;
    (
        front * X_PER_UNIT_Z + unit.0 as f32 * X_PER_UNIT_X,
        front * Y_PER_UNIT_Z + (unit.0 + extent.0) as f32 * Y_PER_UNIT_X,
    )
}

/// How far (pixels) from the whole city's own outline a source city's selection outline is kept.
const OUTER_OUTLINE_BAND: usize = 3;

/// `pixel` with `channel` (a mask shift) read as a level 0..=255.
fn level(pixel: u32, shift: u32) -> u32 {
    pixel >> shift & 0xff
}

/// Draws the pixel `src` of an image, with the mask pixel `src_mask` (its blue channel the coverage), over the
/// pixel `dst` and mask pixel `dst_mask`, as one picture drawn over another: a fully covered source pixel replaces
/// what was there, a partly covered one is mixed with it by its coverage.
fn draw_over(dst: &mut u32, dst_mask: &mut u32, src: u32, src_mask: u32) {
    let sa = level(src_mask, MASK_COVER_SHIFT);
    if sa == 255 {
        (*dst, *dst_mask) = (src, src_mask);
        return;
    }
    if sa == 0 {
        return;
    }
    let da = level(*dst_mask, MASK_COVER_SHIFT);
    let rest = da * (255 - sa);
    // The coverage of both, times 255.
    let out = sa * 255 + rest;
    let mix = |shift: u32| {
        let (s, d) = (level(src, shift), level(*dst, shift));
        (s * sa * 255 + d * rest + out / 2) / out
    };
    *dst = 0xff00_0000 | mix(16) << 16 | mix(8) << 8 | mix(0);
    // The outlines are shares of the whole pixel (already weighed by the coverage): the source's adds to what the
    // pixel behind still shows.
    let over =
        |shift: u32| ((level(src_mask, shift) * 255 + level(*dst_mask, shift) * (255 - sa) + 127) / 255).min(255);
    *dst_mask = over(MASK_GRID_SHIFT) << MASK_GRID_SHIFT
        | over(MASK_SELECTION_SHIFT) << MASK_SELECTION_SHIFT
        | ((out + 127) / 255) << MASK_COVER_SHIFT;
}

/// The pixels within [`OUTER_OUTLINE_BAND`] pixels (along each axis) of a pixel `outline` marks.
fn dilate(outline: &[bool], width: usize, height: usize) -> Vec<bool> {
    let r = OUTER_OUTLINE_BAND;
    let mut rows = vec![false; outline.len()];
    for y in 0..height {
        for x in 0..width {
            let lo = x.saturating_sub(r);
            let hi = (x + r).min(width - 1);
            rows[y * width + x] = outline[y * width + lo..=y * width + hi].iter().any(|&o| o);
        }
    }
    let mut out = vec![false; outline.len()];
    for y in 0..height {
        for x in 0..width {
            out[y * width + x] = (y.saturating_sub(r)..=(y + r).min(height - 1)).any(|yy| rows[yy * width + x]);
        }
    }
    out
}

/// The pictures of a giant city of `size` put together from the pictures its source cities carried, each drawn
/// unchanged where the region view drew it before the conversion, so the region looks the same once joined.
///
/// Every source picture is placed by its anchor ([`region_anchor`]) relative to the giant city's, rounded to a whole
/// pixel: its pixels are copied, never resampled. The cities are drawn in the region view's order, back to front
/// (by the sum of their back corner's units and their size, then from left to right), each over the ones behind it.
/// `base`, the pictures drawn from the stitched terrain ([`render_region_thumbnail`]), lies underneath: it shows
/// wherever no source city has a picture (region units no city covered). The grid outlines of the source cities stay
/// (the region's tile lines); their selection outlines are kept only along the whole city's own outline, the one
/// `base` draws, so selecting the giant city outlines it as one city.
///
/// `None` when no source picture lies inside the city.
pub fn composite_source_pictures(
    base: Option<&RegionThumbnail>,
    size: BlockSize,
    sources: &[SourcePictures],
) -> Option<RegionThumbnail> {
    let giant = region_anchor((0, 0), (size.width(), size.height()));
    let mut placed: Vec<(&SourcePictures, usize, usize)> = sources
        .iter()
        .filter_map(|s| {
            let a = region_anchor(s.unit, s.extent);
            let left = (a.0 - giant.0).round();
            let drop = (giant.1 - a.1).round();
            let inside = s.unit.0 >= 0
                && s.unit.1 >= 0
                && s.unit.0 + s.extent.0 <= size.width()
                && s.unit.1 + s.extent.1 <= size.height();
            (inside && left >= 0.0 && drop >= 0.0).then_some((s, left as usize, drop as usize))
        })
        .collect();
    if placed.is_empty() {
        return None;
    }
    placed.sort_by_key(|(s, _, _)| (s.unit.0 + s.unit.1 + s.extent.0, s.unit.0));
    let base_size = base.map_or((0, 0), |b| (b.image.width, b.image.height));
    let width = placed.iter().map(|(s, left, _)| left + s.pictures.image.width).max().unwrap_or(0).max(base_size.0);
    let height = placed.iter().map(|(s, _, drop)| drop + s.pictures.image.height).max().unwrap_or(0).max(base_size.1);
    let mut image = vec![0u32; width * height];
    let mut mask = vec![0u32; width * height];
    let mut outline = vec![false; width * height];
    if let Some(base) = base {
        let top = height - base_size.1;
        for y in 0..base_size.1 {
            for x in 0..base_size.0 {
                let i = (top + y) * width + x;
                image[i] = base.image.pixel(x, y);
                mask[i] = base.mask.pixel(x, y);
                outline[i] = level(mask[i], MASK_SELECTION_SHIFT) != 0;
            }
        }
    }
    for (source, left, drop) in &placed {
        let (img, msk) = (&source.pictures.image, &source.pictures.mask);
        let top = height - drop - img.height;
        for y in 0..img.height {
            for x in 0..img.width {
                let i = (top + y) * width + left + x;
                draw_over(&mut image[i], &mut mask[i], img.pixel(x, y), msk.pixel(x, y));
            }
        }
    }
    // Only the whole city's outline is selected: inner selection outlines (between two source cities) go.
    if base.is_some() {
        let keep = dilate(&outline, width, height);
        for (m, keep) in mask.iter_mut().zip(keep) {
            if !keep {
                *m &= !(0xff << MASK_SELECTION_SHIFT);
            }
        }
    }
    Some(RegionThumbnail {
        image: Picture { width, height, pixels: image },
        mask: Picture { width, height, pixels: mask },
    })
}

/// A string record naming a picture's file: its length, then its bytes.
fn file_name_record() -> Vec<u8> {
    let mut body = (PICTURE_FILE_NAME.len() as u32).to_le_bytes().to_vec();
    body.extend_from_slice(PICTURE_FILE_NAME.as_bytes());
    body
}

/// The records that carry `thumbnail` in a city's save, as the game writes them: the image and its file name, then
/// the mask and its file name. `None` when a picture cannot be encoded or is larger than the game reads
/// ([`MAX_PICTURE_BYTES`]).
pub fn thumbnail_records(thumbnail: &RegionThumbnail) -> Option<Vec<(TGI, Vec<u8>)>> {
    let key = |type_id, instance_id| TGI { type_id, group_id: THUMBNAIL_GROUP, instance_id };
    let image = thumbnail.image.to_png()?;
    let mask = thumbnail.mask.to_png()?;
    if image.len() > MAX_PICTURE_BYTES || mask.len() > MAX_PICTURE_BYTES {
        return None;
    }
    Some(vec![
        (key(THUMBNAIL_TYPE, IMAGE_INSTANCE), image),
        (key(STRING_RECORD_TYPE, IMAGE_INSTANCE + 1), file_name_record()),
        (key(THUMBNAIL_TYPE, MASK_INSTANCE), mask),
        (key(STRING_RECORD_TYPE, MASK_INSTANCE + 1), file_name_record()),
    ])
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_composite;
