use avenue_mod_api::query::{RegionCity, RegionInfo};
use avenue_mod_api::testing::TestHost;
use avenue_mod_api::{Date, JobId, JobKind, Money};

use super::*;
use crate::convert::fs::RegionArchive;

fn city(name: &str, tile: [u32; 2]) -> RegionCity {
    RegionCity {
        name: name.to_owned(),
        tile,
        size: 64,
        residents_by_wealth: [0; 3],
        commercial_jobs: 0,
        industrial_jobs: 0,
        funds: Money(0),
        mayor_rating: 0,
        date: Date::default(),
        established: true,
        current: false,
    }
}

fn region_host(cities: usize) -> TestHost {
    let mut host = TestHost::new();
    let cities = (0..cities).map(|i| city(&format!("c{i}"), [u32::try_from(i).unwrap(), 0])).collect();
    host.seed_query(Query::RegionInfo, QueryReply::Region(RegionInfo { name: "Mine".to_owned(), cities }));
    host
}

fn button(enabled: bool, label: &str) -> Command {
    Command::Ui(UiCommand::RegisterRegionButton { id: BUTTON.to_owned(), label: label.to_owned(), enabled })
}

fn progress(done: u32) -> Command {
    Command::Ui(UiCommand::SetRegionProgress { id: TASK.to_owned(), done, total: 1 })
}

fn press(mega: &MegaCity, host: &mut TestHost, id: &str) {
    mega.button_pressed(host, &RegionButtonEvent { id: id.to_owned() });
}

fn answer(mega: &MegaCity, host: &mut TestHost, id: &str, yes: bool) {
    mega.confirm_answered(host, &ConfirmAnsweredEvent { id: id.to_owned(), yes });
}

fn done(job: u32, kind: JobKind, output: Vec<u8>) -> JobDoneEvent {
    JobDoneEvent { job: JobId(job), kind, output, late_ticks: 0 }
}

#[test]
fn the_button_is_enabled_only_for_a_region_of_several_cities() {
    let mega = MegaCity::default();
    for (cities, enabled) in [(0, false), (1, false), (2, true), (9, true)] {
        let mut host = region_host(cities);
        mega.offer_button(&mut host);
        assert_eq!(host.commands(), [button(enabled, LABEL)], "{cities} cities");
    }
    // A game that cannot say what the region holds offers it disabled.
    let mut host = TestHost::new();
    mega.offer_button(&mut host);
    assert_eq!(host.commands(), [button(false, LABEL)]);
    // The label comes from the mod's locale.
    let mut host = region_host(2);
    host.set_text(LABEL_KEY, "Megacidade");
    mega.offer_button(&mut host);
    assert_eq!(host.commands(), [button(true, "Megacidade")]);
}

#[test]
fn pressing_the_button_asks_first_and_only_a_yes_starts_the_job() {
    let mega = MegaCity::default();
    let mut host = region_host(4);
    host.set_text(CONFIRM_KEY, "Sure?");
    press(&mega, &mut host, "other_button");
    assert!(host.commands().is_empty());
    press(&mega, &mut host, BUTTON);
    assert_eq!(
        host.take_commands(),
        [Command::Ui(UiCommand::ShowConfirm { id: CONFIRM.to_owned(), text: "Sure?".into() })]
    );
    answer(&mega, &mut host, CONFIRM, false);
    answer(&mega, &mut host, "other_question", true);
    assert!(host.commands().is_empty() && host.jobs().is_empty());
    answer(&mega, &mut host, CONFIRM, true);
    let [job] = host.jobs() else { panic!("{:?}", host.jobs()) };
    assert_eq!((job.kind, job.join_after_ticks), (CONVERT, 0));
    let input = JobInput::decode(&job.input).unwrap();
    let want = ConvertRequest {
        block: BlockChoice::FullRegion,
        name: CITY_NAME.to_owned(),
        keep_others: true,
        ..ConvertRequest::default()
    };
    assert_eq!(input.request, want);
    assert_eq!((input.source.as_str(), input.out.as_str()), ("Mine", "Mine"));
    assert_eq!(input.region, RegionArchive::default());
    assert!(mega.running());
    assert_eq!(host.take_commands(), [progress(0), button(false, LABEL)]);
    // While it runs, the button and a second yes do nothing.
    press(&mega, &mut host, BUTTON);
    answer(&mega, &mut host, CONFIRM, true);
    assert!(host.commands().is_empty());
    assert_eq!(host.jobs().len(), 1);
}

#[test]
fn a_region_of_one_city_is_not_converted_even_when_asked() {
    let mega = MegaCity::default();
    let mut host = region_host(1);
    press(&mega, &mut host, BUTTON);
    answer(&mega, &mut host, CONFIRM, true);
    assert!(host.commands().is_empty() && host.jobs().is_empty());
}

#[test]
fn the_finished_job_completes_the_task_and_offers_the_button_again() {
    let mega = MegaCity::default();
    let mut host = region_host(4);
    answer(&mega, &mut host, CONFIRM, true);
    let id = host.jobs()[0].id;
    host.take_commands();
    // Another kind or another job is not the conversion.
    assert!(!mega.job_done(&mut host, &done(id.0, JobKind(2), Vec::new())));
    assert!(!mega.job_done(&mut host, &done(id.0 + 1, CONVERT, Vec::new())));
    assert!(host.commands().is_empty() && mega.running());
    let output =
        JobOutput::Converted { report: "giant city of 8x8".into(), city: "x".into(), region: RegionArchive::default() };
    assert!(mega.job_done(&mut host, &done(id.0, CONVERT, output.encode())));
    assert!(!mega.running());
    assert_eq!(host.take_commands(), [progress(1), button(true, LABEL)]);
    assert_eq!(host.logs().last().unwrap(), "giant_city: mega city written\ngiant city of 8x8");
    // The same job does not finish twice.
    assert!(!mega.job_done(&mut host, &done(id.0, CONVERT, output.encode())));
}

#[test]
fn a_failed_or_damaged_job_is_reported() {
    for (output, want) in [
        (
            JobOutput::Failed { message: "no config.bmp".into() }.encode(),
            "giant_city: the mega city failed: no config.bmp",
        ),
        (b"\x09".to_vec(), "giant_city: the mega city job handed back damaged bytes: "),
    ] {
        let mega = MegaCity::default();
        let mut host = region_host(4);
        answer(&mega, &mut host, CONFIRM, true);
        let id = host.jobs()[0].id;
        assert!(mega.job_done(&mut host, &done(id.0, CONVERT, output)));
        assert!(host.logs().last().unwrap().starts_with(want), "{:?}", host.logs());
        assert!(!mega.running());
    }
}

/// The game refuses the job: nothing runs and the button stays as it was.
#[test]
fn a_refused_job_leaves_nothing_running() {
    struct Refusing(TestHost);
    impl SimView for Refusing {
        fn date(&self) -> Date {
            self.0.date()
        }
        fn funds(&self) -> Money {
            self.0.funds()
        }
        fn residential_population(&self) -> u32 {
            0
        }
        fn city_cells(&self) -> (u32, u32) {
            (0, 0)
        }
        fn zone_at(&self, _cell: avenue_mod_api::CellXZ) -> Option<avenue_mod_api::ZoneType> {
            None
        }
        fn setting(&self, _key: &str) -> Option<avenue_mod_api::SettingValue> {
            None
        }
        fn attachment(&self, _holder: avenue_mod_api::Holder, _name: &str) -> Option<Vec<u8>> {
            None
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
            0
        }
        fn log(&mut self, line: &str) {
            self.0.log(line);
        }
        fn spawn_job(&mut self, _kind: JobKind, _input: &[u8], _join_after_ticks: u32) -> JobId {
            JobId(0)
        }
    }
    let mega = MegaCity::default();
    let mut host = Refusing(region_host(4));
    mega.confirm_answered(&mut host, &ConfirmAnsweredEvent { id: CONFIRM.to_owned(), yes: true });
    assert!(!mega.running());
    assert!(host.0.commands().is_empty());
    assert_eq!(host.0.logs(), ["giant_city: the mega city conversion could not start"]);
}
