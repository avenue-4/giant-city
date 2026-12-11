use std::path::Path;

use avenue_mod_api::testing::{TestHost, TestRegistrar};
use avenue_mod_api::{
    AnyAttachment, CliCommandEvent, Command, Holder, Hook, Hooks, JobDoneEvent, JobHost, JobId, JobKind, Rule,
    RuleKind, SettingKind, StorageCommand, WorldEditCommand,
};

use crate::convert::build_plan::BuildPlan;
use crate::convert::compat::BUILD_PLAN;
use crate::convert::fs::{MemFs, RegionArchive};
use crate::convert::seam::{EdgeMask, NetType};
use crate::job::{CONVERT, JobInput, JobOutput};
use crate::region::{BlockChoice, ConvertRequest};
use crate::{GiantCity, LARGE_CITY_TILES, MAX_CITY_SIDE, mega_city};

const MANIFEST: &str = include_str!("../mod.toml");

// ---- The hooks ----------------------------------------------------------------------------------------------------

#[test]
fn the_mod_declares_its_hooks_setting_job_and_plan() {
    let registrar = TestRegistrar::of(&GiantCity::default());
    let mut hooks = registrar.hooks().to_vec();
    hooks.sort_by_key(|hook| *hook as u32);
    assert_eq!(
        hooks,
        [
            Hook::SettingsChanged,
            Hook::JobDone,
            Hook::Enabled,
            Hook::CityOpened,
            Hook::CityClosed,
            Hook::RegionOpened,
            Hook::CityReady,
            Hook::RegionButtonPressed,
            Hook::ConfirmAnswered,
            Hook::CliCommand,
        ]
    );
    let [spec] = registrar.settings() else { panic!("{:?}", registrar.settings()) };
    assert_eq!((spec.key, &spec.kind), (LARGE_CITY_TILES, &SettingKind::Bool { default: true }));
    assert_eq!(registrar.job_kinds(), [CONVERT]);
    // The plan's header and each of its chunks.
    let attachments = registrar.attachments();
    assert_eq!(attachments.len(), 1 + BUILD_PLAN.chunks.len());
    assert!(attachments.contains(&("giant_city", BUILD_PLAN.header.name())));
}

fn rules_after(setting: Option<bool>, hook: impl Fn(&GiantCity, &mut TestHost)) -> TestHost {
    let mut host = TestHost::new();
    if let Some(on) = setting {
        host.set_bool(LARGE_CITY_TILES, on);
    }
    hook(&GiantCity::default(), &mut host);
    host
}

#[test]
fn large_cities_raise_the_games_limits_and_turning_them_off_gives_the_original_back() {
    assert_eq!(MAX_CITY_SIDE, 1024);
    let raised = [Rule::MaxCitySide(1024), Rule::MaxRegionUnits(16)];
    for hook in [
        |m: &GiantCity, h: &mut TestHost| m.enabled(h),
        |m: &GiantCity, h: &mut TestHost| m.settings_changed(h),
        |m: &GiantCity, h: &mut TestHost| m.city_opened(h),
    ] {
        for setting in [None, Some(true)] {
            let host = rules_after(setting, hook);
            assert_eq!(host.rules().iter().cloned().collect::<Vec<_>>(), raised);
            assert!(host.commands().iter().all(|c| c.check().is_ok()));
        }
        // Off: the mod's values are dropped, so the original limits hold.
        let mut host = rules_after(Some(true), hook);
        host.set_bool(LARGE_CITY_TILES, false);
        GiantCity::default().settings_changed(&mut host);
        assert!(host.rules().is_empty());
        assert_eq!(host.rules().get(RuleKind::MaxCitySide), None);
    }
}

fn plan() -> BuildPlan {
    BuildPlan {
        name: "Mega City".to_owned(),
        funds: 40_000,
        date: 2_451_545,
        networks: (0..4).map(|x| (NetType(0), x, 1, EdgeMask::EAST | EdgeMask::WEST)).collect(),
        ..BuildPlan::default()
    }
}

fn host_with_plan(bytes: &[u8]) -> TestHost {
    let mut host = TestHost::new();
    BUILD_PLAN.set(&mut host, Holder::City, bytes).unwrap();
    host.reset();
    host
}

#[test]
fn a_converted_city_builds_its_plan_once_when_it_is_ready_then_drops_it() {
    let mega = GiantCity::default();
    let mut host = host_with_plan(&plan().encode());
    mega.city_opened(&mut host);
    assert!(host.commands().iter().all(|c| matches!(c, Command::Rules(_))), "nothing is built on open");
    host.reset();
    mega.city_ready(&mut host);
    let commands = host.take_commands();
    let want = crate::replay::replay_commands(&plan()).commands;
    assert_eq!(commands[..want.len()], want[..]);
    assert_eq!(commands[0], Command::WorldEdit(WorldEditCommand::BeginBulk));
    // Then the plan is cleared, so the next open does not build it again.
    assert!(
        commands[want.len()..].iter().all(|c| matches!(c, Command::Storage(StorageCommand::ClearAttachment { .. })))
    );
    assert_eq!(BUILD_PLAN.get(&host, Holder::City), None);
    assert!(
        host.logs()[0].starts_with("giant_city: built the plan of \"Mega City\": 1 network drags"),
        "{:?}",
        host.logs()
    );
    // A second ready of the same open does nothing; nor does the next open, the plan being gone.
    mega.city_ready(&mut host);
    mega.city_closed(&mut host);
    mega.city_ready(&mut host);
    assert!(host.commands().is_empty());
}

#[test]
fn each_open_city_is_looked_at_once() {
    let mega = GiantCity::default();
    // The first city has no plan; the next one, opened after it closes, has one.
    let mut host = TestHost::new();
    mega.city_ready(&mut host);
    assert!(host.commands().is_empty());
    let mut host = host_with_plan(&plan().encode());
    mega.city_ready(&mut host);
    assert!(host.commands().is_empty(), "still the first city's open");
    mega.city_closed(&mut host);
    mega.city_ready(&mut host);
    assert_eq!(host.commands()[0], Command::WorldEdit(WorldEditCommand::BeginBulk));
}

#[test]
fn a_damaged_plan_is_dropped_without_building_anything() {
    let mut host = host_with_plan(b"not a plan");
    GiantCity::default().city_ready(&mut host);
    assert!(host.commands().iter().all(|c| matches!(c, Command::Storage(StorageCommand::ClearAttachment { .. }))));
    assert_eq!(BUILD_PLAN.get(&host, Holder::City), None);
    assert_eq!(host.logs(), ["giant_city: the city's build plan is damaged; it is dropped"]);
}

#[test]
fn the_region_view_offers_the_mega_city_button() {
    let mut host = TestHost::new();
    GiantCity::default().region_opened(&mut host);
    assert!(matches!(
        host.commands(),
        [Command::Ui(avenue_mod_api::UiCommand::RegisterRegionButton { id, .. })] if id == mega_city::BUTTON
    ));
}

#[test]
fn the_command_line_answers_its_exit_code() {
    let mega = GiantCity::default();
    let run = |host: &mut TestHost, line: &str| {
        let args = line.split_whitespace().map(str::to_owned).collect();
        mega.cli_command(host, &CliCommandEvent { args })
    };
    let mut host = TestHost::new();
    assert_eq!(run(&mut host, "convert Regions/Mine"), Some(crate::cli::EXIT_OK));
    assert_eq!(host.jobs().len(), 1);
    assert_eq!(run(&mut host, "convert"), Some(crate::cli::EXIT_FAILED));
    assert_eq!(host.jobs().len(), 1);
}

/// A job host over one input.
struct Job {
    input: Vec<u8>,
    output: Option<Vec<u8>>,
}

impl JobHost for Job {
    fn input(&self) -> &[u8] {
        &self.input
    }
    fn output(&mut self, bytes: &[u8]) {
        self.output = Some(bytes.to_vec());
    }
}

#[test]
fn the_conversion_job_runs_in_the_job_hook() {
    let fs = MemFs::new();
    crate::fixtures::write_region(&fs, Path::new("/r"), 8, 8, 4, false);
    let request = ConvertRequest {
        block: BlockChoice::FullRegion,
        name: "G".to_owned(),
        keep_others: true,
        ..Default::default()
    };
    let region = RegionArchive::of(&fs, Path::new("/r"));
    let input = JobInput { request, source: "R".into(), out: String::new(), cells: Vec::new(), region }.encode();
    let mut job = Job { input: input.clone(), output: None };
    GiantCity::default().job(CONVERT, &mut job);
    let output = JobOutput::decode(&job.output.unwrap()).unwrap();
    assert!(matches!(&output, JobOutput::Converted { city, .. } if city == "City - G.sc4"), "{output:?}");
    // A kind the mod does not know hands nothing back.
    let mut job = Job { input, output: None };
    GiantCity::default().job(JobKind(99), &mut job);
    assert_eq!(job.output, None);
}

#[test]
fn a_command_line_conversion_reports_how_it_ended() {
    let mega = GiantCity::default();
    let mut host = TestHost::new();
    let done = |output: Vec<u8>, kind| JobDoneEvent { job: JobId(5), kind, output, late_ticks: 0 };
    let ok = JobOutput::Converted { report: "giant city".into(), city: "c".into(), region: RegionArchive::default() };
    mega.job_done(&mut host, &mut done(ok.encode(), CONVERT));
    mega.job_done(&mut host, &mut done(JobOutput::Failed { message: "no".into() }.encode(), CONVERT));
    mega.job_done(&mut host, &mut done(vec![9], CONVERT));
    mega.job_done(&mut host, &mut done(Vec::new(), JobKind(2)));
    assert_eq!(host.logs().len(), 3);
    assert_eq!(host.logs()[0], "giant_city: converted\ngiant city");
    assert_eq!(host.logs()[1], "giant_city: conversion failed: no");
    assert!(host.logs()[2].starts_with("giant_city: the conversion job handed back damaged bytes: "));
}

// ---- The manifest -------------------------------------------------------------------------------------------------

#[test]
fn the_manifest_declares_a_long_job_wasm_mod_left_out_of_deterministic_runs() {
    let manifest = parse(MANIFEST, "mod.toml");
    assert_eq!(str_of(&manifest, "id"), "giant_city");
    assert_eq!(str_of(&manifest, "api"), "1.1");
    assert_eq!(str_of(&manifest, "kind"), "wasm");
    assert_eq!(str_of(sub(&manifest, "runtime"), "deterministic"), "skip");
    let jobs = sub(&manifest, "jobs");
    assert_eq!(str_of(jobs, "class"), "long");
    assert_eq!(jobs.get("memory_mb").and_then(toml::Value::as_integer), Some(1024));
    assert_eq!(jobs.get("minutes").and_then(toml::Value::as_integer), Some(30));
    let compatibility = sub(&manifest, "compatibility");
    assert_eq!(str_of(compatibility, "breaks_original_saves"), "beyond-original-size");
    assert_eq!(
        str_of(compatibility, "reason"),
        "A city larger than 256 cells uses a save layout the original game cannot load."
    );
    assert_eq!(strings_of(&manifest, "scopes"), ["city", "region"]);
}

/// Every capability the commands the mod sends need, as the game checks them.
#[test]
fn the_manifest_asks_for_what_the_mod_sends() {
    let manifest = parse(MANIFEST, "mod.toml");
    let mut capabilities = strings_of(&manifest, "capabilities");
    capabilities.sort_unstable();
    assert_eq!(
        capabilities,
        ["lots", "networks", "persistence", "rules", "sim-read", "sim-write", "ui", "world-edit-bulk", "world-write"]
    );
}

#[test]
fn the_setting_matches_the_manifest() {
    let registrar = TestRegistrar::of(&GiantCity::default());
    let manifest = parse(MANIFEST, "mod.toml");
    let setting = sub(sub(&manifest, "settings"), LARGE_CITY_TILES);
    let [spec] = registrar.settings() else { panic!() };
    assert_eq!(spec.label, str_of(setting, "label"));
    assert_eq!(str_of(setting, "kind"), "bool");
    assert_eq!(str_of(setting, "group"), "cities");
    assert_eq!(setting.get("default").and_then(toml::Value::as_bool), Some(true));
    assert_eq!(manifest_keys(), [LARGE_CITY_TILES]);
}

// ---- Locale files -------------------------------------------------------------------------------------------------

/// Every shipped locale tag with its file.
const LOCALES: [(&str, &str); 6] = [
    ("en", include_str!("../locales/en.toml")),
    ("pt-BR", include_str!("../locales/pt-BR.toml")),
    ("es", include_str!("../locales/es.toml")),
    ("de", include_str!("../locales/de.toml")),
    ("ru", include_str!("../locales/ru.toml")),
    ("zh-CN", include_str!("../locales/zh-CN.toml")),
];

fn parse(text: &str, what: &str) -> toml::Table {
    text.parse().unwrap_or_else(|error| panic!("{what} is not valid TOML: {error}"))
}

fn keys_of(table: &toml::Table) -> Vec<&str> {
    let mut keys: Vec<&str> = table.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

fn sub<'a>(table: &'a toml::Table, key: &str) -> &'a toml::Table {
    table.get(key).and_then(toml::Value::as_table).unwrap_or_else(|| panic!("missing table [{key}]"))
}

fn str_of<'a>(table: &'a toml::Table, key: &str) -> &'a str {
    table.get(key).and_then(toml::Value::as_str).unwrap_or_else(|| panic!("missing text `{key}`"))
}

fn strings_of<'a>(table: &'a toml::Table, key: &str) -> Vec<&'a str> {
    let list = table.get(key).and_then(toml::Value::as_array).unwrap_or_else(|| panic!("missing list `{key}`"));
    list.iter().map(|v| v.as_str().expect("a text")).collect()
}

/// The settings keys of `mod.toml`, in the order it declares them.
fn manifest_keys() -> Vec<String> {
    MANIFEST.lines().filter_map(|line| line.strip_prefix("[settings.")?.strip_suffix(']')).map(str::to_owned).collect()
}

/// Every text of a locale as (path, text): the mod's name and summary, each setting's label and description, each
/// group's label and each runtime string.
fn texts_of(locale: &toml::Table) -> Vec<(String, String)> {
    let mut texts = Vec::new();
    for key in ["name", "summary"] {
        texts.push((format!("mod.{key}"), str_of(sub(locale, "mod"), key).to_owned()));
    }
    for (setting, table) in sub(locale, "settings") {
        for key in ["label", "description"] {
            let table = table.as_table().expect("a setting is a table");
            texts.push((format!("settings.{setting}.{key}"), str_of(table, key).to_owned()));
        }
    }
    for (group, table) in sub(locale, "groups") {
        texts.push((format!("groups.{group}.label"), str_of(table.as_table().expect("a table"), "label").to_owned()));
    }
    for (key, text) in sub(locale, "strings") {
        texts.push((format!("strings.{key}"), text.as_str().expect("a text").to_owned()));
    }
    texts
}

#[test]
fn every_locale_covers_exactly_the_manifest_settings_groups_and_strings() {
    let mut declared = manifest_keys();
    declared.sort_unstable();
    for (tag, file) in LOCALES {
        let locale = parse(file, tag);
        assert_eq!(keys_of(&locale), ["groups", "mod", "settings", "strings"], "{tag}");
        assert_eq!(keys_of(sub(&locale, "mod")), ["name", "summary"], "{tag}");
        let settings = sub(&locale, "settings");
        assert_eq!(keys_of(settings), declared, "{tag}");
        for (key, setting) in settings {
            assert_eq!(keys_of(setting.as_table().expect("a table")), ["description", "label"], "{tag} {key}");
        }
        assert_eq!(keys_of(sub(&locale, "groups")), ["cities"], "{tag}");
        assert_eq!(keys_of(sub(&locale, "strings")), [mega_city::LABEL_KEY, mega_city::CONFIRM_KEY], "{tag}");
    }
}

#[test]
fn the_english_locale_restates_the_manifest_and_the_codes_fallbacks() {
    let manifest = parse(MANIFEST, "mod.toml");
    let english = parse(LOCALES[0].1, "en");
    assert_eq!(str_of(sub(&english, "mod"), "name"), str_of(&manifest, "name"));
    assert_eq!(str_of(sub(&english, "mod"), "summary"), str_of(&manifest, "description"));
    for key in manifest_keys() {
        let (declared, restated) = (sub(sub(&manifest, "settings"), &key), sub(sub(&english, "settings"), &key));
        assert_eq!(str_of(restated, "label"), str_of(declared, "label"), "{key}");
        assert_eq!(str_of(restated, "description"), str_of(declared, "description"), "{key}");
    }
    // Without a locale, the mod shows the same English texts.
    let strings = sub(&english, "strings");
    let mut host = TestHost::new();
    host.seed_query(
        avenue_mod_api::Query::RegionInfo,
        avenue_mod_api::QueryReply::Region(avenue_mod_api::query::RegionInfo { name: "R".into(), cities: Vec::new() }),
    );
    mega_city::MegaCity::default().offer_button(&mut host);
    let [Command::Ui(avenue_mod_api::UiCommand::RegisterRegionButton { label, .. })] = host.commands() else {
        panic!()
    };
    assert_eq!(label, str_of(strings, mega_city::LABEL_KEY));
}

#[test]
fn translations_are_real_and_keep_their_numbers() {
    let english = texts_of(&parse(LOCALES[0].1, "en"));
    for (tag, file) in &LOCALES[1..] {
        let translated = texts_of(&parse(file, tag));
        assert_eq!(translated.len(), english.len(), "{tag}");
        for ((path, original), (same_path, text)) in english.iter().zip(&translated) {
            assert_eq!(path, same_path, "{tag}");
            let limit = if path.ends_with(".label") || path.ends_with(".name") { 128 } else { 512 };
            assert!(!text.is_empty() && text.trim() == text, "{tag} {path}: empty or untrimmed");
            assert!(text.chars().count() <= limit, "{tag} {path}: over {limit} characters");
            assert!(!text.contains('!'), "{tag} {path}: exclamation mark");
            assert_ne!(text, original, "{tag} {path}: not translated");
            for number in original.split(|c: char| !c.is_ascii_digit()).filter(|run| !run.is_empty()) {
                assert!(text.contains(number), "{tag} {path}: lost the number {number}");
            }
        }
    }
}
