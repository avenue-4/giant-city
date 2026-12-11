//! The region's `config.bmp`: one pixel per region unit, saying where each city sits and how large it is.
//!
//! The original game reads a pixel with exactly one channel at 255 as the top-left corner of a square city (red
//! 1×1, green 2×2, blue 4×4 units) and skips every other colour. A block that becomes one city is painted as follows:
//!
//! * a square of 1, 2 or 4 units, a size the original game has, gets the original's colour;
//! * the classic 8×8 block keeps the encoding the region reads with the `giant_city` mod on: all 64 pixels white
//!   (all three channels at 255);
//! * every other size is a rectangle whose pixels all have exactly two channels at 255, so the original game, and
//!   the region with the mod off, skip each of them:
//!   - the top-left pixel is the anchor, magenta `(255, f, 255)`, where `f` is 0, or [`ANCHOR_ENDS_ROW`] when the
//!     block is one unit wide, or [`ANCHOR_ENDS_COLUMN`] when it is one unit tall;
//!   - the last pixel of the top row ([`ROW_END`]) closes the row;
//!   - the last pixel of the left column ([`COLUMN_END`]) closes the column;
//!   - every other pixel is [`BODY`].
//!
//!   A reader finds the anchor, walks right to the row end for the width and down to the column end for the height.
//!   The walk never leaves the block, so two giant cities side by side never run into each other, whatever their
//!   sizes. [`read_locations`] decodes all three encodings.

use std::fmt;
use std::io;
use std::path::Path;

use crate::convert::fs::RegionFs;
use crate::convert::scan::BlockSize;

/// An RGB colour.
pub type Rgb = [u8; 3];

/// A 1×1 city in the original game.
pub const RED: Rgb = [255, 0, 0];
/// A 2×2 city in the original game.
pub const GREEN: Rgb = [0, 255, 0];
/// A 4×4 city in the original game.
pub const BLUE: Rgb = [0, 0, 255];
/// Every pixel of the classic 8×8 giant city.
pub const WHITE: Rgb = [255, 255, 255];
/// The top-left pixel of a giant city of any other size, before its flags.
pub const ANCHOR: Rgb = [255, 0, 255];
/// Anchor flag: the block is one unit wide, so the anchor also ends the top row.
pub const ANCHOR_ENDS_ROW: u8 = 0x40;
/// Anchor flag: the block is one unit tall, so the anchor also ends the left column.
pub const ANCHOR_ENDS_COLUMN: u8 = 0x80;
/// The last pixel of a giant city's top row.
pub const ROW_END: Rgb = [0, 255, 255];
/// The last pixel of a giant city's left column.
pub const COLUMN_END: Rgb = [128, 255, 255];
/// Every other pixel of a giant city.
pub const BODY: Rgb = [255, 255, 0];

/// Why a `config.bmp` could not be read or painted.
#[derive(Debug)]
pub enum BmpError {
    /// The file is not a bitmap format this tool reads; the text says why.
    Unsupported(&'static str),
    /// The block lies outside the bitmap.
    OutsideBitmap {
        /// The bitmap's width in pixels (region units).
        width: i32,
        /// The bitmap's height in pixels (region units).
        height: i32,
    },
    /// The region is larger than a giant city may be.
    RegionTooLarge {
        /// The region's width in region units.
        width: i32,
        /// The region's height in region units.
        height: i32,
    },
    /// The bitmap could not be read or written.
    Io(io::Error),
}

impl fmt::Display for BmpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(inner) => write!(f, "not a bitmap this tool understands: {inner}"),
            Self::OutsideBitmap { width, height } => write!(f, "the block lies outside the {width}x{height} bitmap"),
            Self::RegionTooLarge { width, height } => {
                write!(f, "a region of {width}x{height} units is larger than a giant city may be")
            }
            Self::Io(inner) => write!(f, "I/O error: {inner}"),
        }
    }
}

impl std::error::Error for BmpError {}

impl From<io::Error> for BmpError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Where one city sits in a `config.bmp`, in region units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CityLocation {
    /// Region unit of the city's top-left corner, along x.
    pub x: i32,
    /// Region unit of the city's top-left corner, along y.
    pub y: i32,
    /// The city's size in region units.
    pub size: BlockSize,
}

/// The colour of the pixel `(dx, dy)` of a block of `size` painted as one city (see the module documentation).
pub fn block_colour(size: BlockSize, dx: i32, dy: i32) -> Rgb {
    if size == BlockSize::CLASSIC {
        return WHITE;
    }
    if size.is_vanilla() {
        return match size.width() {
            1 => RED,
            2 => GREEN,
            _ => BLUE,
        };
    }
    let (w, h) = (size.width(), size.height());
    match (dx, dy) {
        (0, 0) => {
            let mut flags = 0;
            if w == 1 {
                flags |= ANCHOR_ENDS_ROW;
            }
            if h == 1 {
                flags |= ANCHOR_ENDS_COLUMN;
            }
            [ANCHOR[0], flags, ANCHOR[2]]
        }
        (x, 0) if x == w - 1 => ROW_END,
        (0, y) if y == h - 1 => COLUMN_END,
        _ => BODY,
    }
}

/// The distinct colours a block of `size` is painted with. The top row, the left column and the pixel `(1, 1)`
/// hold every colour a block uses.
pub fn block_colours(size: BlockSize) -> Vec<Rgb> {
    let (w, h) = (size.width(), size.height());
    let row = (0..w).map(|x| (x, 0));
    let column = (1..h).map(|y| (0, y));
    let inner = (w > 1 && h > 1).then_some((1, 1));
    let mut colours: Vec<Rgb> = Vec::new();
    for (dx, dy) in row.chain(column).chain(inner) {
        let c = block_colour(size, dx, dy);
        if !colours.contains(&c) {
            colours.push(c);
        }
    }
    colours
}

fn is_anchor(c: Rgb) -> bool {
    c[0] == ANCHOR[0] && c[2] == ANCHOR[2] && c[1] & !(ANCHOR_ENDS_ROW | ANCHOR_ENDS_COLUMN) == 0
}

fn put_u16(o: &mut Vec<u8>, v: u16) {
    o.extend_from_slice(&v.to_le_bytes());
}
fn put_u32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_le_bytes());
}

/// A 24-bit bottom-up bitmap of `width` × `height` pixels whose colours come from `pixel(x, y)`, `y = 0` being the
/// top row.
fn encode_bmp24(width: u32, height: u32, pixel: impl Fn(i32, i32) -> Rgb) -> Vec<u8> {
    let row = (width * 3).next_multiple_of(4);
    let image = row * height;
    let mut o = Vec::with_capacity(54 + image as usize);
    o.extend_from_slice(b"BM");
    put_u32(&mut o, 54 + image);
    put_u32(&mut o, 0);
    put_u32(&mut o, 54);
    put_u32(&mut o, 40);
    put_u32(&mut o, width);
    put_u32(&mut o, height);
    put_u16(&mut o, 1);
    put_u16(&mut o, 24);
    put_u32(&mut o, 0);
    put_u32(&mut o, image);
    put_u32(&mut o, 2835);
    put_u32(&mut o, 2835);
    put_u32(&mut o, 0);
    put_u32(&mut o, 0);
    for stored in 0..height {
        let y = (height - 1 - stored) as i32;
        for x in 0..width as i32 {
            let [r, g, b] = pixel(x, y);
            o.extend_from_slice(&[b, g, r]);
        }
        o.resize(o.len() + (row - width * 3) as usize, 0);
    }
    o
}

/// The `config.bmp` of a region that holds only a city of `size`: a bitmap of exactly the block, painted as one
/// city. The classic 8×8 block gives 8×8 white pixels, which the region reads as one city of size class 3.
pub fn giant_config_bmp(size: BlockSize) -> Vec<u8> {
    encode_bmp24(size.width() as u32, size.height() as u32, |x, y| block_colour(size, x, y))
}

/// Writes [`giant_config_bmp`] to `path` of `fs`.
pub fn write_giant_config_bmp(fs: &dyn RegionFs, path: &Path, size: BlockSize) -> io::Result<()> {
    fs.write(path, &giant_config_bmp(size))
}

/// How the pixels of a bitmap are stored.
enum Format {
    /// One palette index per pixel; the palette is `[r, g, b]` per entry.
    Indexed(Vec<Rgb>),
    /// Blue, green, red.
    Bgr24,
    /// Blue, green, red, unused.
    Bgrx32,
    /// 32 bits per pixel, each channel 8 bits wide at the given shift.
    Masked32 { shifts: [u32; 3], keep: u32 },
}

/// A parsed bitmap header and where its pixels lie.
struct Bitmap {
    width: i32,
    height: i32,
    bottom_up: bool,
    pixels: usize,
    row_bytes: usize,
    bytes_per_pixel: usize,
    format: Format,
}

impl Bitmap {
    /// Parses an uncompressed 8, 24 or 32 bits per pixel bitmap (32 bits also with 8-bit channel masks).
    fn parse(bmp: &[u8]) -> Result<Self, BmpError> {
        let bad = || BmpError::Unsupported("truncated or damaged header");
        let u32_at = |o: usize| bmp.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        if bmp.get(..2) != Some(b"BM") {
            return Err(BmpError::Unsupported("missing BM signature"));
        }
        let pixels = u32_at(10).ok_or_else(bad)? as usize;
        let header = u32_at(14).ok_or_else(bad)? as usize;
        if header < 40 {
            return Err(BmpError::Unsupported("old bitmap header"));
        }
        let width = u32_at(18).ok_or_else(bad)?.cast_signed();
        let raw_height = u32_at(22).ok_or_else(bad)?.cast_signed();
        let bits = bmp.get(28..30).map(|b| u16::from_le_bytes([b[0], b[1]])).ok_or_else(bad)?;
        let compression = u32_at(30).ok_or_else(bad)?;
        if compression != 0 && !(compression == 3 && bits == 32) {
            return Err(BmpError::Unsupported("compressed bitmap"));
        }
        let height = raw_height.checked_abs().ok_or_else(bad)?;
        if width <= 0 || height == 0 {
            return Err(BmpError::OutsideBitmap { width, height });
        }
        let format = match (bits, compression) {
            (8, _) => {
                // No colour count means the full 256-entry palette.
                let colours = match u32_at(46).unwrap_or(0) as usize {
                    0 => 256,
                    n => n.min(256),
                };
                let palette =
                    bmp.get(14 + header..14 + header + colours * 4).ok_or(BmpError::Unsupported("missing palette"))?;
                Format::Indexed(palette.as_chunks::<4>().0.iter().map(|c| [c[2], c[1], c[0]]).collect())
            }
            (24, _) => Format::Bgr24,
            (32, 0) => Format::Bgrx32,
            (32, _) => {
                let masks = [u32_at(54).ok_or_else(bad)?, u32_at(58).ok_or_else(bad)?, u32_at(62).ok_or_else(bad)?];
                if masks.iter().any(|m| m.count_ones() != 8 || (m >> m.trailing_zeros()) != 0xff) {
                    return Err(BmpError::Unsupported("pixel masks"));
                }
                Format::Masked32 { shifts: masks.map(u32::trailing_zeros), keep: !(masks[0] | masks[1] | masks[2]) }
            }
            _ => return Err(BmpError::Unsupported("pixel format")),
        };
        let row_bytes = (width as usize * usize::from(bits)).div_ceil(32) * 4;
        let needed = row_bytes.checked_mul(height as usize).and_then(|n| n.checked_add(pixels));
        if needed.is_none_or(|n| n > bmp.len()) {
            return Err(BmpError::Unsupported("short pixel data"));
        }
        Ok(Self {
            width,
            height,
            bottom_up: raw_height > 0,
            pixels,
            row_bytes,
            bytes_per_pixel: usize::from(bits) / 8,
            format,
        })
    }

    /// Byte offset of pixel `(x, y)`, `y = 0` being the top row.
    fn offset(&self, x: i32, y: i32) -> usize {
        let row = if self.bottom_up { self.height - 1 - y } else { y } as usize;
        self.pixels + row * self.row_bytes + x as usize * self.bytes_per_pixel
    }

    /// The colour of pixel `(x, y)`; a palette index past the palette reads as black.
    fn get(&self, bmp: &[u8], x: i32, y: i32) -> Rgb {
        let at = self.offset(x, y);
        match &self.format {
            Format::Indexed(palette) => palette.get(usize::from(bmp[at])).copied().unwrap_or([0, 0, 0]),
            Format::Bgr24 | Format::Bgrx32 => [bmp[at + 2], bmp[at + 1], bmp[at]],
            Format::Masked32 { shifts, .. } => {
                let v = u32::from_le_bytes([bmp[at], bmp[at + 1], bmp[at + 2], bmp[at + 3]]);
                shifts.map(|s| (v >> s) as u8)
            }
        }
    }
}

/// The size of the region a `config.bmp` describes, in region units (one pixel each).
pub fn region_size(bmp: &[u8]) -> Result<BlockSize, BmpError> {
    let b = Bitmap::parse(bmp)?;
    BlockSize::new(b.width, b.height).map_err(|_| BmpError::RegionTooLarge { width: b.width, height: b.height })
}

/// The size of the region whose `config.bmp` is at `path` of `fs`.
pub fn region_size_of_file(fs: &dyn RegionFs, path: &Path) -> Result<BlockSize, BmpError> {
    region_size(&fs.read(path)?)
}

/// Paints the block of `size` at `(origin_x, origin_y)` as one city in a `config.bmp` (uncompressed, 8, 24 or 32
/// bits a pixel) and keeps every other pixel. An 8-bit bitmap whose palette lacks one of the block's colours is
/// rewritten as a 24-bit bitmap with the same pixels, which the game reads the same way.
pub fn paint_block(bmp: &[u8], origin_x: i32, origin_y: i32, size: BlockSize) -> Result<Vec<u8>, BmpError> {
    let b = Bitmap::parse(bmp)?;
    let fits = |origin: i32, side: i32, limit: i32| origin >= 0 && i64::from(origin) + i64::from(side) <= limit.into();
    if !fits(origin_x, size.width(), b.width) || !fits(origin_y, size.height(), b.height) {
        return Err(BmpError::OutsideBitmap { width: b.width, height: b.height });
    }
    if let Format::Indexed(palette) = &b.format
        && !block_colours(size).iter().all(|c| palette.contains(c))
    {
        let rgb = encode_bmp24(b.width as u32, b.height as u32, |x, y| b.get(bmp, x, y));
        return paint_block(&rgb, origin_x, origin_y, size);
    }
    let mut out = bmp.to_vec();
    for dy in 0..size.height() {
        for dx in 0..size.width() {
            let colour = block_colour(size, dx, dy);
            let at = b.offset(origin_x + dx, origin_y + dy);
            let [r, g, bl] = colour;
            match &b.format {
                Format::Indexed(palette) => {
                    let index = palette.iter().position(|c| *c == colour).unwrap_or(0);
                    out[at] = u8::try_from(index).unwrap_or(0);
                }
                Format::Bgr24 | Format::Bgrx32 => out[at..at + 3].copy_from_slice(&[bl, g, r]),
                Format::Masked32 { shifts, keep } => {
                    let old = u32::from_le_bytes([out[at], out[at + 1], out[at + 2], out[at + 3]]);
                    let v = (old & keep)
                        | (u32::from(r) << shifts[0])
                        | (u32::from(g) << shifts[1])
                        | (u32::from(bl) << shifts[2]);
                    out[at..at + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
        }
    }
    Ok(out)
}

/// Reads every city location of a `config.bmp`, scanning row by row like the region does: a pixel already claimed
/// by a city is skipped, an original colour claims its square, white claims the classic 8×8 block, and an anchor
/// claims the rectangle its row and column ends close. A location that would stick out of the bitmap, and an anchor
/// whose row or column is not closed, are not cities.
pub fn read_locations(bmp: &[u8]) -> Result<Vec<CityLocation>, BmpError> {
    let b = Bitmap::parse(bmp)?;
    let (w, h) = (b.width, b.height);
    let at = |x: i32, y: i32| b.get(bmp, x, y);
    let mut used = vec![false; w as usize * h as usize];
    let mut out = Vec::new();
    for y in 0..h {
        for x in 0..w {
            if used[(y * w + x) as usize] {
                continue;
            }
            let c = at(x, y);
            let size = match c.map(|v| v == 255) {
                [true, false, false] => BlockSize::square(1).ok(),
                [false, true, false] => BlockSize::square(2).ok(),
                [false, false, true] => BlockSize::square(4).ok(),
                [true, true, true] => Some(BlockSize::CLASSIC),
                _ if is_anchor(c) => {
                    let walk = |ends_here: bool, step: (i32, i32), end: Rgb| -> Option<i32> {
                        if ends_here {
                            return Some(1);
                        }
                        let (mut px, mut py, mut n) = (x + step.0, y + step.1, 2);
                        while px < w && py < h {
                            match at(px, py) {
                                p if p == end => return Some(n),
                                BODY => (px, py, n) = (px + step.0, py + step.1, n + 1),
                                _ => return None,
                            }
                        }
                        None
                    };
                    let width = walk(c[1] & ANCHOR_ENDS_ROW != 0, (1, 0), ROW_END);
                    let height = walk(c[1] & ANCHOR_ENDS_COLUMN != 0, (0, 1), COLUMN_END);
                    width.zip(height).and_then(|(sw, sh)| BlockSize::new(sw, sh).ok())
                }
                _ => None,
            };
            let Some(size) = size else { continue };
            if x + size.width() > w || y + size.height() > h {
                continue;
            }
            for cy in y..y + size.height() {
                used[(cy * w + x) as usize..(cy * w + x + size.width()) as usize].fill(true);
            }
            out.push(CityLocation { x, y, size });
        }
    }
    Ok(out)
}
