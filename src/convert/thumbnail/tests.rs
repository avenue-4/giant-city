//! The region-view pictures the converter draws for a giant city.

use std::io::Cursor;

use avenue_dbpf::dbpf::{DBPF, TGI};

use super::*;
use crate::convert::fs::StdFs;
use crate::convert::stitch::{GiantTileMeta, WATER_FLOATS, write_unfounded_tile};

/// The sea level of the retail regions, metres.
const SEA: f32 = 250.0;

/// A terrain of a city of `size` whose vertex `(x, z)` lies `altitude(x, z)` metres high, dry.
fn terrain(size: BlockSize, altitude: impl Fn(usize, usize) -> f32) -> StitchedTerrain {
    let (vx, vz) = size.vertices();
    let altitudes: Vec<f32> = (0..vz).flat_map(|z| (0..vx).map(move |x| (x, z))).map(|(x, z)| altitude(x, z)).collect();
    let n = altitudes.len();
    StitchedTerrain {
        vertices_x: vx,
        vertices_z: vz,
        terrain_type: 0,
        misc_value: 0.0,
        min_height: altitudes.iter().copied().fold(f32::INFINITY, f32::min),
        max_height: altitudes.iter().copied().fold(f32::NEG_INFINITY, f32::max),
        altitudes,
        flags: vec![0; n],
        water: vec![[0.0; WATER_FLOATS]; n],
        conflicts: Vec::new(),
        empty_vertices: 0,
    }
}

/// A rectangular city of 3 x 2 region units (192 x 128 cells).
fn three_by_two() -> BlockSize {
    BlockSize::new(3, 2).unwrap()
}

/// Flat dry land 20 metres above the sea.
fn flat_land(size: BlockSize) -> StitchedTerrain {
    terrain(size, |_, _| SEA + 20.0)
}

/// A sea along the city's back-left edge (cells x < 40, 30 metres deep) and land rising into a hill 120 metres high
/// around cell (130, 64).
fn coast_and_hill(size: BlockSize) -> StitchedTerrain {
    terrain(size, |x, z| {
        if x < 40 {
            return SEA - 30.0;
        }
        let (dx, dz) = (x as f32 - 130.0, z as f32 - 64.0);
        SEA + 10.0 + 120.0 * (-(dx * dx + dz * dz) / 900.0).exp()
    })
}

fn channels(p: u32) -> [u32; 3] {
    [p >> 16 & 0xff, p >> 8 & 0xff, p & 0xff]
}

/// The pixel of `picture` under the picture position `at`.
fn pixel_at(picture: &Picture, at: [f32; 2]) -> u32 {
    picture.pixel(at[0].floor() as usize, at[1].floor() as usize)
}

/// The mean and standard deviation of the brightness of the image's pixels the city fully covers and whose colour
/// `keep` accepts.
fn brightness(t: &RegionThumbnail, keep: impl Fn([u32; 3]) -> bool) -> (f64, f64, usize) {
    let values: Vec<f64> = t
        .image
        .pixels
        .iter()
        .zip(&t.mask.pixels)
        .filter(|&(_, &m)| m & 0xff == 255)
        .map(|(&p, _)| channels(p))
        .filter(|&c| keep(c))
        .map(|[r, g, b]| f64::from(r + g + b) / 3.0)
        .collect();
    let n = values.len().max(1) as f64;
    let mean = values.iter().sum::<f64>() / n;
    let var = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n;
    (mean, var.sqrt(), values.len())
}

fn is_water([r, g, b]: [u32; 3]) -> bool {
    b > r + 25 && b > g + 15
}

fn is_grass([r, g, b]: [u32; 3]) -> bool {
    g > r && g > b + 15
}

/// Behaviour: a city of 2 x 2 region units gets pictures 258 pixels wide, its left corner one pixel into the picture
/// and its front corner, at altitude 0, on the picture's bottom edge; 1 x 1 and 4 x 4 cities get 130 and 514 pixels.
/// Why: the game snapshots a city 128, 256 or 512 pixels wide plus one column on each side, and the region view
/// anchors a city's picture by its bottom-left pixel at the city's left corner and front corner (the retail New York
/// cities of 2 x 2 units carry pictures 258 pixels wide).
#[test]
fn the_pictures_have_the_size_and_anchor_of_the_games() {
    for (units, width) in [(1, 130), (2, 258), (4, 514)] {
        let p = ThumbnailProjection::new(BlockSize::square(units).unwrap(), 0.0);
        assert_eq!(p.width, width, "a city of {units} x {units} units");
        assert_eq!(p.height, 64 * units as usize);
    }
    let size = three_by_two();
    let p = ThumbnailProjection::new(size, 25.3);
    let (cx, cz) = size.cells();
    let (cx, cz) = (cx as f32, cz as f32);
    assert!((p.point(0.0, cz, 0.0)[0] - 1.0).abs() < 1e-4, "the left corner is one pixel in");
    assert!((p.point(cx, cz, 0.0)[1] - p.height as f32).abs() < 1e-3, "the front corner is on the bottom edge");
    assert!(p.point(0.0, 0.0, 0.0)[1] >= 25.3, "the back corner leaves room for the ground's rise");
    assert_eq!(p.width, (3.0 * X_PER_UNIT_X - 2.0 * X_PER_UNIT_Z + 2.0).ceil() as usize);
}

/// Behaviour: the picture of a city with a coast and a hill shows blue water where the ground lies under the sea,
/// green land elsewhere, and the hill in relief: the land's brightness varies far more than on flat land, and the
/// picture is taller by the hill's height.
/// Why: the region view showed the converted giant city as a flat green field; its picture must show the converted
/// terrain (its rivers, coast and hills), as the game's pictures of a saved city do.
#[test]
fn the_picture_shows_the_sea_and_the_relief_of_the_terrain() {
    let size = three_by_two();
    let flat = render_region_thumbnail(&flat_land(size), size, SEA).unwrap();
    let hilly_terrain = coast_and_hill(size);
    let hilly = render_region_thumbnail(&hilly_terrain, size, SEA).unwrap();
    let covered = hilly.mask.pixels.iter().filter(|&&m| m & 0xff == 255).count();
    let water = hilly
        .image
        .pixels
        .iter()
        .zip(&hilly.mask.pixels)
        .filter(|&(&p, &m)| m & 0xff == 255 && is_water(channels(p)))
        .count();
    let (_, flat_spread, _) = brightness(&flat, is_grass);
    let (_, hill_spread, grass) = brightness(&hilly, is_grass);
    assert!(water * 10 > covered, "{water} of {covered} pixels show water");
    assert!(grass * 3 > covered, "{grass} of {covered} pixels show grass");
    assert!(
        hill_spread > 2.0 * flat_spread,
        "the land's brightness spreads {hill_spread:.1}, flat land's {flat_spread:.1}"
    );

    // The sea is the water's own blue at a sea vertex; the hill top is land, drawn where its altitude lifts it.
    let p = thumbnail_projection(&hilly_terrain, size, SEA).unwrap();
    assert!(is_water(channels(pixel_at(&hilly.image, p.point(20.0, 64.0, SEA)))));
    let top = p.point(130.0, 64.0, SEA + 130.0);
    assert!(!is_water(channels(pixel_at(&hilly.image, top))));
    assert_eq!(pixel_at(&hilly.mask, top) & 0xff, 255);
    assert!(p.point(130.0, 64.0, SEA + 10.0)[1] - top[1] > 120.0 * pixels_per_metre() - 0.01);
}

/// Behaviour: the picture of a flat city of 3 x 2 region units has no line and no wall at the borders between its
/// units: the colour on a border matches the colour a few cells away, the mask covers it fully, and the grid and
/// selection outlines lie only along the city's four outer edges.
/// Why: the region view drew the giant city as its default unit tile repeated over every region unit, with a grid
/// line and an earth wall at every unit; the giant city is one city and its picture is one seamless tile.
#[test]
fn a_city_of_several_units_is_one_picture_without_unit_seams() {
    let size = three_by_two();
    let t = flat_land(size);
    let pictures = render_region_thumbnail(&t, size, SEA).unwrap();
    let p = thumbnail_projection(&t, size, SEA).unwrap();
    let alt = SEA + 20.0;
    let (cx, cz) = size.cells();
    let mut borders: Vec<([f32; 2], [f32; 2])> = Vec::new();
    for x in [64.0, 128.0] {
        for z in (8..cz - 8).step_by(4) {
            borders.push(([x, z as f32], [x + 6.0, z as f32]));
        }
    }
    for x in (8..cx - 8).step_by(4) {
        borders.push(([x as f32, 64.0], [x as f32, 70.0]));
    }
    for (on, near) in borders {
        let a = pixel_at(&pictures.image, p.point(on[0], on[1], alt));
        let b = pixel_at(&pictures.image, p.point(near[0], near[1], alt));
        let worst = channels(a).iter().zip(channels(b)).map(|(&u, v)| u.abs_diff(v)).max().unwrap();
        assert!(worst <= 12, "a seam at cell {on:?}: {a:08x} beside {b:08x}");
        let m = pixel_at(&pictures.mask, p.point(on[0], on[1], alt));
        assert_eq!(m & 0xff, 255, "the city covers its unit border at cell {on:?}");
        assert_eq!(m >> 8 & 0xffff, 0, "an outline at the unit border at cell {on:?}");
    }

    // Every outline pixel lies along one of the four outer edges.
    let (fx, fz) = (cx as f32, cz as f32);
    let corners = [p.point(0.0, 0.0, alt), p.point(fx, 0.0, alt), p.point(fx, fz, alt), p.point(0.0, fz, alt)];
    let distance = |q: [f32; 2]| {
        (0..4)
            .map(|i| {
                let (a, b) = (corners[i], corners[(i + 1) % 4]);
                let d = [b[0] - a[0], b[1] - a[1]];
                let t = (((q[0] - a[0]) * d[0] + (q[1] - a[1]) * d[1]) / (d[0] * d[0] + d[1] * d[1])).clamp(0.0, 1.0);
                (q[0] - a[0] - d[0] * t).hypot(q[1] - a[1] - d[1] * t)
            })
            .fold(f32::INFINITY, f32::min)
    };
    let mut outline = 0;
    for y in 0..pictures.mask.height {
        for x in 0..pictures.mask.width {
            let m = pictures.mask.pixel(x, y);
            if m >> 8 & 0xffff != 0 {
                outline += 1;
                let d = distance([x as f32 + 0.5, y as f32 + 0.5]);
                assert!(d <= 3.0, "an outline pixel ({x}, {y}) lies {d:.1} pixels from the city's edges");
                assert_ne!(m & 0xff, 0, "an outline pixel ({x}, {y}) outside the city");
            }
        }
    }
    let perimeter: f32 =
        (0..4).map(|i| (corners[(i + 1) % 4][0] - corners[i][0]).hypot(corners[(i + 1) % 4][1] - corners[i][1])).sum();
    assert!(outline as f32 > perimeter, "{outline} outline pixels along a perimeter of {perimeter:.0} pixels");
}

/// Behaviour: the front edges of the picture are one earth skirt from the ground down to altitude 0, which ends on
/// the picture's bottom row at the front corner; the picture is empty above the city's back corner.
/// Why: the game's pictures stand every city on altitude 0, so the region view lines up neighbouring cities, and the
/// skirt is drawn once along the whole city's front edges, not once per unit.
#[test]
fn the_front_skirt_reaches_altitude_zero() {
    let size = three_by_two();
    let t = flat_land(size);
    let pictures = render_region_thumbnail(&t, size, SEA).unwrap();
    let p = thumbnail_projection(&t, size, SEA).unwrap();
    let (cx, cz) = size.cells();
    let front = p.point(cx as f32, cz as f32, 0.0);
    let bottom = pictures.mask.pixel(front[0] as usize, pictures.mask.height - 1);
    assert_ne!(bottom & 0xff, 0, "the skirt covers the bottom row at the front corner");
    let skirt = channels(pictures.image.pixel(front[0] as usize, pictures.mask.height - 2));
    assert!(!is_grass(skirt) && !is_water(skirt), "the skirt is earth, not grass or water: {skirt:?}");
    for (x, z) in [(32.0, cz as f32), (cx as f32, 32.0)] {
        let mid = p.point(x, z, (SEA + 20.0) / 2.0);
        assert_eq!(pixel_at(&pictures.mask, mid) & 0xff, 255, "the skirt covers the front edge below cell ({x}, {z})");
    }
    assert_eq!(pictures.mask.pixel(0, 0), 0, "nothing above the back-left of the city");
    assert_eq!(pictures.image.pixel(0, 0), 0);
}

/// Behaviour: the unfounded giant tile carries the image and the mask as PNG records (stored, not compressed) with
/// their `Temp.png` name records, as the game's own city saves do; the game's image reader decodes both at the
/// projection's size.
/// Why: the region view reads a city's pictures from these records; without them it draws its default unit tile over
/// every unit of the giant city.
#[test]
fn a_written_tile_carries_pictures_the_game_reads() {
    let size = three_by_two();
    let t = coast_and_hill(size);
    let meta = GiantTileMeta {
        tile_x: 0,
        tile_y: 0,
        size,
        name: "Giant".to_owned(),
        base_elevation: SEA,
        host_version: String::new(),
        established: None,
    };
    let mut buf = Cursor::new(Vec::new());
    write_unfounded_tile(&mut buf, &meta, &t).unwrap();
    let bytes = buf.into_inner();
    let dbpf = DBPF::read(&mut Cursor::new(&bytes)).unwrap();
    let p = thumbnail_projection(&t, size, SEA).unwrap();
    for instance in [IMAGE_INSTANCE, MASK_INSTANCE] {
        let key = TGI { type_id: THUMBNAIL_TYPE, group_id: THUMBNAIL_GROUP, instance_id: instance };
        let entry = dbpf.get_entry(&key).unwrap_or_else(|| panic!("no picture record {instance}"));
        assert!(!entry.compressed, "picture {instance} is stored as the game stores it");
        let png = dbpf.read_entry(&mut Cursor::new(&bytes), entry).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let (width, height, _) = crate::convert::png::decode_argb(&png).expect("a PNG reader decodes the picture");
        assert_eq!((width, height), (p.width, p.height));
        let name = TGI { type_id: STRING_RECORD_TYPE, group_id: THUMBNAIL_GROUP, instance_id: instance + 1 };
        let entry = dbpf.get_entry(&name).unwrap_or_else(|| panic!("no name record {}", instance + 1));
        assert_eq!(dbpf.read_entry(&mut Cursor::new(&bytes), entry).unwrap(), b"\x08\x00\x00\x00Temp.png");
    }
}

/// Behaviour: a giant tile whose regional record names a base elevation of 0, as every city of the retail regions
/// does, draws its sea at the game's standard sea level of 250 metres: ground 30 metres below it is water in the
/// written image, ground 10 metres above it is land.
/// Why: the game's terrain tuning sets the sea level of every city to 250 metres whatever the regional record says;
/// drawn at 0 metres, the converted city of a coastal region would show no sea at all.
#[test]
fn a_tile_of_a_retail_region_draws_its_sea_at_the_standard_level() {
    let size = three_by_two();
    let t = coast_and_hill(size);
    let meta = GiantTileMeta {
        tile_x: 0,
        tile_y: 0,
        size,
        name: "Giant".to_owned(),
        base_elevation: 0.0,
        host_version: String::new(),
        established: None,
    };
    let mut buf = Cursor::new(Vec::new());
    write_unfounded_tile(&mut buf, &meta, &t).unwrap();
    let (image, _) = pictures_in(&buf.into_inner()).expect("the tile carries its pictures");
    let p = thumbnail_projection(&t, size, STANDARD_SEA_LEVEL).unwrap();
    assert!(is_water(channels(pixel_at(&image, p.point(20.0, 64.0, SEA)))), "the sea is drawn");
    assert!(!is_water(channels(pixel_at(&image, p.point(100.0, 100.0, SEA + 10.0)))), "the land is not");
    assert_eq!(sea_level_for(0.0), STANDARD_SEA_LEVEL);
    assert_eq!(sea_level_for(180.0), 180.0);
}

/// Behaviour: a picture whose PNG file is larger than 4 999 999 bytes gives no records.
/// Why: the game refuses picture records larger than that; the region view then keeps its default art rather than
/// failing on the city.
#[test]
fn a_picture_larger_than_the_game_reads_is_left_out() {
    let (width, height) = (1200, 1100);
    let mut state = 0x1234_5678u32;
    let pixels = (0..width * height)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        })
        .collect();
    let noise = Picture { width, height, pixels };
    assert!(noise.to_png().unwrap().len() > MAX_PICTURE_BYTES);
    let small = Picture { width: 4, height: 4, pixels: vec![0xff00_ff00; 16] };
    assert!(thumbnail_records(&RegionThumbnail { image: noise.clone(), mask: small.clone() }).is_none());
    assert!(thumbnail_records(&RegionThumbnail { image: small.clone(), mask: noise }).is_none());
    assert_eq!(thumbnail_records(&RegionThumbnail { image: small.clone(), mask: small }).map(|r| r.len()), Some(4));
}

/// The pictures a real city of the region at `AVENUE_REAL_REGION` carries: (image, mask), as `0xAARRGGBB` rows.
fn real_pictures(path: &std::path::Path) -> Option<(Picture, Picture)> {
    pictures_in(&std::fs::read(path).ok()?)
}

/// The pictures the city save `bytes` carries, decoded by a PNG reader: (image, mask), as `0xAARRGGBB`
/// rows.
fn pictures_in(bytes: &[u8]) -> Option<(Picture, Picture)> {
    let dbpf = DBPF::read(&mut Cursor::new(bytes)).ok()?;
    let picture = |instance| -> Option<Picture> {
        let key = TGI { type_id: THUMBNAIL_TYPE, group_id: THUMBNAIL_GROUP, instance_id: instance };
        let png = dbpf.read_entry(&mut Cursor::new(bytes), dbpf.get_entry(&key)?).ok()?;
        let (width, height, pixels) = crate::convert::png::decode_argb(&png)?;
        Some(Picture { width, height, pixels })
    };
    Some((picture(IMAGE_INSTANCE)?, picture(MASK_INSTANCE)?))
}

/// Behaviour: for the real 2 x 2 cities of a retail region, the converter's pictures drawn from a city's own terrain
/// have the size of the pictures the game saved for it (the same width, the height within two pixels) and cover the
/// same pixels: their masks, aligned on the bottom-left pixel as the region view aligns them, agree on at least 95%
/// of the pixels either covers. With `AVENUE_THUMBNAIL_OUT` set, the pictures of the region's whole terrain are written
/// there as PNG files to look at.
/// Why: the giant city's picture stands where the game's pictures of the cities it replaces stood; drawn with
/// another projection, scale or anchor, it would float, shrink or overlap its neighbours.
#[test]
#[ignore = "needs AVENUE_REAL_REGION to name a retail region folder (New York)"]
fn pictures_match_the_games_for_real_cities() {
    let Some(dir) = std::env::var_os("AVENUE_REAL_REGION") else { return };
    let dir = std::path::PathBuf::from(dir);
    let scan = crate::convert::scan::scan_region_dir(&StdFs, &dir).unwrap();
    let medium: Vec<_> = scan.tiles.iter().filter(|t| (t.size_x, t.size_y) == (2, 2)).take(6).collect();
    assert!(!medium.is_empty(), "no 2 x 2 city in {}", dir.display());
    for tile in medium {
        let size = BlockSize::square(2).unwrap();
        let source = crate::convert::stitch::read_tile_terrain(&StdFs, &tile.path).unwrap();
        let t = terrain(size, |x, z| source.altitudes[z * source.vertices_x + x]);
        let t = StitchedTerrain { water: source.water.clone(), ..t };
        let ours = render_region_thumbnail(&t, size, sea_level_for(tile.base_elevation)).unwrap();
        let (image, mask) = real_pictures(&tile.path).expect("the city carries the game's pictures");
        assert_eq!(ours.image.width, image.width, "{}", tile.name);
        assert!(
            ours.image.height.abs_diff(image.height) <= 2,
            "{}: {} rows, the game's {}",
            tile.name,
            ours.image.height,
            image.height
        );
        let (mut both, mut either) = (0usize, 0usize);
        for y in 0..mask.height.min(ours.mask.height) {
            for x in 0..mask.width {
                let theirs = mask.pixel(x, mask.height - 1 - y) & 0xff > 127;
                let mine = ours.mask.pixel(x, ours.mask.height - 1 - y) & 0xff > 127;
                both += usize::from(theirs && mine);
                either += usize::from(theirs || mine);
            }
        }
        let agree = both as f64 / either.max(1) as f64;
        eprintln!(
            "{}: {}x{} vs the game's {}x{}, masks agree on {:.3}",
            tile.name, ours.image.width, ours.image.height, image.width, image.height, agree
        );
        if let Some(out) = std::env::var_os("AVENUE_THUMBNAIL_OUT") {
            let stem = tile.path.file_stem().map(|s| s.to_string_lossy().replace(' ', "_")).unwrap_or_default();
            for (what, picture) in
                [("ours", &ours.image), ("ours_mask", &ours.mask), ("game", &image), ("game_mask", &mask)]
            {
                std::fs::write(
                    std::path::Path::new(&out).join(format!("{stem}_{what}.png")),
                    picture.to_png().unwrap(),
                )
                .unwrap();
            }
        }
        assert!(agree >= 0.95, "{}: the masks agree on only {agree:.3} of the pixels", tile.name);
    }
    if let Some(out) = std::env::var_os("AVENUE_THUMBNAIL_OUT") {
        let out = std::path::PathBuf::from(out);
        let region = crate::convert::config_bmp::region_size_of_file(&StdFs, &dir.join("config.bmp")).unwrap();
        for (name, spec) in [
            ("block_10x6", crate::convert::scan::BlockSpec::new(0, 0, BlockSize::new(10, 6).unwrap())),
            ("whole", crate::convert::scan::BlockSpec::full_region(region)),
        ] {
            let plan = crate::convert::scan::plan_block(&scan.tiles, spec).unwrap();
            let terrains: Vec<_> = plan
                .tiles
                .iter()
                .map(|p| crate::convert::stitch::read_tile_terrain(&StdFs, &p.tile.path).unwrap())
                .collect();
            let stitched = crate::convert::stitch::stitch(&plan, &terrains).unwrap();
            let pictures = render_region_thumbnail(&stitched, spec.size, sea_level_for(plan.base_elevation)).unwrap();
            let image = pictures.image.to_png().unwrap();
            let mask = pictures.mask.to_png().unwrap();
            eprintln!(
                "{name}: {}x{}, image {} bytes, mask {} bytes",
                pictures.image.width,
                pictures.image.height,
                image.len(),
                mask.len()
            );
            std::fs::write(out.join(format!("{name}_image.png")), image).unwrap();
            std::fs::write(out.join(format!("{name}_mask.png")), mask).unwrap();
        }
    }
}
