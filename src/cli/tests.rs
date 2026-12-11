use avenue_mod_api::testing::TestHost;
use avenue_mod_api::{
    CellXZ, Command, Date, Holder, JobId, JobKind, Money, Query, QueryReply, SettingValue, SimView, ZoneType,
};

use super::*;

fn args(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_owned).collect()
}

fn convert(line: &str) -> (String, Option<String>, ConvertRequest) {
    match parse(&args(line)) {
        Ok(CliCommand::Convert { region, out, request }) => (region, out, request),
        other => panic!("{line}: {other:?}"),
    }
}

fn error(line: &str) -> String {
    parse(&args(line)).expect_err(line)
}

#[test]
fn the_classic_block_is_the_default() {
    assert_eq!(convert("convert Regions/Mine"), ("Regions/Mine".to_owned(), None, ConvertRequest::default()));
}

#[test]
fn every_flag_and_its_older_spelling_is_read() {
    let want = ConvertRequest {
        origin: Some((2, 3)),
        block: BlockChoice::Units { width: 4, height: 16 },
        name: "Mega".to_owned(),
        keep_others: true,
        allow_empty: true,
    };
    let new = convert("convert R --size 4x16 --origin 2,3 --name Mega --out O --keep-others --allow-empty");
    assert_eq!(new, ("R".to_owned(), Some("O".to_owned()), want.clone()));
    let old = convert(
        "convert --headless R --size 4X16 --giant-origin 2,3 --giant-name Mega --giant-out O --giant-keep-others \
         --giant-allow-empty",
    );
    assert_eq!(old, new);
    let full = convert("convert R --full-region").2;
    assert_eq!(full.block, BlockChoice::FullRegion);
    assert_eq!(parse(&args("help")), Ok(CliCommand::Help));
    assert_eq!(parse(&args("--help")), Ok(CliCommand::Help));
}

#[test]
fn a_wrong_command_line_says_what_is_wrong() {
    assert_eq!(error(""), "a command is needed");
    assert_eq!(error("explode R"), "unknown command \"explode\"");
    assert_eq!(error("convert"), "convert needs a region folder");
    assert_eq!(error("convert R S"), "the region folder is given twice");
    assert_eq!(error("convert R --size"), "--size needs a value");
    assert_eq!(error("convert R --name --keep-others"), "--name needs a value");
    assert_eq!(error("convert R --size 4x4 --size 4x4"), "--size is given twice");
    assert_eq!(error("convert R --origin 1,1 --giant-origin 1,1"), "--giant-origin is given twice");
    assert_eq!(error("convert R --full-region --full-region"), "--full-region is given twice");
    assert_eq!(error("convert R --wat"), "unknown argument \"--wat\"");
    assert_eq!(error("convert R --size 4x4 --full-region"), "--size and --full-region exclude each other");
    for bad in ["0x4", "17x1", "4", "ax4", "4x-1"] {
        assert!(error(&format!("convert R --size {bad}")).contains("expected WxH region units, each 1 to 16"), "{bad}");
    }
    for bad in ["1", "-1,0", "0,-1", "a,1"] {
        assert!(error(&format!("convert R --origin {bad}")).contains("expected X,Y region units"), "{bad}");
    }
    assert!(error("convert R --full-region --origin 0,0").contains("an origin cannot be given"));
    assert!(error("convert R --name CON").contains("cannot name a city file"));
}

#[test]
fn a_conversion_starts_one_long_job_naming_the_region() {
    let mut host = TestHost::new();
    assert_eq!(run(&mut host, &args("convert Regions/Mine --full-region --out Done --name Mega")), EXIT_OK);
    let [job] = host.jobs() else { panic!("{:?}", host.jobs()) };
    assert_eq!(job.kind, CONVERT);
    let input = JobInput::decode(&job.input).unwrap();
    assert_eq!((input.source.as_str(), input.out.as_str()), ("Regions/Mine", "Done"));
    assert_eq!((input.request.block, input.request.name.as_str()), (BlockChoice::FullRegion, "Mega"));
    // The host packs the region; the mod cannot read it.
    assert!(input.region.files.is_empty() && input.cells.is_empty());
    assert_eq!(host.logs(), ["giant_city: converting \"Regions/Mine\" as job 1"]);
}

#[test]
fn a_usage_error_starts_nothing_and_help_prints_the_usage() {
    let mut host = TestHost::new();
    assert_eq!(run(&mut host, &args("convert")), EXIT_FAILED);
    assert!(host.jobs().is_empty());
    assert_eq!(host.logs(), [format!("giant_city: convert needs a region folder\n{USAGE}")]);
    let mut host = TestHost::new();
    assert_eq!(run(&mut host, &args("help")), EXIT_OK);
    assert_eq!(host.logs(), [USAGE]);
    assert!(host.jobs().is_empty());
}

/// A host that refuses every job, as the game does past its jobs per mod.
struct Refusing(TestHost);

impl SimView for Refusing {
    fn date(&self) -> Date {
        self.0.date()
    }
    fn funds(&self) -> Money {
        self.0.funds()
    }
    fn residential_population(&self) -> u32 {
        self.0.residential_population()
    }
    fn city_cells(&self) -> (u32, u32) {
        self.0.city_cells()
    }
    fn zone_at(&self, cell: CellXZ) -> Option<ZoneType> {
        self.0.zone_at(cell)
    }
    fn setting(&self, key: &str) -> Option<SettingValue> {
        self.0.setting(key)
    }
    fn attachment(&self, holder: Holder, name: &str) -> Option<Vec<u8>> {
        self.0.attachment(holder, name)
    }
    fn query(&self, q: &Query) -> QueryReply {
        self.0.query(q)
    }
}

impl SimHost for Refusing {
    fn command(&mut self, c: Command) {
        self.0.command(c);
    }
    fn rand(&mut self) -> u32 {
        self.0.rand()
    }
    fn log(&mut self, line: &str) {
        self.0.log(line);
    }
    fn spawn_job(&mut self, _kind: JobKind, _input: &[u8], _join_after_ticks: u32) -> JobId {
        JobId(0)
    }
}

#[test]
fn a_job_the_game_refuses_fails_the_command() {
    let mut host = Refusing(TestHost::new());
    assert_eq!(run(&mut host, &args("convert R")), EXIT_FAILED);
    assert_eq!(host.0.logs(), ["giant_city: the conversion job could not start"]);
}
