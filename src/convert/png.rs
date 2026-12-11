//! A small, std-only PNG encoder and decoder for the region-view pictures.
//!
//! The encoder writes 8-bit RGBA, non-interlaced images: every row takes the PNG filter with the smallest sum of
//! absolute differences, and the zlib stream is made of LZ77 + DEFLATE blocks coded with dynamic Huffman codes (or
//! fixed codes, or stored bytes, whichever is smallest). The output is the same on every target.
//!
//! The decoder reads 8- and 16-bit gray, RGB, palette, gray + alpha and RGBA images without interlacing, checks every
//! chunk CRC and the zlib Adler-32, and never allocates more than the image header justifies.

const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
/// The largest picture the decoder accepts, in pixels.
const MAX_PIXELS: usize = 64 << 20;
/// The size of the IDAT chunks the encoder writes.
const IDAT_CHUNK: usize = 1 << 20;
/// The largest output one byte of DEFLATE data can expand to (a 258-byte match in under two bits), with margin.
const MAX_INFLATE_RATIO: usize = 1032;

const WINDOW: usize = 1 << 15;
const HASH_BITS: u32 = 15;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const MAX_CHAIN: usize = 128;
/// A match at least this long is taken without looking one byte ahead for a longer one.
const LAZY_LIMIT: usize = 32;
/// A three-byte match farther than this costs more than three literals.
const FAR_MIN_MATCH: usize = 4096;
const BLOCK_SYMBOLS: usize = 1 << 16;
const NONE: usize = usize::MAX;

const LEN_BASE: [usize; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u32; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [usize; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u32; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
/// The order in which a dynamic block header lists the code-length code lengths.
const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

const CRC_TABLE: [u32; 256] = crc_table();

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut n = 0u32;
    while n < 256 {
        let mut c = n;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[n as usize] = c;
        n += 1;
    }
    table
}

/// Feeds `bytes` into a running CRC-32 register (start with `!0`, finish with `!`).
fn crc_update(crc: u32, bytes: &[u8]) -> u32 {
    bytes.iter().fold(crc, |c, &b| CRC_TABLE[usize::from(c.to_le_bytes()[0] ^ b)] ^ (c >> 8))
}

fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    // 5552 bytes is the longest run whose sums cannot overflow before the modulo.
    for block in bytes.chunks(5552) {
        for &x in block {
            a += u32::from(x);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

/// The PNG filter predictor of `kind` for a byte with left `a`, up `b` and upper-left `c` neighbours.
fn predict(kind: u8, a: u8, b: u8, c: u8) -> u8 {
    match kind {
        1 => a,
        2 => b,
        3 => (a >> 1) + (b >> 1) + (a & b & 1),
        4 => {
            let p = i16::from(a) + i16::from(b) - i16::from(c);
            let (pa, pb, pc) = ((p - i16::from(a)).abs(), (p - i16::from(b)).abs(), (p - i16::from(c)).abs());
            if pa <= pb && pa <= pc {
                a
            } else if pb <= pc {
                b
            } else {
                c
            }
        }
        _ => 0,
    }
}

fn push_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).expect("PNG chunks are far below 4 GiB");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&(!crc_update(crc_update(!0, &kind), data)).to_be_bytes());
}

/// Encodes `pixels` (row by row, `width * height` entries, each `0xAARRGGBB`) as an 8-bit RGBA, non-interlaced PNG.
/// `None` when width or height is 0, exceeds `i32::MAX`, or `pixels.len() != width * height`.
pub fn encode_argb(width: usize, height: usize, pixels: &[u32]) -> Option<Vec<u8>> {
    let w32 = u32::try_from(width).ok().filter(|&w| w > 0 && i32::try_from(w).is_ok())?;
    let h32 = u32::try_from(height).ok().filter(|&h| h > 0 && i32::try_from(h).is_ok())?;
    if width.checked_mul(height)? != pixels.len() {
        return None;
    }
    let stride = width.checked_mul(4)?;
    let mut filtered = Vec::with_capacity(height.checked_mul(stride.checked_add(1)?)?);
    let (mut prev, mut cur) = (vec![0u8; stride], vec![0u8; stride]);
    let mut candidates = [(); 5].map(|()| vec![0u8; stride]);
    for row in pixels.chunks_exact(width) {
        for (dst, px) in cur.as_chunks_mut::<4>().0.iter_mut().zip(row) {
            let [a, r, g, b] = px.to_be_bytes();
            dst.copy_from_slice(&[r, g, b, a]);
        }
        let mut best = (u64::MAX, 0u8);
        for (kind, out) in (0u8..).zip(candidates.iter_mut()) {
            for i in 0..stride {
                let (a, c) = if i >= 4 { (cur[i - 4], prev[i - 4]) } else { (0, 0) };
                out[i] = cur[i].wrapping_sub(predict(kind, a, prev[i], c));
            }
            let score = out.iter().map(|&v| u64::from(i8::from_ne_bytes([v]).unsigned_abs())).sum::<u64>();
            if score < best.0 {
                best = (score, kind);
            }
        }
        filtered.push(best.1);
        filtered.extend_from_slice(&candidates[usize::from(best.1)]);
        std::mem::swap(&mut prev, &mut cur);
    }
    let zlib = zlib_compress(&filtered);

    let mut ihdr = [0u8; 13];
    ihdr[..4].copy_from_slice(&w32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h32.to_be_bytes());
    ihdr[8..].copy_from_slice(&[8, 6, 0, 0, 0]);
    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&SIGNATURE);
    push_chunk(&mut png, *b"IHDR", &ihdr);
    for part in zlib.chunks(IDAT_CHUNK) {
        push_chunk(&mut png, *b"IDAT", part);
    }
    push_chunk(&mut png, *b"IEND", &[]);
    Some(png)
}

/// Writes bits least-significant first, as DEFLATE packs them.
struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    count: u32,
}

impl BitWriter {
    fn put(&mut self, value: u64, bits: u32) {
        self.acc |= value << self.count;
        self.count += bits;
        while self.count >= 8 {
            self.out.push(self.acc.to_le_bytes()[0]);
            self.acc >>= 8;
            self.count -= 8;
        }
    }

    fn put_usize(&mut self, value: usize, bits: u32) {
        self.put(value as u64, bits);
    }

    fn align(&mut self) {
        if self.count > 0 {
            self.put(0, 8 - self.count);
        }
    }
}

/// One LZ77 symbol: a literal byte (`dist == 0`, `len` is the byte) or a back-reference.
#[derive(Clone, Copy)]
struct Token {
    len: usize,
    dist: usize,
}

/// A hash-chain index of the three-byte prefixes seen in the last window.
struct Matcher<'a> {
    data: &'a [u8],
    head: Vec<usize>,
    prev: Vec<usize>,
}

impl Matcher<'_> {
    fn hash(&self, i: usize) -> usize {
        let v = (u32::from(self.data[i]) << 16) | (u32::from(self.data[i + 1]) << 8) | u32::from(self.data[i + 2]);
        (v.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
    }

    fn insert(&mut self, i: usize) {
        if i + MIN_MATCH <= self.data.len() {
            let h = self.hash(i);
            self.prev[i % WINDOW] = self.head[h];
            self.head[h] = i;
        }
    }

    /// The longest match for the bytes at `i` as `(length, distance)`; length 0 when there is none worth coding.
    fn find(&self, i: usize) -> (usize, usize) {
        if i + MIN_MATCH > self.data.len() {
            return (0, 0);
        }
        let max_len = MAX_MATCH.min(self.data.len() - i);
        let target = &self.data[i..i + max_len];
        let (mut best_len, mut best_dist) = (0, 0);
        let mut cand = self.head[self.hash(i)];
        for _ in 0..MAX_CHAIN {
            if cand == NONE || i - cand > WINDOW {
                break;
            }
            if self.data[cand + best_len] == target[best_len] {
                let len = self.data[cand..].iter().zip(target).take_while(|(x, y)| x == y).count();
                if len > best_len {
                    (best_len, best_dist) = (len, i - cand);
                    if len == max_len {
                        break;
                    }
                }
            }
            cand = self.prev[cand % WINDOW];
        }
        if best_len < MIN_MATCH || (best_len == MIN_MATCH && best_dist > FAR_MIN_MATCH) {
            (0, 0)
        } else {
            (best_len, best_dist)
        }
    }
}

fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut w = BitWriter { out: vec![0x78, 0xDA], acc: 0, count: 0 };
    let mut matcher = Matcher { data, head: vec![NONE; 1 << HASH_BITS], prev: vec![NONE; WINDOW] };
    let mut tokens = Vec::with_capacity(BLOCK_SYMBOLS);
    let (mut i, mut block_start) = (0, 0);
    let mut pending = None;
    while i < data.len() {
        if tokens.len() >= BLOCK_SYMBOLS {
            write_block(&mut w, &tokens, &data[block_start..i], false);
            tokens.clear();
            block_start = i;
        }
        let (len, dist) = pending.take().unwrap_or_else(|| matcher.find(i));
        matcher.insert(i);
        if len == 0 {
            tokens.push(Token { len: usize::from(data[i]), dist: 0 });
            i += 1;
            continue;
        }
        if len < LAZY_LIMIT {
            let next = matcher.find(i + 1);
            if next.0 > len {
                tokens.push(Token { len: usize::from(data[i]), dist: 0 });
                pending = Some(next);
                i += 1;
                continue;
            }
        }
        tokens.push(Token { len, dist });
        for j in i + 1..i + len {
            matcher.insert(j);
        }
        i += len;
    }
    write_block(&mut w, &tokens, &data[block_start..], true);
    w.align();
    w.out.extend_from_slice(&adler32(data).to_be_bytes());
    w.out
}

fn len_code(len: usize) -> usize {
    LEN_BASE.partition_point(|&b| b <= len) - 1
}

fn dist_code(dist: usize) -> usize {
    DIST_BASE.partition_point(|&b| b <= dist) - 1
}

/// Length-limited Huffman code lengths for `freq`; always at least two codes, and the code is always complete.
fn huffman_lengths(freq: &[u32], max_bits: u8) -> Vec<u8> {
    let mut syms: Vec<(u32, usize)> = (0..).zip(freq).filter(|&(_, &f)| f > 0).map(|(s, &f)| (f, s)).collect();
    for filler in 0..2 {
        if syms.len() < 2 && !syms.iter().any(|&(_, s)| s == filler) {
            syms.push((1, filler));
        }
    }
    syms.sort_unstable();
    let m = syms.len();

    // Two-queue Huffman construction; a parent always has a higher index than its children.
    let mut weight: Vec<u64> = syms.iter().map(|&(f, _)| u64::from(f)).collect();
    let mut parent = vec![0usize; 2 * m - 1];
    let (mut leaf, mut node) = (0, m);
    let mut take = |weight: &[u64]| {
        if leaf < m && (node >= weight.len() || weight[leaf] <= weight[node]) {
            leaf += 1;
            leaf - 1
        } else {
            node += 1;
            node - 1
        }
    };
    for _ in 1..m {
        let (a, b) = (take(&weight), take(&weight));
        parent[a] = weight.len();
        parent[b] = weight.len();
        weight.push(weight[a] + weight[b]);
    }
    let mut depth = vec![0usize; 2 * m - 1];
    for k in (0..2 * m - 2).rev() {
        depth[k] = depth[parent[k]] + 1;
    }

    // Clamp to `max_bits`, then deepen the shallowest-possible codes until the Kraft sum is exactly one again.
    let max = usize::from(max_bits);
    let mut bl_count = vec![0usize; max + 1];
    for &d in &depth[..m] {
        bl_count[d.min(max)] += 1;
    }
    let mut total: usize = (1..=max).map(|i| bl_count[i] << (max - i)).sum();
    while total > 1 << max {
        bl_count[max] -= 1;
        if let Some(i) = (1..max).rev().find(|&i| bl_count[i] > 0) {
            bl_count[i] -= 1;
            bl_count[i + 1] += 2;
        }
        total -= 1;
    }

    let mut lengths = vec![0u8; freq.len()];
    let mut rarest_first = syms.iter();
    for bits in (1..=max_bits).rev() {
        for _ in 0..bl_count[usize::from(bits)] {
            if let Some(&(_, s)) = rarest_first.next() {
                lengths[s] = bits;
            }
        }
    }
    lengths
}

/// Canonical Huffman codes for `lengths`, bit-reversed so they can be written least-significant bit first.
fn canonical_codes(lengths: &[u8]) -> Vec<u64> {
    let mut count = [0u64; 16];
    for &l in lengths {
        count[usize::from(l)] += 1;
    }
    count[0] = 0;
    let mut next = [0u64; 16];
    let mut code = 0;
    for bits in 1..16 {
        code = (code + count[bits - 1]) << 1;
        next[bits] = code;
    }
    lengths
        .iter()
        .map(|&l| {
            if l == 0 {
                return 0;
            }
            let c = next[usize::from(l)];
            next[usize::from(l)] += 1;
            c.reverse_bits() >> (64 - u32::from(l))
        })
        .collect()
}

fn fixed_lit_lengths() -> [u8; 288] {
    std::array::from_fn(|s| match s {
        0..=143 | 280.. => 8,
        144..=255 => 9,
        _ => 7,
    })
}

/// Run-length codes (symbol, repeat extra) of a dynamic block's code lengths.
fn rle_lengths(lengths: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lengths.len() {
        let v = lengths[i];
        let run = lengths[i..].iter().take_while(|&&x| x == v).count();
        let mut left = run;
        if v == 0 {
            while left >= 11 {
                let k = left.min(138);
                out.push((18, k - 11));
                left -= k;
            }
            if left >= 3 {
                out.push((17, left - 3));
                left = 0;
            }
        } else {
            out.push((usize::from(v), 0));
            left -= 1;
            while left >= 3 {
                let k = left.min(6);
                out.push((16, k - 3));
                left -= k;
            }
        }
        out.extend(std::iter::repeat_n((usize::from(v), 0), left));
        i += run;
    }
    out
}

fn rle_extra_bits(sym: usize) -> u32 {
    match sym {
        16 => 2,
        17 => 3,
        18 => 7,
        _ => 0,
    }
}

fn cost(freq: &[u32], lengths: &[u8]) -> u64 {
    freq.iter().zip(lengths).map(|(&f, &l)| u64::from(f) * u64::from(l)).sum()
}

/// Writes one DEFLATE block holding `tokens` (which expand to `raw`), in the smallest of the three block types.
fn write_block(w: &mut BitWriter, tokens: &[Token], raw: &[u8], last: bool) {
    let (mut lit_freq, mut dist_freq, mut extra) = ([0u32; 286], [0u32; 30], 0u64);
    for t in tokens {
        if t.dist == 0 {
            lit_freq[t.len] += 1;
        } else {
            let (lc, dc) = (len_code(t.len), dist_code(t.dist));
            lit_freq[257 + lc] += 1;
            dist_freq[dc] += 1;
            extra += u64::from(LEN_EXTRA[lc] + DIST_EXTRA[dc]);
        }
    }
    lit_freq[256] = 1;
    let lit_len = huffman_lengths(&lit_freq, 15);
    let dist_len = huffman_lengths(&dist_freq, 15);
    let hlit = 257.max(lit_len.iter().rposition(|&l| l > 0).map_or(0, |p| p + 1));
    let hdist = 1.max(dist_len.iter().rposition(|&l| l > 0).map_or(0, |p| p + 1));
    let rle = rle_lengths(&[&lit_len[..hlit], &dist_len[..hdist]].concat());
    let mut cl_freq = [0u32; 19];
    for &(sym, _) in &rle {
        cl_freq[sym] += 1;
    }
    let cl_len = huffman_lengths(&cl_freq, 7);
    let hclen = 4.max(CL_ORDER.iter().rposition(|&s| cl_len[s] > 0).map_or(0, |p| p + 1));
    let header: u64 = 14
        + 3 * hclen as u64
        + rle.iter().map(|&(s, _)| u64::from(cl_len[s]) + u64::from(rle_extra_bits(s))).sum::<u64>();
    let dynamic = header + cost(&lit_freq, &lit_len) + cost(&dist_freq, &dist_len);
    let fixed_lit = fixed_lit_lengths();
    let fixed = cost(&lit_freq, &fixed_lit) + cost(&dist_freq, &[5; 30]);
    let stored = (raw.len().div_ceil(0xFFFF).max(1) * 42 + raw.len() * 8) as u64;

    if stored <= extra + dynamic.min(fixed) {
        let parts: Vec<&[u8]> = if raw.is_empty() { vec![raw] } else { raw.chunks(0xFFFF).collect() };
        for (k, part) in parts.iter().enumerate() {
            w.put(u64::from(last && k + 1 == parts.len()), 3);
            w.align();
            let len = u16::try_from(part.len()).expect("stored parts hold at most 65535 bytes");
            w.out.extend_from_slice(&len.to_le_bytes());
            w.out.extend_from_slice(&(!len).to_le_bytes());
            w.out.extend_from_slice(part);
        }
        return;
    }
    let (lit_len, dist_len) = if dynamic < fixed {
        w.put(u64::from(last) | 4, 3);
        w.put_usize(hlit - 257, 5);
        w.put_usize(hdist - 1, 5);
        w.put_usize(hclen - 4, 4);
        for &s in &CL_ORDER[..hclen] {
            w.put(u64::from(cl_len[s]), 3);
        }
        let cl_codes = canonical_codes(&cl_len);
        for &(sym, rep) in &rle {
            w.put(cl_codes[sym], u32::from(cl_len[sym]));
            w.put_usize(rep, rle_extra_bits(sym));
        }
        (lit_len, dist_len)
    } else {
        w.put(u64::from(last) | 2, 3);
        (fixed_lit.to_vec(), vec![5; 30])
    };
    let (lit_codes, dist_codes) = (canonical_codes(&lit_len), canonical_codes(&dist_len));
    for t in tokens {
        if t.dist == 0 {
            w.put(lit_codes[t.len], u32::from(lit_len[t.len]));
        } else {
            let (lc, dc) = (len_code(t.len), dist_code(t.dist));
            w.put(lit_codes[257 + lc], u32::from(lit_len[257 + lc]));
            w.put_usize(t.len - LEN_BASE[lc], LEN_EXTRA[lc]);
            w.put(dist_codes[dc], u32::from(dist_len[dc]));
            w.put_usize(t.dist - DIST_BASE[dc], DIST_EXTRA[dc]);
        }
    }
    w.put(lit_codes[256], u32::from(lit_len[256]));
}

/// Decodes a PNG into `(width, height, pixels)` with each pixel `0xAARRGGBB` (alpha 0xFF when the image has none).
/// `None` for anything malformed or unsupported. Never panics, never allocates more than the IHDR size justifies
/// (cap width*height at 64 Mi pixels).
pub fn decode_argb(bytes: &[u8]) -> Option<(usize, usize, Vec<u32>)> {
    let mut rest = bytes.strip_prefix(&SIGNATURE)?;
    let (kind, ihdr) = next_chunk(&mut rest)?;
    if &kind != b"IHDR" {
        return None;
    }
    let Header { width, height, depth, color, channels } = parse_header(ihdr)?;
    let bytes_per_sample = usize::from(depth / 8);
    let bpp = channels * bytes_per_sample;
    let stride = width.checked_mul(bpp)?;
    let raw_len = stride.checked_add(1)?.checked_mul(height)?;

    let (mut palette, mut trns, mut idat) = (Vec::new(), None, Vec::new());
    loop {
        let (kind, data) = next_chunk(&mut rest)?;
        match &kind {
            b"IEND" => break,
            b"IDAT" => idat.extend_from_slice(data),
            b"PLTE" if data.len() % 3 == 0 && (3..=768).contains(&data.len()) => {
                palette = data.as_chunks::<3>().0.iter().map(|&[r, g, b]| [r, g, b, 0xFF]).collect();
            }
            b"tRNS" => trns = Some(data),
            b"PLTE" | b"IHDR" => return None,
            _ if kind[0].is_ascii_uppercase() => return None,
            _ => {}
        }
    }

    // A colour key for gray and RGB images, as 16-bit samples.
    let mut key = None;
    match (color, trns) {
        (3, Some(alpha)) => {
            if alpha.len() > palette.len() {
                return None;
            }
            palette.iter_mut().zip(alpha).for_each(|(entry, &a)| entry[3] = a);
        }
        (0, Some(&[h, l])) => key = Some([u16::from_be_bytes([h, l]); 3]),
        (2, Some(&[r0, r1, g0, g1, b0, b1])) => {
            key = Some([u16::from_be_bytes([r0, r1]), u16::from_be_bytes([g0, g1]), u16::from_be_bytes([b0, b1])]);
        }
        (0 | 2, Some(_)) => return None,
        _ => {}
    }

    let mut raw = inflate_zlib(&idat, raw_len)?;
    if raw.len() != raw_len {
        return None;
    }
    unfilter(&mut raw, stride, bpp)?;

    let mut pixels = Vec::with_capacity(width * height);
    for row in raw.chunks_exact(stride + 1) {
        for px in row[1..].chunks_exact(bpp) {
            let sample = |k: usize| {
                if bytes_per_sample == 1 { u16::from(px[k]) } else { u16::from_be_bytes([px[2 * k], px[2 * k + 1]]) }
            };
            let high = |v: u16| if bytes_per_sample == 1 { v.to_be_bytes()[1] } else { v.to_be_bytes()[0] };
            let keyed = |rgb: [u16; 3]| if key == Some(rgb) { 0 } else { 0xFF };
            let [r, g, b, a] = match color {
                0 => {
                    let v = sample(0);
                    [high(v), high(v), high(v), keyed([v; 3])]
                }
                2 => {
                    let rgb = [sample(0), sample(1), sample(2)];
                    [high(rgb[0]), high(rgb[1]), high(rgb[2]), keyed(rgb)]
                }
                3 => *palette.get(usize::from(px[0]))?,
                4 => [high(sample(0)), high(sample(0)), high(sample(0)), high(sample(1))],
                _ => [high(sample(0)), high(sample(1)), high(sample(2)), high(sample(3))],
            };
            pixels.push(u32::from_be_bytes([a, r, g, b]));
        }
    }
    Some((width, height, pixels))
}

/// The image header fields the decoder supports.
struct Header {
    width: usize,
    height: usize,
    depth: u8,
    color: u8,
    channels: usize,
}

/// Parses IHDR data; `None` for unsupported formats, interlacing, and pictures over [`MAX_PIXELS`].
fn parse_header(ihdr: &[u8]) -> Option<Header> {
    let &[w0, w1, w2, w3, h0, h1, h2, h3, depth, color, compression, filter, interlace] = ihdr else {
        return None;
    };
    let dim = |v: u32| usize::try_from(v).ok().filter(|&v| v > 0 && i32::try_from(v).is_ok());
    let (width, height) = (dim(u32::from_be_bytes([w0, w1, w2, w3]))?, dim(u32::from_be_bytes([h0, h1, h2, h3]))?);
    let channels = match color {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    let supported = depth == 8 || (depth == 16 && color != 3);
    if !supported || compression != 0 || filter != 0 || interlace != 0 || width.checked_mul(height)? > MAX_PIXELS {
        return None;
    }
    Some(Header { width, height, depth, color, channels })
}

/// Splits the next chunk off `rest` as `(type, data)` after checking its bounds and CRC.
fn next_chunk<'a>(rest: &mut &'a [u8]) -> Option<([u8; 4], &'a [u8])> {
    let (len, tail) = rest.split_first_chunk::<4>()?;
    let len = usize::try_from(u32::from_be_bytes(*len)).ok().filter(|&l| i32::try_from(l).is_ok())?;
    let (kind, tail) = tail.split_first_chunk::<4>()?;
    let data = tail.get(..len)?;
    let (crc, tail) = tail.get(len..)?.split_first_chunk::<4>()?;
    if !crc_update(crc_update(!0, kind), data) != u32::from_be_bytes(*crc) {
        return None;
    }
    *rest = tail;
    Some((*kind, data))
}

/// Reverses the per-row PNG filters of `raw` in place (each row is a filter byte and `stride` bytes).
fn unfilter(raw: &mut [u8], stride: usize, bpp: usize) -> Option<()> {
    let zeros = vec![0u8; stride];
    let mut prev_start = None;
    for start in (0..raw.len()).step_by(stride + 1) {
        let (done, rest) = raw.split_at_mut(start);
        let (&mut kind, cur) = rest.get_mut(..=stride)?.split_first_mut()?;
        let prev = prev_start.map_or(&zeros[..], |p: usize| &done[p + 1..p + 1 + stride]);
        if kind > 4 {
            return None;
        }
        for i in 0..stride {
            let (a, c) = if i >= bpp { (cur[i - bpp], prev[i - bpp]) } else { (0, 0) };
            cur[i] = cur[i].wrapping_add(predict(kind, a, prev[i], c));
        }
        prev_start = Some(start);
    }
    Some(())
}

/// Reads bits least-significant first.
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: usize,
    count: u32,
}

impl BitReader<'_> {
    fn bits(&mut self, n: u32) -> Option<usize> {
        while self.count < n {
            self.buf |= usize::from(*self.data.get(self.pos)?) << self.count;
            self.pos += 1;
            self.count += 8;
        }
        let v = self.buf & ((1 << n) - 1);
        self.buf >>= n;
        self.count -= n;
        Some(v)
    }
}

/// A canonical Huffman decoder: code counts per length and the symbols in code order.
struct Huffman {
    count: [usize; 16],
    symbols: Vec<usize>,
}

impl Huffman {
    /// `None` when the lengths over-subscribe the code space; incomplete codes fail only when an unused code is read.
    fn new(lengths: &[u8]) -> Option<Self> {
        let mut count = [0usize; 16];
        for &l in lengths {
            *count.get_mut(usize::from(l))? += 1;
        }
        count[0] = 0;
        let mut left = 1usize;
        for &c in &count[1..] {
            left = (left << 1).checked_sub(c)?;
        }
        let mut offset = [0usize; 16];
        for len in 1..15 {
            offset[len + 1] = offset[len] + count[len];
        }
        let mut symbols = vec![0; offset[15] + count[15]];
        for (sym, &l) in lengths.iter().enumerate().filter(|&(_, &l)| l > 0) {
            symbols[offset[usize::from(l)]] = sym;
            offset[usize::from(l)] += 1;
        }
        Some(Self { count, symbols })
    }

    fn decode(&self, br: &mut BitReader) -> Option<usize> {
        let (mut code, mut first, mut index) = (0, 0, 0);
        for &count in &self.count[1..] {
            code |= br.bits(1)?;
            if code < first + count {
                return self.symbols.get(index + code - first).copied();
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        None
    }
}

/// Inflates a zlib stream, failing when the output would exceed `limit` bytes or the Adler-32 does not match.
fn inflate_zlib(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    let (&[cmf, flg], body) = data.split_first_chunk::<2>()?;
    if cmf & 0x0F != 8 || cmf >> 4 > 7 || u16::from_be_bytes([cmf, flg]) % 31 != 0 || flg & 0x20 != 0 {
        return None;
    }
    let mut br = BitReader { data: body, pos: 0, buf: 0, count: 0 };
    let mut out = Vec::with_capacity(limit.min(body.len().saturating_mul(MAX_INFLATE_RATIO)));
    loop {
        let last = br.bits(1)? == 1;
        match br.bits(2)? {
            0 => {
                (br.buf, br.count) = (0, 0);
                let header = body.get(br.pos..br.pos.checked_add(4)?)?;
                let len = u16::from_le_bytes([header[0], header[1]]);
                if len != !u16::from_le_bytes([header[2], header[3]]) || out.len() + usize::from(len) > limit {
                    return None;
                }
                br.pos += 4;
                out.extend_from_slice(body.get(br.pos..br.pos + usize::from(len))?);
                br.pos += usize::from(len);
            }
            1 => {
                let lit = Huffman::new(&fixed_lit_lengths())?;
                inflate_codes(&mut br, &mut out, &lit, &Huffman::new(&[5; 30])?, limit)?;
            }
            2 => {
                let (lit, dist) = read_dynamic_header(&mut br)?;
                inflate_codes(&mut br, &mut out, &lit, &dist, limit)?;
            }
            _ => return None,
        }
        if last {
            break;
        }
    }
    let trailer = body.get(br.pos..br.pos.checked_add(4)?)?;
    (u32::from_be_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]) == adler32(&out)).then_some(out)
}

fn read_dynamic_header(br: &mut BitReader) -> Option<(Huffman, Huffman)> {
    let (hlit, hdist, hclen) = (br.bits(5)? + 257, br.bits(5)? + 1, br.bits(4)? + 4);
    if hlit > 286 || hdist > 30 {
        return None;
    }
    let mut cl_len = [0u8; 19];
    for &s in &CL_ORDER[..hclen] {
        cl_len[s] = u8::try_from(br.bits(3)?).ok()?;
    }
    let cl = Huffman::new(&cl_len)?;
    let mut lengths = vec![0u8; hlit + hdist];
    let mut n = 0;
    while n < lengths.len() {
        let sym = cl.decode(br)?;
        let (value, repeat) = match sym {
            0..=15 => (u8::try_from(sym).ok()?, 1),
            16 => (lengths[n.checked_sub(1)?], 3 + br.bits(2)?),
            17 => (0, 3 + br.bits(3)?),
            _ => (0, 11 + br.bits(7)?),
        };
        lengths.get_mut(n..n + repeat)?.fill(value);
        n += repeat;
    }
    Some((Huffman::new(&lengths[..hlit])?, Huffman::new(&lengths[hlit..])?))
}

fn inflate_codes(br: &mut BitReader, out: &mut Vec<u8>, lit: &Huffman, dist: &Huffman, limit: usize) -> Option<()> {
    loop {
        let sym = lit.decode(br)?;
        match sym {
            0..=255 if out.len() < limit => out.push(u8::try_from(sym).ok()?),
            256 => return Some(()),
            257.. => {
                let i = sym - 257;
                let len = LEN_BASE.get(i)? + br.bits(LEN_EXTRA[i])?;
                let d = dist.decode(br)?;
                let back = DIST_BASE.get(d)? + br.bits(DIST_EXTRA[d])?;
                if back > out.len() || out.len() + len > limit {
                    return None;
                }
                let start = out.len() - back;
                if back >= len {
                    out.extend_from_within(start..start + len);
                } else {
                    for k in start..start + len {
                        out.push(out[k]);
                    }
                }
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deterministic xorshift32 stream.
    struct Rng(u32);

    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0
        }
    }

    fn noise(width: usize, height: usize, seed: u32) -> Vec<u32> {
        let mut rng = Rng(seed);
        (0..width * height).map(|_| rng.next()).collect()
    }

    /// Flat rectangles of colour with a band of noise across the middle.
    fn flat_with_noise(width: usize, height: usize) -> Vec<u32> {
        let mut rng = Rng(7);
        (0..width * height)
            .map(|i| {
                let (x, y) = (i % width, i / width);
                if (height / 3..height / 2).contains(&y) {
                    rng.next()
                } else {
                    0xFF00_0000 | (u32::try_from(x / 50 * 40 + y / 40 * 7).unwrap() * 0x0001_0305)
                }
            })
            .collect()
    }

    fn crc32(bytes: &[u8]) -> u32 {
        !crc_update(!0, bytes)
    }

    #[test]
    fn checksums_match_known_values() {
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        assert_eq!(adler32(&vec![0xFF; 100_000]), {
            let (a, b) = (0..100_000u64).fold((1u64, 0u64), |(a, b), _| ((a + 255) % 65521, (b + a + 255) % 65521));
            u32::try_from((b << 16) | a).unwrap()
        });
    }

    #[test]
    fn round_trip_restores_every_pixel() {
        let mut images = vec![(1, 1, vec![0x80FF_0102]), (300, 200, flat_with_noise(300, 200))];
        images.extend([(3, 7, 1), (64, 64, 2), (257, 130, 3)].map(|(w, h, s)| (w, h, noise(w, h, s))));
        for (width, height, pixels) in images {
            let png = encode_argb(width, height, &pixels).unwrap();
            assert_eq!(&png[..8], &SIGNATURE);
            assert_eq!(decode_argb(&png), Some((width, height, pixels)), "{width}x{height}");
        }
    }

    #[test]
    fn flat_bands_compress_far_below_the_raw_size() {
        let (width, height) = (1000, 500);
        let colours = [0xFF20_4080, 0xFF10_A030, 0xFFE0_E0D0, 0x0000_0000, 0xFF33_3333];
        let pixels: Vec<u32> = (0..width * height).map(|i| colours[i / width / 100]).collect();
        let png = encode_argb(width, height, &pixels).unwrap();
        assert!(png.len() * 50 < width * height * 4, "{} bytes", png.len());
        assert_eq!(decode_argb(&png), Some((width, height, pixels)));
    }

    #[test]
    fn encoding_is_deterministic() {
        let pixels = flat_with_noise(200, 120);
        assert_eq!(encode_argb(200, 120, &pixels), encode_argb(200, 120, &pixels));
    }

    #[test]
    fn encoder_rejects_inconsistent_sizes() {
        assert_eq!(encode_argb(0, 4, &[]), None);
        assert_eq!(encode_argb(4, 0, &[]), None);
        assert_eq!(encode_argb(2, 2, &[0; 3]), None);
        assert_eq!(encode_argb(1 << 31, 1, &[]), None);
    }

    #[test]
    fn huffman_lengths_are_limited_and_complete() {
        // Fibonacci frequencies make the unrestricted Huffman tree as deep as the alphabet.
        let mut freq = vec![1u32, 1];
        while freq.len() < 30 {
            freq.push(freq[freq.len() - 1] + freq[freq.len() - 2]);
        }
        for max in [7u8, 15] {
            let lengths = huffman_lengths(&freq, max);
            assert!(lengths.iter().all(|&l| (1..=max).contains(&l)));
            let kraft: u64 = lengths.iter().map(|&l| 1u64 << (max - l)).sum();
            assert_eq!(kraft, 1 << max);
        }
        assert_eq!(huffman_lengths(&[0, 0, 9, 0], 15), [1, 0, 1, 0]);
    }

    #[test]
    fn fixed_huffman_stream_inflates() {
        // zlib.compress(b"hello hello hello hello", 9)
        let stream = [0x78, 0xda, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x27, 0x01, 0x68, 0x03, 0x08, 0xb1];
        assert_eq!(inflate_zlib(&stream, 1 << 10).unwrap(), b"hello hello hello hello");
        assert_eq!(inflate_zlib(&stream, 22), None);
        // The same stream claiming a preset dictionary, or a compression method other than DEFLATE.
        assert_eq!(inflate_zlib(&[&[0x78, 0x20][..], &stream[2..]].concat(), 1 << 10), None);
        assert_eq!(inflate_zlib(&[&[0x77, 0x09][..], &stream[2..]].concat(), 1 << 10), None);
    }

    /// A one-block dynamic-Huffman zlib stream of "A" declaring `hlit` literal/length and `hdist` distance codes.
    fn dynamic_stream(hlit: usize, hdist: usize) -> Vec<u8> {
        let mut lengths = vec![0u8; hlit + hdist];
        (lengths[usize::from(b'A')], lengths[256], lengths[hlit - 1], lengths[hlit]) = (1, 2, 2, 1);
        let cl_len: [u8; 19] = std::array::from_fn(|s| match s {
            0 | 1 => 2,
            2 => 1,
            _ => 0,
        });
        let (cl_codes, lit_codes) = (canonical_codes(&cl_len), canonical_codes(&lengths[..hlit]));
        let mut w = BitWriter { out: vec![0x78, 0x01], acc: 0, count: 0 };
        w.put(0b101, 3);
        w.put_usize(hlit - 257, 5);
        w.put_usize(hdist - 1, 5);
        w.put(18 - 4, 4);
        for &s in &CL_ORDER[..18] {
            w.put(u64::from(cl_len[s]), 3);
        }
        for &l in &lengths {
            w.put(cl_codes[usize::from(l)], u32::from(cl_len[usize::from(l)]));
        }
        w.put(lit_codes[usize::from(b'A')], 1);
        w.put(lit_codes[256], 2);
        w.align();
        w.out.extend_from_slice(&adler32(b"A").to_be_bytes());
        w.out
    }

    #[test]
    fn dynamic_headers_respect_the_code_counts() {
        assert_eq!(inflate_zlib(&dynamic_stream(286, 30), 10).unwrap(), b"A");
        assert_eq!(inflate_zlib(&dynamic_stream(270, 1), 10).unwrap(), b"A");
        assert_eq!(inflate_zlib(&dynamic_stream(287, 30), 10), None);
        assert_eq!(inflate_zlib(&dynamic_stream(286, 31), 10), None);
    }

    /// The block type of the first DEFLATE block of an encoded picture.
    fn first_block_type(png: &[u8]) -> u8 {
        let idat_data = 8 + 25 + 8;
        (png[idat_data + 2] >> 1) & 3
    }

    #[test]
    fn blocks_take_the_smallest_encoding() {
        assert_eq!(first_block_type(&encode_argb(1, 1, &[0xFF10_2030]).unwrap()), 1);
        assert_eq!(first_block_type(&encode_argb(300, 200, &flat_with_noise(300, 200)).unwrap()), 2);
        assert_eq!(first_block_type(&encode_argb(64, 64, &noise(64, 64, 9)).unwrap()), 0);
    }

    #[test]
    fn encoder_output_is_pinned() {
        // Any change to filtering, matching or block coding changes these bytes; update them deliberately.
        let png = encode_argb(300, 200, &flat_with_noise(300, 200)).unwrap();
        assert_eq!((png.len(), crc32(&png)), (42_354, 0x7AE3_60F3));
        let mut rng = Rng(11);
        let four_colours: Vec<u32> =
            (0..96 * 64).map(|_| [0xFF00_0000, 0xFFFF_FFFF, 0x8040_2010, 0][rng.next() as usize % 4]).collect();
        let png = encode_argb(96, 64, &four_colours).unwrap();
        assert_eq!((png.len(), crc32(&png)), (3_071, 0x0160_4FD5));
        // A noise tile repeated one tile height below: the matches sit near the far end of the window.
        let tile = noise(64, 64, 5);
        let png = encode_argb(64, 128, &[&tile[..], &tile].concat()).unwrap();
        assert_eq!((png.len(), crc32(&png)), (16_997, 0x04DE_573F));
    }

    /// The PNG filter `kind` applied to `row`, written straight from the specification.
    fn reference_filter(kind: u8, row: &[u8], prev: &[u8], bpp: usize) -> Vec<u8> {
        (0..row.len())
            .map(|i| {
                let a = if i >= bpp { i32::from(row[i - bpp]) } else { 0 };
                let b = i32::from(prev[i]);
                let c = if i >= bpp { i32::from(prev[i - bpp]) } else { 0 };
                row[i].wrapping_sub(u8::try_from(reference_predict(kind, a, b, c)).unwrap())
            })
            .collect()
    }

    /// The PNG filter predictor, written straight from the specification.
    fn reference_predict(kind: u8, a: i32, b: i32, c: i32) -> i32 {
        match kind {
            0 => 0,
            1 => a,
            2 => b,
            3 => (a + b) / 2,
            _ => {
                let p = a + b - c;
                let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                if pa <= pb && pa <= pc {
                    a
                } else if pb <= pc {
                    b
                } else {
                    c
                }
            }
        }
    }

    #[test]
    fn predictors_match_the_specification() {
        for kind in 0..=4 {
            for (a, b, c) in (0..48u8).flat_map(|a| (0..48u8).flat_map(move |b| (0..48u8).map(move |c| (a, b, c)))) {
                let expected = reference_predict(kind, i32::from(a), i32::from(b), i32::from(c));
                assert_eq!(i32::from(predict(kind, a, b, c)), expected, "kind {kind} ({a}, {b}, {c})");
            }
            assert_eq!(i32::from(predict(kind, 255, 253, 1)), reference_predict(kind, 255, 253, 1));
        }
    }

    /// The filter type byte of every row of an encoded RGBA picture.
    fn filter_types(png: &[u8], width: usize, height: usize) -> Vec<u8> {
        let mut rest = &png[8..];
        let mut idat = Vec::new();
        while let Some((kind, data)) = next_chunk(&mut rest) {
            if &kind == b"IDAT" {
                idat.extend_from_slice(data);
            }
        }
        let raw = inflate_zlib(&idat, height * (1 + 4 * width)).unwrap();
        raw.chunks(1 + 4 * width).map(|row| row[0]).collect()
    }

    #[test]
    fn rows_take_the_cheapest_filter_and_ties_take_the_lowest_type() {
        // With no row above, None, Up, Average and Paeth all cost the same for one pixel: None wins.
        assert_eq!(filter_types(&encode_argb(1, 1, &[0xFF10_2030]).unwrap(), 1, 1), [0]);
        // A horizontal ramp favours Sub; repeating it below favours Up; a ramp that also climbs favours Paeth.
        let ramp: Vec<u32> = (0..16u32).map(|x| 0x8040_2010 + x * 0x0101_0101).collect();
        let climb: Vec<u32> = ramp.iter().map(|p| p + 0x0003_0303).collect();
        let pixels = [&ramp[..], &ramp, &climb].concat();
        assert_eq!(filter_types(&encode_argb(16, 3, &pixels).unwrap(), 16, 3), [1, 2, 4]);
    }

    /// A zlib stream of stored blocks.
    fn stored_zlib(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        let parts: Vec<&[u8]> = data.chunks(0xFFFF).collect();
        for (i, part) in parts.iter().enumerate() {
            out.push(u8::from(i + 1 == parts.len()));
            let len = u16::try_from(part.len()).unwrap();
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(part);
        }
        out.extend_from_slice(&adler32(data).to_be_bytes());
        out
    }

    fn ihdr(width: u32, height: u32, depth: u8, color: u8) -> Vec<u8> {
        [&width.to_be_bytes()[..], &height.to_be_bytes(), &[depth, color, 0, 0, 0]].concat()
    }

    fn png_of(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut png = SIGNATURE.to_vec();
        for (kind, data) in chunks {
            push_chunk(&mut png, **kind, data);
        }
        png
    }

    /// Builds a `width` × `height` PNG of random samples, row `r` filtered with type `r % 5`, decodes it and checks
    /// every pixel against `expect(samples)`.
    fn check_hand_built(
        color: u8,
        depth: u8,
        channels: usize,
        extra: &[(&[u8; 4], Vec<u8>)],
        max: u32,
        expect: impl Fn(&[u16]) -> u32,
    ) {
        let (width, height) = (5, 10);
        let bpp = channels * usize::from(depth / 8);
        let mut rng = Rng(u32::from(color) * 31 + u32::from(depth));
        let samples: Vec<u16> =
            (0..width * height * channels).map(|_| u16::try_from(rng.next() % max).unwrap()).collect();
        let mut filtered = Vec::new();
        let mut prev = vec![0u8; width * bpp];
        for (r, row) in samples.chunks(width * channels).enumerate() {
            let bytes: Vec<u8> = row
                .iter()
                .flat_map(|&s| if depth == 8 { vec![s.to_be_bytes()[1]] } else { s.to_be_bytes().to_vec() })
                .collect();
            let kind = u8::try_from(r % 5).unwrap();
            filtered.push(kind);
            filtered.extend(reference_filter(kind, &bytes, &prev, bpp));
            prev = bytes;
        }
        let mut chunks = vec![(b"IHDR", ihdr(5, 10, depth, color))];
        chunks.extend(extra.iter().cloned());
        chunks.extend([(b"IDAT", stored_zlib(&filtered)), (b"IEND", vec![])]);
        let expected: Vec<u32> = samples.chunks(channels).map(&expect).collect();
        assert_eq!(decode_argb(&png_of(&chunks)), Some((width, height, expected)), "color {color} depth {depth}");
    }

    #[test]
    fn hand_built_pngs_decode_for_every_colour_type_and_filter() {
        let gray = |v: u32| v * 0x0001_0101;
        let low = |v: u16| v.to_be_bytes()[1];
        check_hand_built(0, 8, 1, &[], 256, |s| 0xFF00_0000 | gray(u32::from(s[0])));
        check_hand_built(0, 8, 1, &[(b"tRNS", vec![0, 7])], 16, |s| {
            if s[0] == 7 { gray(7) } else { 0xFF00_0000 | gray(u32::from(s[0])) }
        });
        check_hand_built(2, 8, 3, &[], 256, |s| u32::from_be_bytes([0xFF, low(s[0]), low(s[1]), low(s[2])]));
        let plte = vec![(b"PLTE", vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]), (b"tRNS", vec![0x00, 0x80])];
        check_hand_built(3, 8, 1, &plte, 4, |s| {
            let k = u8::try_from(s[0]).unwrap();
            let alpha = [0x00, 0x80, 0xFF, 0xFF][usize::from(k)];
            u32::from_be_bytes([alpha, 3 * k + 1, 3 * k + 2, 3 * k + 3])
        });
        check_hand_built(4, 8, 2, &[], 256, |s| (u32::from(s[1]) << 24) | gray(u32::from(s[0])));
        check_hand_built(6, 8, 4, &[], 256, |s| u32::from_be_bytes([low(s[3]), low(s[0]), low(s[1]), low(s[2])]));
        let high = |v: u16| v.to_be_bytes()[0];
        check_hand_built(2, 16, 3, &[], 65536, |s| u32::from_be_bytes([0xFF, high(s[0]), high(s[1]), high(s[2])]));
        check_hand_built(4, 16, 2, &[], 65536, |s| (u32::from(high(s[1])) << 24) | gray(u32::from(high(s[0]))));
    }

    #[test]
    fn header_limits_the_picture_size() {
        let header = |w: u32, h: u32, depth: u8, color: u8, interlace: u8| {
            let mut ihdr = ihdr(w, h, depth, color);
            ihdr[12] = interlace;
            parse_header(&ihdr).map(|h| (h.width, h.height, h.channels))
        };
        assert_eq!(header(8192, 8192, 8, 6, 0), Some((8192, 8192, 4)));
        assert_eq!(header(8193, 8192, 8, 6, 0), None);
        assert_eq!(header(1, 64 << 20, 16, 4, 0), Some((1, 64 << 20, 2)));
        assert_eq!(header(1, (64 << 20) + 1, 8, 0, 0), None);
        assert_eq!(header(4, 4, 8, 6, 1), None);
        assert_eq!(header(4, 4, 16, 3, 0), None);
        assert_eq!(header(4, 4, 4, 0, 0), None);
        assert_eq!(header(4, 4, 8, 5, 0), None);
        assert_eq!(parse_header(&ihdr(4, 4, 8, 6)[..12]).map(|h| h.width), None);
    }

    #[test]
    fn damaged_files_are_rejected() {
        let png = encode_argb(40, 30, &flat_with_noise(40, 30)).unwrap();
        assert!(decode_argb(&png).is_some());
        for cut in [0, 7, 8, 20, 33, png.len() / 2, png.len() - 1] {
            assert_eq!(decode_argb(&png[..cut]), None, "cut at {cut}");
        }
        // A flipped byte in the IDAT data, or in the CRC of the IHDR or IEND chunk.
        for at in [45, 29, png.len() - 1] {
            let mut bad_crc = png.clone();
            bad_crc[at] ^= 0x10;
            assert_eq!(decode_argb(&bad_crc), None, "byte {at}");
        }
        // A wrong IDAT length points the CRC and the next chunk at the wrong bytes.
        let mut bad_len = png.clone();
        bad_len[36] ^= 0x01;
        assert_eq!(decode_argb(&bad_len), None);

        let image: Vec<u8> = (0..4).flat_map(|_| [vec![0u8], vec![0x11; 3 * 4]].concat()).collect();
        let valid = |zlib: Vec<u8>| png_of(&[(b"IHDR", ihdr(3, 4, 8, 6)), (b"IDAT", zlib), (b"IEND", vec![])]);
        assert!(decode_argb(&valid(stored_zlib(&image))).is_some());
        let mut bad_adler = stored_zlib(&image);
        *bad_adler.last_mut().unwrap() ^= 1;
        assert_eq!(decode_argb(&valid(bad_adler)), None);
        assert_eq!(decode_argb(&valid(stored_zlib(&image[1..]))), None);
        assert_eq!(decode_argb(&valid(stored_zlib(&image[..image.len() - 13]))), None);
        assert_eq!(decode_argb(&valid(stored_zlib(&[&image[..], &[0]].concat()))), None);
        let mut bad_filter = image.clone();
        bad_filter[0] = 5;
        assert_eq!(decode_argb(&valid(stored_zlib(&bad_filter))), None);

        for (width, height) in [(0, 4), (3, 0), (100_000, 100_000), (1 << 31, 1)] {
            let png =
                png_of(&[(b"IHDR", ihdr(width, height, 8, 6)), (b"IDAT", stored_zlib(&image)), (b"IEND", vec![])]);
            assert_eq!(decode_argb(&png), None, "{width}x{height}");
        }
        let no_palette = png_of(&[(b"IHDR", ihdr(3, 4, 8, 3)), (b"IDAT", stored_zlib(&image)), (b"IEND", vec![])]);
        assert_eq!(decode_argb(&no_palette), None);
        let long_trns = png_of(&[
            (b"IHDR", ihdr(3, 4, 8, 3)),
            (b"PLTE", vec![0; 6]),
            (b"tRNS", vec![0; 3]),
            (b"IDAT", stored_zlib(&[0; 4 * 4])),
            (b"IEND", vec![]),
        ]);
        assert_eq!(decode_argb(&long_trns), None);
        let gray_with = |chunk: (&[u8; 4], Vec<u8>)| {
            png_of(&[(b"IHDR", ihdr(3, 4, 8, 0)), chunk, (b"IDAT", stored_zlib(&[0; 4 * 4])), (b"IEND", vec![])])
        };
        assert_eq!(decode_argb(&gray_with((b"tRNS", vec![0, 0]))).map(|(.., px)| px[0]), Some(0));
        assert_eq!(decode_argb(&gray_with((b"tRNS", vec![0, 0, 0]))), None);
        assert_eq!(decode_argb(&gray_with((b"abCD", vec![1]))).map(|(.., px)| px[0]), Some(0xFF00_0000));
        assert_eq!(decode_argb(&gray_with((b"ABCD", vec![1]))), None);
        let no_iend = png_of(&[(b"IHDR", ihdr(3, 4, 8, 6)), (b"IDAT", stored_zlib(&image))]);
        assert_eq!(decode_argb(&no_iend), None);
    }
}
