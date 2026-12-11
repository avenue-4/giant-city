//! The giant city's region-view pictures are the source cities' own pictures, put together where the region view drew
//! them before the conversion.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::Path;

use avenue_dbpf::dbpf::{DBPF, TGI};

use super::*;
use crate::convert::driver::{ConversionRequest, OutputMode, SourceTile, TileContent, convert};
use crate::convert::fs::StdFs;
use crate::convert::scan::{BlockSpec, RegionTile, plan_block};
use crate::convert::source::write_source_fixture_with_records;
use crate::convert::state::SourceCityState;
use crate::convert::stitch::TileTerrain;

/// The sea level of the retail regions, metres.
const SEA: f32 = 250.0;

/// Decodes a PNG picture record into `0xAARRGGBB` pixels, as the region view reads it.
fn decode(bytes: &[u8]) -> Picture {
    let (width, height, pixels) = crate::convert::png::decode_argb(bytes).expect("a PNG picture");
    Picture { width, height, pixels }
}

/// The image and mask records of the city file at `path`.
fn pictures_of(path: &Path) -> RegionThumbnail {
    let bytes = std::fs::read(path).unwrap();
    let dbpf = DBPF::read(&mut Cursor::new(&bytes)).unwrap();
    let record = |instance| {
        let tgi = TGI { type_id: THUMBNAIL_TYPE, group_id: THUMBNAIL_GROUP, instance_id: instance };
        decode(&dbpf.read_entry(&mut Cursor::new(&bytes), dbpf.get_entry(&tgi).expect("a picture")).unwrap())
    };
    RegionThumbnail { image: record(IMAGE_INSTANCE), mask: record(MASK_INSTANCE) }
}

/// The pictures of a flat city of `units` x `units` region units, as the game would save them: the shape of the
/// converter's own drawing, every covered pixel painted a colour no drawing of terrain makes and that differs from
/// pixel to pixel and from city to city (`seed`).
fn source_pictures(units: i32, seed: u32) -> RegionThumbnail {
    let size = BlockSize::square(units).unwrap();
    let cells = size.cells().0;
    let terrain = TileTerrain::flat(cells, SEA + 20.0);
    let stitched = StitchedTerrain {
        vertices_x: cells + 1,
        vertices_z: cells + 1,
        terrain_type: 0,
        misc_value: 0.0,
        min_height: SEA + 20.0,
        max_height: SEA + 20.0,
        altitudes: terrain.altitudes.clone(),
        flags: terrain.flags.clone(),
        water: Vec::new(),
        conflicts: Vec::new(),
        empty_vertices: 0,
    };
    let mut pictures = render_region_thumbnail(&stitched, size, SEA).unwrap();
    for (i, (p, m)) in pictures.image.pixels.iter_mut().zip(&pictures.mask.pixels).enumerate() {
        if m & 0xff != 0 {
            let i = i as u32;
            *p = 0xff00_0000 | (i.wrapping_mul(2_654_435_761) ^ seed.wrapping_mul(40_503)) & 0x00ff_ffff;
        }
    }
    pictures
}

fn state(name: &str) -> SourceCityState {
    SourceCityState {
        name: name.to_owned(),
        city_serial_number: 1,
        funds: 1000,
        outstanding_bond_principal: 0,
        date: 1000,
        birth_date: 500,
        population: 0,
        taxes: BTreeMap::new(),
        available_ordinances: BTreeSet::new(),
        enacted_ordinances: BTreeSet::new(),
    }
}

/// Each source city's region unit with its pictures.
type Pictures = Vec<((i32, i32), RegionThumbnail)>;

/// A region of four large cities, 2 x 2 (an 8 x 8 block), each saved in `dir` with its own pictures.
fn region_with_pictures(dir: &Path) -> (ConversionRequest, Pictures) {
    let mut tiles = Vec::new();
    let mut sources = Vec::new();
    let mut pictures = Vec::new();
    for (i, (x, y)) in [(0, 0), (4, 0), (0, 4), (4, 4)].into_iter().enumerate() {
        let name = format!("City {i}");
        let path = dir.join(format!("{name}.sc4"));
        let source = SourceTile {
            terrain: TileTerrain::flat(256, SEA + 20.0),
            state: state(&name),
            content: TileContent::default(),
            flora: Vec::new(),
        };
        let picture = source_pictures(4, i as u32 + 1);
        write_source_fixture_with_records(&StdFs, &path, &source, &thumbnail_records(&picture).unwrap()).unwrap();
        tiles.push(RegionTile {
            path,
            name,
            tile_x: x,
            tile_y: y,
            size_x: 4,
            size_y: 4,
            established: true,
            base_elevation: SEA,
            region: "Region".to_owned(),
        });
        sources.push(source);
        pictures.push(((x, y), picture));
    }
    let plan = plan_block(&tiles, BlockSpec::classic(0, 0)).unwrap();
    (ConversionRequest::new(plan, sources, "Giant"), pictures)
}

/// The region view's anchor of a city at region unit `unit` spanning `extent` units: its left corner's column and its
/// front corner's row.
fn anchor(unit: (i32, i32), extent: (i32, i32)) -> (f32, f32) {
    let front = (unit.1 + extent.1) as f32;
    (
        front * X_PER_UNIT_Z + unit.0 as f32 * X_PER_UNIT_X,
        front * Y_PER_UNIT_Z + (unit.0 + extent.0) as f32 * Y_PER_UNIT_X,
    )
}

/// Behaviour: converting four large cities that carry their own region-view pictures gives a giant city whose
/// pictures hold each city's picture unchanged, pixel for pixel, at the place the region view drew it before the
/// conversion (its anchor relative to the giant city's anchor, the bottom-left pixel convention of every city
/// picture): image colours and mask coverage are the source's wherever no city drawn after it covers the pixel.
/// Why: the converter drew the giant city's pictures again from the stitched terrain, so converting a region changed
/// its whole look in the region view (flat painted ground, other colours, no buildings); the player expects the
/// region to look exactly as before, only joined.
#[test]
fn the_giant_pictures_keep_every_source_picture_pixel_for_pixel() {
    let dir = crate::convert::test_support::tempdir().unwrap();
    let out = dir.path().join("out");
    let (req, sources) = region_with_pictures(dir.path());
    let converted = convert(&StdFs, &req, &out, &OutputMode::Isolated).unwrap();
    let giant = pictures_of(&converted.tile_path);
    assert_eq!(giant.image.width, giant.mask.width);
    assert_eq!(giant.image.height, giant.mask.height);

    let giant_anchor = anchor((0, 0), (8, 8));
    // Back to front: the order the region view draws cities in.
    let mut order: Vec<usize> = (0..sources.len()).collect();
    order.sort_by_key(|&i| (sources[i].0.0 + sources[i].0.1, sources[i].0.0));
    let placed: Vec<(usize, usize, &RegionThumbnail)> = order
        .iter()
        .map(|&i| {
            let (unit, pictures) = (&sources[i].0, &sources[i].1);
            let a = anchor(*unit, (4, 4));
            let left = (a.0 - giant_anchor.0).round() as usize;
            let drop = (giant_anchor.1 - a.1).round() as usize;
            (left, giant.image.height - drop - pictures.image.height, pictures)
        })
        .collect();
    let mut kept = 0usize;
    for (k, &(left, top, pictures)) in placed.iter().enumerate() {
        for y in 0..pictures.image.height {
            for x in 0..pictures.image.width {
                let m = pictures.mask.pixel(x, y);
                if m & 0xff != 255 {
                    continue;
                }
                let (gx, gy) = (left + x, top + y);
                let covered_later = placed[k + 1..].iter().any(|&(l, t, p)| {
                    (l..l + p.mask.width).contains(&gx)
                        && (t..t + p.mask.height).contains(&gy)
                        && p.mask.pixel(gx - l, gy - t) & 0xff != 0
                });
                if covered_later {
                    continue;
                }
                assert_eq!(
                    giant.image.pixel(gx, gy),
                    pictures.image.pixel(x, y),
                    "source {k}: image pixel ({x}, {y}) at ({gx}, {gy})"
                );
                assert_eq!(giant.mask.pixel(gx, gy) & 0xff, 255, "source {k}: coverage at ({gx}, {gy})");
                assert_eq!(
                    giant.mask.pixel(gx, gy) >> MASK_GRID_SHIFT & 0xff,
                    m >> MASK_GRID_SHIFT & 0xff,
                    "source {k}: the tile's grid line at ({gx}, {gy})"
                );
                kept += 1;
            }
        }
    }
    assert!(kept > 4 * 40_000, "only {kept} source pixels were checked");
}

/// The pictures drawn from flat terrain for a city of `units` x `units` region units.
fn drawn(units: i32) -> RegionThumbnail {
    let size = BlockSize::square(units).unwrap();
    let cells = size.cells().0;
    let t = TileTerrain::flat(cells, SEA + 20.0);
    let stitched = StitchedTerrain {
        vertices_x: t.vertices_x,
        vertices_z: t.vertices_z,
        terrain_type: 0,
        misc_value: 0.0,
        min_height: SEA + 20.0,
        max_height: SEA + 20.0,
        altitudes: t.altitudes,
        flags: t.flags,
        water: Vec::new(),
        conflicts: Vec::new(),
        empty_vertices: 0,
    };
    render_region_thumbnail(&stitched, size, SEA).unwrap()
}

/// The pixel of a giant city's pictures (`height` rows) where the ground point `unit` (in region units from the city's
/// back corner) shows, `altitude` metres high.
fn ground_pixel(size: BlockSize, height: usize, unit: (f32, f32), altitude: f32) -> (usize, usize) {
    let giant = region_anchor((0, 0), (size.width(), size.height()));
    let x = unit.0 * X_PER_UNIT_X + unit.1 * X_PER_UNIT_Z - giant.0 + 1.0;
    let y = unit.0 * Y_PER_UNIT_X + unit.1 * Y_PER_UNIT_Z - giant.1 + height as f32 - altitude * pixels_per_metre();
    (x.floor() as usize, y.floor() as usize)
}

/// Whether any pixel within `r` pixels of `at` has the mask channel `shift` set.
fn any_near(mask: &Picture, at: (usize, usize), r: usize, shift: u32) -> bool {
    (at.1.saturating_sub(r)..=at.1 + r)
        .flat_map(|y| (at.0.saturating_sub(r)..=at.0 + r).map(move |x| (x, y)))
        .any(|(x, y)| x < mask.width && y < mask.height && mask.pixel(x, y) >> shift & 0xff != 0)
}

/// Behaviour: where four joined cities meet, in the middle of the giant city, the pictures keep the cities' grid
/// lines (the region's tile lines) but no selection outline; along the giant city's own edges the selection outline
/// is there.
/// Why: the player asked for the region to look as before, tile lines included, while the giant city is one city:
/// selecting it outlines the whole city, not each of the tiles it was joined from.
#[test]
fn inner_selection_outlines_go_and_the_tile_lines_stay() {
    let size = BlockSize::CLASSIC;
    let sources: Vec<SourcePictures> = [(0, 0), (4, 0), (0, 4), (4, 4)]
        .into_iter()
        .enumerate()
        .map(|(i, unit)| SourcePictures { unit, extent: (4, 4), pictures: source_pictures(4, i as u32 + 1) })
        .collect();
    let joined = composite_source_pictures(Some(&drawn(8)), size, &sources).unwrap();
    let h = joined.mask.height;
    let middle = ground_pixel(size, h, (4.0, 4.0), SEA + 20.0);
    assert!(any_near(&joined.mask, middle, 2, MASK_GRID_SHIFT), "the tile lines meet at {middle:?}");
    assert!(!any_near(&joined.mask, middle, 6, MASK_SELECTION_SHIFT), "no inner selection outline at {middle:?}");
    for edge in [(0.0, 2.0), (2.0, 0.0), (8.0, 6.0), (6.0, 8.0)] {
        let at = ground_pixel(size, h, edge, SEA + 20.0);
        assert!(any_near(&joined.mask, at, 3, MASK_SELECTION_SHIFT), "the outline along the edge at {edge:?}");
    }
}

/// Behaviour: a region unit no source city covered shows the pictures drawn from the terrain, and the pictures are as
/// large as both; with no source picture at all there is nothing to join (`None`), so the drawn pictures are kept.
/// Why: a block may hold units no city covers (`allow_empty`); they must not be left blank in the region view.
#[test]
fn units_without_a_source_picture_show_the_drawn_terrain() {
    let size = BlockSize::CLASSIC;
    let base = drawn(8);
    assert_eq!(composite_source_pictures(Some(&base), size, &[]), None);
    let only_back = [SourcePictures { unit: (0, 0), extent: (4, 4), pictures: source_pictures(4, 9) }];
    let joined = composite_source_pictures(Some(&base), size, &only_back).unwrap();
    assert!(joined.image.width >= base.image.width && joined.image.height >= base.image.height);
    let top = joined.image.height - base.image.height;
    let front = ground_pixel(size, joined.image.height, (6.0, 6.0), SEA + 20.0);
    assert_eq!(joined.image.pixel(front.0, front.1), base.image.pixel(front.0, front.1 - top), "drawn terrain");
    assert_eq!(joined.mask.pixel(front.0, front.1) & 0xff, 255);
}

/// Behaviour: a partly covered source pixel is mixed with what lies under it by its coverage, and the coverages add
/// up as one picture drawn over another; a fully covered one replaces it; an uncovered one leaves it.
/// Why: the edges of a city's picture are partly covered (its antialiased outline); drawn over the city behind it
/// they must blend as the region view blends them, not cut a hard or dark edge.
#[test]
fn partly_covered_pixels_blend_over_what_lies_under_them() {
    let (mut dst, mut dst_mask) = (0xff00_00ffu32, 0x0000_00ffu32);
    // Half covered, with a line over a quarter of the pixel (the mask's lines are shares of the whole pixel).
    draw_over(&mut dst, &mut dst_mask, 0xffff_0000, 0x0040_0080);
    let [r, g, b] = [dst >> 16 & 0xff, dst >> 8 & 0xff, dst & 0xff];
    assert!((127..=129).contains(&r) && g == 0 && (126..=128).contains(&b), "{dst:08x}");
    assert_eq!(dst_mask & 0xff, 255, "full coverage stays full");
    assert_eq!(dst_mask >> MASK_GRID_SHIFT & 0xff, 0x40, "{dst_mask:08x}");
    let (mut empty, mut empty_mask) = (0u32, 0u32);
    draw_over(&mut empty, &mut empty_mask, 0xff12_3456, 0x0000_0040);
    assert_eq!(empty, 0xff12_3456, "over nothing, the colour is the source's");
    assert_eq!(empty_mask & 0xff, 0x40);
    let (mut kept, mut kept_mask) = (0xff00_ff00u32, 0x00ff_00ffu32);
    draw_over(&mut kept, &mut kept_mask, 0xffff_ffff, 0x0000_ff00);
    assert_eq!((kept, kept_mask), (0xff00_ff00, 0x00ff_00ff), "an uncovered source pixel changes nothing");
    draw_over(&mut kept, &mut kept_mask, 0xff01_0203, 0x0001_02ff);
    assert_eq!((kept, kept_mask), (0xff01_0203, 0x0001_02ff), "a covered one replaces it exactly");
}

/// Behaviour: the pictures a city's save carries read back exactly as written; a save without them, or with an image
/// and a mask of different sizes, has none.
/// Why: the converter takes each source city's pictures from its save, and the region view refuses a pair of
/// different sizes.
#[test]
fn city_pictures_read_back_from_a_save() {
    let pictures = source_pictures(1, 7);
    let mut w = Cursor::new(Vec::new());
    let mut dbpf = avenue_dbpf::dbpf_writer::DBPFWriter::new(crate::convert::DBPF_TIMESTAMP);
    for (tgi, bytes) in thumbnail_records(&pictures).unwrap() {
        dbpf.write_record(&mut w, tgi, &bytes).unwrap();
    }
    dbpf.flush(&mut w, crate::convert::DBPF_TIMESTAMP).unwrap();
    assert_eq!(read_city_pictures_from(&mut Cursor::new(w.into_inner())), Some(pictures.clone()));

    let mut w = Cursor::new(Vec::new());
    let mut dbpf = avenue_dbpf::dbpf_writer::DBPFWriter::new(crate::convert::DBPF_TIMESTAMP);
    let other = source_pictures(2, 7);
    let key = |instance_id| TGI { type_id: THUMBNAIL_TYPE, group_id: THUMBNAIL_GROUP, instance_id };
    dbpf.write_record(&mut w, key(IMAGE_INSTANCE), &pictures.image.to_png().unwrap()).unwrap();
    dbpf.write_record(&mut w, key(MASK_INSTANCE), &other.mask.to_png().unwrap()).unwrap();
    dbpf.flush(&mut w, crate::convert::DBPF_TIMESTAMP).unwrap();
    assert_eq!(read_city_pictures_from(&mut Cursor::new(w.into_inner())), None, "sizes differ");
    assert_eq!(read_city_pictures(&StdFs, Path::new("/nonexistent/city.sc4")), None);
}
