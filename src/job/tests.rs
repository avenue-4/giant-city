use std::path::Path;

use super::*;
use crate::convert::build_plan::read_build_plan;
use crate::convert::compat::BUILD_PLAN;
use crate::convert::fs::MemFs;
use crate::fixtures::write_region;

fn region_of(founded: bool) -> RegionArchive {
    let fs = MemFs::new();
    write_region(&fs, Path::new("/r"), 8, 8, 4, founded);
    RegionArchive::of(&fs, Path::new("/r"))
}

fn input(request: ConvertRequest, region: RegionArchive) -> JobInput {
    let cells = vec![("City - c0_0.sc4".to_owned(), vec![NetworkCell { x: 5, z: 6, network: 0, edges: 2 | 8 }])];
    JobInput { request, source: "Regions/Mine".to_owned(), out: String::new(), cells, region }
}

fn whole(name: &str) -> ConvertRequest {
    ConvertRequest { block: BlockChoice::FullRegion, name: name.to_owned(), keep_others: true, ..Default::default() }
}

#[test]
fn the_input_round_trips_and_refuses_damage() {
    let requests = [
        whole("Mega"),
        ConvertRequest {
            origin: Some((-1, 3)),
            block: BlockChoice::Units { width: 2, height: 16 },
            ..Default::default()
        },
        ConvertRequest { allow_empty: true, ..Default::default() },
    ];
    for request in requests {
        let job = input(request, region_of(false));
        let bytes = job.encode();
        assert_eq!(JobInput::decode(&bytes), Ok(job));
        for cut in [0, 1, bytes.len() / 2, bytes.len() - 1] {
            assert!(JobInput::decode(&bytes[..cut]).is_err(), "cut at {cut}");
        }
        let mut long = bytes.clone();
        long.push(0);
        assert_eq!(JobInput::decode(&long), Err(WireError::Trailing));
        let mut version = bytes.clone();
        version[0] = 2;
        assert_eq!(JobInput::decode(&version), Err(WireError::BadTag(2)));
    }
    // An unknown block tag right after the absent origin.
    let mut bytes = input(ConvertRequest::default(), RegionArchive::default()).encode();
    assert_eq!(bytes[2], 0);
    bytes[2] = 3;
    assert_eq!(JobInput::decode(&bytes), Err(WireError::BadTag(3)));
}

#[test]
fn the_output_round_trips_and_refuses_damage() {
    let outputs = [
        JobOutput::Converted { report: "r".to_owned(), city: "City - G.sc4".to_owned(), region: region_of(false) },
        JobOutput::Failed { message: "no".to_owned() },
    ];
    for output in outputs {
        let bytes = output.encode();
        assert_eq!(JobOutput::decode(&bytes), Ok(output));
        assert!(JobOutput::decode(&bytes[..bytes.len() - 1]).is_err());
        let mut long = bytes.clone();
        long.push(0);
        assert_eq!(JobOutput::decode(&long), Err(WireError::Trailing));
        let mut tag = bytes.clone();
        tag[1] = 7;
        assert_eq!(JobOutput::decode(&tag), Err(WireError::BadTag(7)));
    }
}

#[test]
fn a_job_converts_the_region_it_carries_into_one_giant_city() {
    let output = JobOutput::decode(&run_job(&input(whole("Mega City"), region_of(true)).encode())).unwrap();
    let JobOutput::Converted { report, city, region } = output else { panic!("{output:?}") };
    assert_eq!(city, "City - Mega City.sc4");
    assert!(report.starts_with("giant city of 8x8 region units"), "{report}");
    let names: Vec<&str> = region.files.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["City - Mega City.sc4", "config.bmp"]);
    // The handed-back city carries its build plan, with the road cell the host read.
    let fs = MemFs::new();
    region.unpack(&fs, Path::new("/back")).unwrap();
    let plan = read_build_plan(&fs, Path::new("/back/City - Mega City.sc4")).unwrap().unwrap();
    assert_eq!(plan.name, "Mega City");
    assert!(plan.networks.iter().any(|&(_, x, z, _)| (x, z) == (5, 6)));
    assert!(BUILD_PLAN.capacity() >= plan.encode().len());
    // The same input converts to the same bytes.
    assert_eq!(
        run_job(&input(whole("Mega City"), region_of(true)).encode()),
        run_job(&input(whole("Mega City"), region_of(true)).encode())
    );
}

#[test]
fn a_job_that_cannot_convert_hands_back_why() {
    let message = |bytes: &[u8]| match JobOutput::decode(&run_job(bytes)).unwrap() {
        JobOutput::Failed { message } => message,
        converted @ JobOutput::Converted { .. } => panic!("{converted:?}"),
    };
    assert!(message(b"\x01junk").starts_with("the conversion job's input is damaged"));
    // No region at all: the job received nothing to read.
    let empty = message(&input(whole("Mega"), RegionArchive::default()).encode());
    assert!(empty.contains("config.bmp"), "{empty}");
    // A name that cannot name a city file.
    let bad = message(&input(whole("a/b"), region_of(true)).encode());
    assert!(bad.contains("cannot name a city file"), "{bad}");
    // An archive whose paths clash.
    let clash = RegionArchive { files: vec![("a".to_owned(), vec![1]), ("a/b".to_owned(), vec![2])] };
    let clash = message(&input(whole("Mega"), clash).encode());
    assert!(clash.starts_with("the region the conversion job received cannot be unpacked"), "{clash}");
}
