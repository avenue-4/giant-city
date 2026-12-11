use avenue_mod_api::Holder;
use avenue_mod_api::testing::TestHost;

use super::*;

avenue_mod_api::chunked_attachment!(static PLAN: "giant_city", "build_plan", version = 3, chunks = 4);

fn entry(id: &str, version: &str, reason: &str) -> CompatEntry {
    CompatEntry { mod_id: id.to_owned(), version: version.to_owned(), reason: reason.to_owned() }
}

#[test]
fn record_keys_fold_every_byte_of_the_name() {
    assert_eq!(record_key(""), 0);
    assert_eq!(record_key("a"), 0x61);
    assert_eq!(record_key("ab"), (0x61 << 5) ^ 0x62);
    assert_ne!(record_key("giant_city"), record_key("giant_citz"));
    assert_eq!(compat_stamp_key(), record_key("avenue.compat"));
}

#[test]
fn a_stamp_lists_one_entry_per_mod_sorted_by_id() {
    let bytes = encode_compat_stamp(&[entry("zeta", "1", "z"), entry("alpha", "1", "old"), entry("alpha", "2", "new")]);
    assert_eq!(&bytes[..4], &[1, 0, 2, 0]);
    assert_eq!(decode_compat_stamp(&bytes), Some(vec![entry("alpha", "2", "new"), entry("zeta", "1", "z")]));
}

#[test]
fn a_stamp_clips_long_text_on_a_character_boundary() {
    let long = "é".repeat(600); // 1200 bytes
    let bytes = encode_compat_stamp(&[entry("m", "1", &long)]);
    let back = decode_compat_stamp(&bytes).unwrap();
    assert_eq!(back[0].reason.len(), 1024);
    assert!(long.starts_with(&back[0].reason));
}

#[test]
fn a_damaged_stamp_is_refused() {
    let bytes = encode_compat_stamp(&[entry("giant_city", "0.1.0", "city of 512x512 cells")]);
    for cut in 0..bytes.len() {
        assert_eq!(decode_compat_stamp(&bytes[..cut]), None, "cut at {cut}");
    }
    let mut long = bytes.clone();
    long.push(0);
    assert_eq!(decode_compat_stamp(&long), None);
    let mut version = bytes;
    version[0] = 2;
    assert_eq!(decode_compat_stamp(&version), None);
}

#[test]
fn a_mod_record_round_trips_sorted_and_without_duplicates() {
    let a = |name: &str, bytes: &[u8]| SavedAttachment {
        name: name.to_owned(),
        holder: HOLDER_CITY,
        id: 0,
        bytes: bytes.to_vec(),
    };
    let generator = seeded_generator(record_key("giant_city"));
    assert_eq!(generator[0] & 1, 1);
    assert_eq!(generator[1], 0x9e37_79b9);
    let bytes = encode_mod_record("giant_city", generator, &[a("b", b"2"), a("a", b"1"), a("b", b"2")]);
    let (id, back_generator, back) = decode_mod_record(&bytes).unwrap();
    assert_eq!((id.as_str(), back_generator), ("giant_city", generator));
    assert_eq!(back, vec![a("a", b"1"), a("b", b"2")]);
    for cut in 0..bytes.len() {
        assert!(decode_mod_record(&bytes[..cut]).is_err(), "cut at {cut}");
    }
    let mut long = bytes.clone();
    long.push(0);
    assert!(decode_mod_record(&long).is_err());
    let mut version = bytes;
    version[0] = 9;
    assert!(decode_mod_record(&version).is_err());
}

/// The attachments the converter writes are the ones `avenue_mod_api`'s chunked attachment reads in game.
#[test]
fn chunked_attachments_read_back_through_the_mod_api() {
    let payload: Vec<u8> = (0..(CHUNK_BYTES * 2 + 17)).map(|n| (n % 251) as u8).collect();
    let written = chunked_city_attachments("build_plan", 3, &payload, 4).unwrap();
    assert_eq!(
        written.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
        ["build_plan", "build_plan.0", "build_plan.1", "build_plan.2"]
    );
    assert!(written.iter().all(|a| a.holder == HOLDER_CITY && a.id == 0));
    let mut host = TestHost::new();
    for a in &written {
        host.seed_attachment(Holder::City, &a.name, &a.bytes);
    }
    assert_eq!(PLAN.get(&host, Holder::City), Some(payload.clone()));
    assert_eq!(PLAN.get_versioned(&host, Holder::City).map(|(v, _)| v), Some(3));

    // The mod api writes the same bytes for the same payload.
    let mut by_api = TestHost::new();
    PLAN.set(&mut by_api, Holder::City, &payload).unwrap();
    let mut written_by_api: Vec<(String, Vec<u8>)> = by_api
        .commands()
        .iter()
        .filter_map(|c| match c {
            avenue_mod_api::Command::Storage(avenue_mod_api::StorageCommand::SetAttachment { name, bytes, .. }) => {
                Some((name.to_string(), bytes.clone()))
            }
            _ => None,
        })
        .collect();
    written_by_api.sort();
    let mut ours: Vec<(String, Vec<u8>)> = written.into_iter().map(|a| (a.name, a.bytes)).collect();
    ours.sort();
    assert_eq!(ours, written_by_api);
}

#[test]
fn a_payload_over_the_chunk_budget_is_refused_and_an_empty_one_is_a_bare_header() {
    assert!(chunked_city_attachments("p", 1, &vec![0; CHUNK_BYTES * 2 + 1], 2).is_none());
    assert_eq!(chunked_city_attachments("p", 1, &vec![0; CHUNK_BYTES * 2], 2).unwrap().len(), 3);
    let empty = chunked_city_attachments("build_plan", 3, &[], 4).unwrap();
    assert_eq!(empty.len(), 1);
    let mut host = TestHost::new();
    host.seed_attachment(Holder::City, "build_plan", &empty[0].bytes);
    assert_eq!(PLAN.get(&host, Holder::City), Some(Vec::new()));
}
