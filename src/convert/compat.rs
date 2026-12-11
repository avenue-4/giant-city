//! The records the game's mod host keeps in a city save, encoded here so the converter can write them into the giant
//! city's tile without the host: the compatibility stamp and this mod's own record, which carries the build plan as
//! a chunked attachment the mod reads back when the city first opens.
//!
//! Both are records of type [`RECORD_TYPE`], group 0, keyed by [`record_key`] of a name, in the host's wire layout
//! ([`avenue_mod_api::Wire`]): the bytes are the ones the host writes for the same content.

use avenue_dbpf::dbpf::TGI;
use avenue_mod_api::chunked::CHUNK_BYTES;
use avenue_mod_api::{AnyAttachment, Wire, WireError};

use crate::convert::stitch::GIANT_MOD_ID;

/// The record type of the mod host's records in a save.
pub const RECORD_TYPE: u32 = 0x5c40_d001;
/// The version of a mod record's layout.
pub const RECORD_VERSION: u16 = 1;
/// The name the compatibility stamp is keyed by.
pub const COMPAT_STAMP_NAME: &str = "avenue.compat";
/// The version of the compatibility stamp's layout.
pub const COMPAT_STAMP_VERSION: u16 = 1;
/// The longest id, version or reason a stamp holds, in bytes.
const COMPAT_TEXT_MAX: usize = 1024;
/// The holder kind of a city-wide attachment.
pub const HOLDER_CITY: u8 = 0;
/// The layout byte of a chunked attachment's header.
const CHUNK_LAYOUT: u8 = 1;

/// The key a record named `id` is saved under.
pub fn record_key(id: &str) -> u32 {
    id.bytes().fold(0, |key: u32, byte| key.rotate_left(5) ^ u32::from(byte))
}

/// The key the compatibility stamp is saved under.
pub fn compat_stamp_key() -> u32 {
    record_key(COMPAT_STAMP_NAME)
}

/// One mod named by a compatibility stamp: the city needs it to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompatEntry {
    /// The mod's id.
    pub mod_id: String,
    /// The mod's version that wrote the city.
    pub version: String,
    /// Why the original game cannot open the city.
    pub reason: String,
}

/// `text` cut to at most [`COMPAT_TEXT_MAX`] bytes, on a character boundary.
fn clip(text: &str) -> &str {
    if text.len() <= COMPAT_TEXT_MAX {
        return text;
    }
    let mut end = COMPAT_TEXT_MAX;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The stamp's bytes: a `u16` version, a `u16` count, then each entry's id, version and reason, sorted by mod id with
/// one entry per id.
pub fn encode_compat_stamp(entries: &[CompatEntry]) -> Vec<u8> {
    let mut sorted: Vec<&CompatEntry> = Vec::with_capacity(entries.len());
    for entry in entries {
        match sorted.binary_search_by(|e| e.mod_id.as_str().cmp(&entry.mod_id)) {
            Ok(at) => sorted[at] = entry,
            Err(at) => sorted.insert(at, entry),
        }
    }
    let mut out = Vec::new();
    COMPAT_STAMP_VERSION.encode(&mut out);
    u16::try_from(sorted.len()).unwrap_or(u16::MAX).encode(&mut out);
    for entry in sorted.iter().take(usize::from(u16::MAX)) {
        clip(&entry.mod_id).to_owned().encode(&mut out);
        clip(&entry.version).to_owned().encode(&mut out);
        clip(&entry.reason).to_owned().encode(&mut out);
    }
    out
}

/// Reads a stamp; `None` for an unknown version, damaged bytes or bytes left over.
pub fn decode_compat_stamp(bytes: &[u8]) -> Option<Vec<CompatEntry>> {
    let mut input = bytes;
    if u16::decode(&mut input).ok()? != COMPAT_STAMP_VERSION {
        return None;
    }
    let count = u16::decode(&mut input).ok()?;
    let mut entries = Vec::with_capacity(usize::from(count).min(64));
    for _ in 0..count {
        let mut text = || String::decode(&mut input).ok().filter(|t| t.len() <= COMPAT_TEXT_MAX);
        entries.push(CompatEntry { mod_id: text()?, version: text()?, reason: text()? });
    }
    input.is_empty().then_some(entries)
}

/// One attachment of a mod record: its name, holder kind, the holder's saved id and its bytes.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SavedAttachment {
    /// The attachment's name.
    pub name: String,
    /// The holder kind ([`HOLDER_CITY`] for the city).
    pub holder: u8,
    /// The holder's saved id (0 for the city).
    pub id: u64,
    /// The attachment's bytes.
    pub bytes: Vec<u8>,
}

/// The generator state the host gives a mod whose record key is `key` when the city has no record of it yet.
pub fn seeded_generator(key: u32) -> [u32; 2] {
    [key | 1, 0x9e37_79b9]
}

/// A mod's record: version, mod id, its random generator's two words, the count, then the attachments sorted by
/// (name, holder kind, id).
pub fn encode_mod_record(mod_id: &str, generator: [u32; 2], attachments: &[SavedAttachment]) -> Vec<u8> {
    let mut sorted = attachments.to_vec();
    sorted.sort();
    sorted.dedup_by(|a, b| (&a.name, a.holder, a.id) == (&b.name, b.holder, b.id));
    let mut out = Vec::new();
    RECORD_VERSION.encode(&mut out);
    mod_id.to_owned().encode(&mut out);
    generator[0].encode(&mut out);
    generator[1].encode(&mut out);
    u32::try_from(sorted.len()).unwrap_or(u32::MAX).encode(&mut out);
    for attachment in &sorted {
        attachment.name.encode(&mut out);
        attachment.holder.encode(&mut out);
        attachment.id.encode(&mut out);
        attachment.bytes.encode(&mut out);
    }
    out
}

/// Reads a mod record back: its mod id, generator and attachments.
pub fn decode_mod_record(bytes: &[u8]) -> Result<(String, [u32; 2], Vec<SavedAttachment>), WireError> {
    let mut input = bytes;
    if u16::decode(&mut input)? != RECORD_VERSION {
        return Err(WireError::BadTag(0));
    }
    let mod_id = String::decode(&mut input)?;
    let generator = [u32::decode(&mut input)?, u32::decode(&mut input)?];
    let count = u32::decode(&mut input)?;
    let mut attachments = Vec::new();
    for _ in 0..count {
        let name = String::decode(&mut input)?;
        let holder = u8::decode(&mut input)?;
        let id = u64::decode(&mut input)?;
        let bytes = Vec::<u8>::decode(&mut input)?;
        attachments.push(SavedAttachment { name, holder, id, bytes });
    }
    if !input.is_empty() {
        return Err(WireError::Truncated);
    }
    Ok((mod_id, generator, attachments))
}

mod plan {
    #![allow(missing_docs, reason = "the macro takes no attributes; the re-export below carries the docs")]
    avenue_mod_api::chunked_attachment!(pub static BUILD_PLAN: "giant_city", "build_plan", version = 1, chunks = 32);
}

/// The build plan, as the mod's chunked city attachment: the converter writes it into the giant city's tile and the
/// mod reads it back the first time the city opens.
pub use plan::BUILD_PLAN;

/// The giant city tile's record of the mod: the build plan `plan` as [`BUILD_PLAN`]'s attachments. `None` when the
/// plan is larger than the attachment holds.
pub fn build_plan_record(plan: &[u8]) -> Option<(TGI, Vec<u8>)> {
    let attachments =
        chunked_city_attachments(BUILD_PLAN.header.name(), BUILD_PLAN.version, plan, BUILD_PLAN.chunks.len())?;
    let key = record_key(GIANT_MOD_ID);
    let tgi = TGI { type_id: RECORD_TYPE, group_id: 0, instance_id: key };
    Some((tgi, encode_mod_record(GIANT_MOD_ID, seeded_generator(key), &attachments)))
}

/// FNV-1a over `bytes`: the checksum a chunked attachment's header holds.
fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5_u32, |hash, byte| (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193))
}

/// The city attachments that hold `payload` as the chunked attachment `name` of `version`, in the layout
/// `avenue_mod_api::chunked::ChunkedAttachment` reads: a header (`name`) with the layout byte, the version, the length and
/// the checksum, then `name.0`, `name.1`, ... of at most [`CHUNK_BYTES`] each. `None` when the payload needs more than
/// `max_chunks` chunks.
pub fn chunked_city_attachments(
    name: &str,
    version: u32,
    payload: &[u8],
    max_chunks: usize,
) -> Option<Vec<SavedAttachment>> {
    let chunks: Vec<&[u8]> = payload.chunks(CHUNK_BYTES).collect();
    if chunks.len() > max_chunks {
        return None;
    }
    let city = |name: String, bytes: Vec<u8>| SavedAttachment { name, holder: HOLDER_CITY, id: 0, bytes };
    let mut header = vec![CHUNK_LAYOUT];
    header.extend_from_slice(&version.to_le_bytes());
    header.extend_from_slice(&u32::try_from(payload.len()).ok()?.to_le_bytes());
    header.extend_from_slice(&fnv1a(payload).to_le_bytes());
    let mut out = vec![city(name.to_owned(), header)];
    out.extend(chunks.into_iter().enumerate().map(|(n, chunk)| city(format!("{name}.{n}"), chunk.to_vec())));
    Some(out)
}

#[cfg(test)]
mod tests;
