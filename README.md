# Giant City

An official mod for [Avenue](https://avenue4.dev), a classic city-builder rebuilt in Rust.
It ships with the game, off until you turn it on in the Mods screen.

Giant City lets a city grow past the original's 256x256 cells. A giant city covers any rectangular block of the
region's small-city tiles, each 64 cells a side: the classic 8x8 block (512x512 cells), larger squares such as 12x12
(768x768) or 16x16 (1024x1024), and rectangles such as 10x6 (640x384). With the setting off, cities stop at 256 cells
like the original's.

The mod also brings the **region converter**, which merges a block of a region's cities into one giant city. It
stitches their terrain, water, trees, networks, lots, zones, budgets and region thumbnails together. You can run it
from the region view's **Mega City** button or from the command line.

**Save compatibility:** only cities larger than the original sizes carry the mod's stamp, and the original game may
not open them. Saves of original sizes stay untouched. The manifest declares
`breaks_original_saves = "beyond-original-size"`, so the Mods screen warns before you turn the mod on.

## Settings

| Setting | Type | Default | Description |
|---|---|---|---|
| `large_city_tiles` | bool | on | **Allow cities beyond 256x256 cells.** Lets the region place a city that covers any block of small-city tiles larger than the original 4x4, from 8x8 (512x512 cells) up to 16x16 (1024x1024 cells). |

## How it works

- **Kind:** `wasm`, API 1.1. The game loads `giant_city.wasm` in its sandbox.
- **Limits:** while `large_city_tiles` is on, the mod sets the game's rules `MaxCitySide(1024)` and
  `MaxRegionUnits(16)` on `Enabled`, `SettingsChanged` and `CityOpened`. While it is off, it resets both rules, so
  the original limits hold.
- **Converted cities:** the converter writes what a merged city had built (network drags, plopped lots, zones,
  funds, date) as the mod's chunked city attachment `build_plan`. The first time the game opens that city
  (`CityReady`), the mod replays the plan with the game's own tools inside one bulk bracket: `BeginBulk`, then
  network drags, lots, zones and `FoundCity`, then `EndBulk`. It then clears the attachment, so the plan is built
  once.
- **Mega City button:** in the region view (`RegionOpened`), the mod registers the button. The button is enabled
  while the region holds more than one city and no conversion is running. Pressing it asks the player
  (`ShowConfirm`), and a yes starts the conversion job over the whole region (`--full-region --keep-others`, city
  "Mega City"). The region view shows the job's progress (`SetRegionProgress`).
- **Command line:**

  ```text
  avenue mod run giant_city convert <REGION> [--size WxH | --full-region] [--origin X,Y] [--name NAME]
                                             [--out DIR] [--keep-others] [--allow-empty]
  ```

  The older spellings `--giant-origin`, `--giant-name`, `--giant-out`, `--giant-keep-others`, `--giant-allow-empty`
  and `--headless` are accepted too. The command checks the request and starts the job. It exits 0 once the job has
  started and 2 on a usage error.
- **The conversion job** (`[jobs] class = "long"`, 1024 MB, 30 minutes) is pure. Its input carries:
  - the request;
  - the source and output folders;
  - the region's files as an archive (`AVRA`, see `src/convert/fs.rs`);
  - the network cells the host read from the city files.

  It converts the region in memory (`HostFs`), then reads the written city back and checks it against the
  converter's model. It hands back either the converted region as an archive or the reason it failed. See
  `src/job.rs` for the wire layout.
- **Deterministic runs:** `[runtime] deterministic = "skip"`. A conversion rewrites region files and a replay founds
  a city, so neither belongs in a replay or scenario run.
- **Capabilities:**

  | Capability | Used for |
  |---|---|
  | `rules` | The size limits |
  | `world-write`, `world-edit-bulk` | The bulk bracket and `FoundCity` |
  | `networks`, `lots`, `sim-write` | The replayed drags, lots and zones |
  | `persistence` | Clearing the plan |
  | `sim-read` | The region's cities |
  | `ui` | The button, the question and the progress |

### What the engine still has to provide

The mod is complete on its side of the API. Three things belong to the engine and are not exposed to guests yet:

1. **Packing the region into the job.** A guest cannot read the region folder. The engine's region-file and
   city-file services (`RegionFileService`, `CityNetworkCell`) must fill `JobInput::region` and `JobInput::cells`
   from `JobInput::source` before the job runs.
2. **Publishing the result.** When the job is done, the engine must write the returned archive to `JobInput::out`.
   For the Mega City button, `out` equals `source`, which means: back the region up, then swap it in place.
3. **Job size caps.** The engine caps a job's input at 1 MiB and its output at 16 MiB. A real region is larger than
   1 MiB, so the packing in item 1 has to happen on the host side of that cap.

The `RegionConverted` event is also the engine's to send once it publishes a converted region. The mod does not
subscribe to it yet.

## Building

You need Rust stable (edition 2024) with the `wasm32-unknown-unknown` target. Both dependencies come from crates.io,
locked with their checksums in `Cargo.lock`; no engine checkout is needed:

- [`avenue-mod-api`](https://crates.io/crates/avenue-mod-api) 0.0.1, the Avenue mod API (API line 1.1).
- [`avenue-dbpf`](https://crates.io/crates/avenue-dbpf) 0.0.1, DBPF archives and RefPack compression.

Both are pure and wasm32-clean: no libc, no threads, no engine crate.

```sh
cargo build --locked --target wasm32-unknown-unknown --release   # target/wasm32-unknown-unknown/release/giant_city.wasm
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked -- --test-threads=1
```

The tests cover:

- the converter, on synthetic regions and on a real 10-year city save (`tests/fixtures/`);
- the PNG codec of the region thumbnails;
- the job wire format;
- the command line, the Mega City button and the replay;
- the hooks, against `avenue_mod_api::testing`;
- `mod.toml` and every file in `locales/`.

Two tests need a real region folder and are ignored unless `AVENUE_REAL_REGION` names one.

## Repository layout

| Path | What it is |
|---|---|
| `mod.toml` | The manifest, byte for byte the one in the package on the registry |
| `locales/*.toml` | The settings page and the mod's texts in German, English, Spanish, Brazilian Portuguese, Russian and Simplified Chinese |
| `src/lib.rs` | The mod: hooks, rules, replay of a converted city's plan |
| `src/replay.rs` | A build plan as the game's commands |
| `src/mega_city.rs` | The region view's Mega City button |
| `src/cli.rs` | `avenue mod run giant_city convert ...` |
| `src/job.rs` | The conversion job and its wire format |
| `src/region.rs` | One conversion of a region: the block, its sources, the verified run |
| `src/convert/` | The converter itself, over a `RegionFs` (the disk, memory or the job's files) |
| `tests/fixtures/` | A real city save used by the converter's tests |

## Links

- Registry page: <https://mods.avenue4.dev/mods/giant-city>
- Mod API: <https://crates.io/crates/avenue-mod-api> (source: <https://github.com/alessandro-amos/avenue>, `crates/mod-api`)
- Modding docs: <https://docs.avenue4.dev>

## License

GPL-3.0-or-later, the license of the Avenue engine. See [LICENSE](LICENSE).

Avenue is an independent clean-room open-source project and is not affiliated with Electronic Arts Inc. or Maxis.
