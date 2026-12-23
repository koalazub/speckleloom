# Prophesee Capture

**Native Apple Silicon macOS application for EVK4 event-camera capture, MCAP replay and derived observation in a laser-speckle tactile research workflow.**

| | |
| --- | --- |
| **Platform** | macOS on Apple Silicon (`arm64`, macOS 27.3 deployment target) · [Blood](https://github.com/anomalyco/blood) v0.0.19 (commit `2d107f137191b2c89b36998034017627a48fbf34`) · upstream `pkg/ui` · minimal Swift AppKit helpers · pinned Nix flake |
| **Sources** | **Camera** (EVK4; hardware adapters and live EVK4 validation are gated until 2026-01-05) · **Synthetic** (explicitly labeled fixtures distinct from live EVK4) · **Replay** (validated `.mcap`) |
| **Core contract** | One open stream feeds independent preview, recording, replay and derived channels. Raw sensor evidence is authoritative; MCAP is the primary analysis and replay container; derived views never replace raw or MCAP. |
| **Status** | Private research application. The product is pure Blood: `blood/` owns the app/UI and replay, MCAP, preview, recording, protocol, settings, supervisor and safety cores. There is no Rust, Cargo or Rune build or runtime path. Hardware adapters and live EVK4 acceptance remain gated until 2026-01-05; synthetic fixtures and benchmarks are not physical-camera acceptance or validated tactile trials. |

[Using the app](#using-the-app) · [Evidence model](#evidence-model) · [Benchmark comparison](#benchmark-comparison) · [Build and run](#build-and-run) · [Scope and acceptance](#scope-and-acceptance) · [Open source](#open-source)

## Using the app

The app is one native Blood window built with upstream `pkg/ui`: a left source/session rail, a centre event preview and a right inspection rail. **Preview, recording, replay and derived observation are independent operations on one open stream:** starting preview never requires recording or creates a file, and pausing preview never stops acquisition or recording.

The pure Blood shell exposes typed surfaces: Capture (event preview and recording/safety rail), Settings, Camera Controls, Recording Context, Provenance, About, Replay (Controls, Timeline, Needle, Piezo) and the Source/Setup/Bench rail tabs. Hardware adapters are not yet validated; values without confirmed supervisor data remain truthfully `Unknown` or `Unavailable`, and controls that require the supervisor never fabricate hardware state.

| Surface | What it provides | Truthful state contract |
| --- | --- | --- |
| **Capture / Event preview** | Event preview pane with frame status, pause/resume and fit controls; ON/OFF event palette (ON `255,205,0`, OFF `0,184,255`), sensor clock and sequence when a frame exists. Pure Blood preview accumulator. | Frames render only from real acquisition/replay or an explicitly labeled synthetic fixture. "No preview frame yet" remains until a frame is rendered; sample data is never shown as live hardware. |
| **Source / Setup / Bench** | Source selection (`Camera`, `Synthetic`, `Replay`), open recording, destination folder, recording preparation; bench device checks, Wavegen 33521A and oscilloscope DSO-X 2024A targets, Wavegen/scope parameters and presets, piezo/LVDT/needle settings, bench display darkening/restore and shaker arm/disarm. | Optional peripherals are status, not blocking alarms. Operations that require a device fail closed with an actionable typed reason. Unresolved values stay `Unknown`/`Unavailable`. |
| **Settings** | Startup source and window size, recordings destination folder, preview appearance/accumulation/default centre view, needle channel and soft limits, playback shortcuts, bench instruments and presets, developer metrics. | Changes commit only after the supervisor confirms them; unconfirmed values stay `Unknown`/`Unavailable`. |
| **Camera Controls** | Live sensor settings, sensor masks (X/Y/pixel/intersection), presets and defaults, preview display state, hot-pixel check (profile, candidates, calibration status; Check Hot Pixels, Apply Selected Mask, Calibrate and Record) and diagnostics (requested, applied shadow, driver returned and hardware readback; Copy Diagnostics). | Requested, driver-returned, shadow and hardware-readback values stay distinct; missing readback is `Unknown`/`Unavailable`, never zero or fabricated. Hardware validation remains gated. |
| **Recording Context** | Declarations for recording intent, loading mode, calibration status and operator notes. | Unknown is distinct from not-applicable; quantities carry units. Declarations are operator declarations, not validation, and freeze at recording start until finalization or source shutdown. Editing requires the supervisor. |
| **Provenance** | Read-only saved-MCAP summary: file path/format, declaration/context/intent, configuration provenance (requested/applied/driver-returned/hardware readback), validation (completion, event/trigger counts, source SHA-256), legacy declarations and inspection notes. | "No recording has been inspected" until a recording is opened. Inspection reads without modifying the source file. |
| **About** | Application name, version, platform and open-source credits; bundled third-party notices. | Version and platform stay `Unknown` until supplied by build metadata. |
| **Replay** | Controls, Timeline, Needle and Piezo sections for replay input; pure Blood replay core validates MCAP headers/statistics/chunks, decodes zstd chunks, builds seek and activity indexes and applies non-destructive filters. | Data, needle and piezo observations appear only from real replay input through the supervisor; empty/unavailable states are explicit. The source MCAP is immutable. |
| **Safety — Disarm Shaker / E-stop boundary** | Dedicated typed safety core and destructive `Disarm Shaker` command (`OUTPut OFF` + sync off + readback) across recording stop/failure, quit/window close, session end, shutdown, source switch, toggle-off, LVDT interlock and manual disarm. | Arm validation requires confirmed envelope, load, voltage-limit and readback state. Output state is `Unknown`, `ConfirmedOn`, `ConfirmedOff`, `DisarmPending` or `Faulted`; a lost/unknown link never displays `OFF` and warns to verify the amplifier physically. Shutdown sequences flush recording, disarm Wavegen, restore bench displays and reap workers with deadlines; exit/source-switch is blocked while disarm is pending or faulted. Physical E-stop and illuminated-experiment safety remain separate apparatus gates. |

### Interaction and accessibility

Layouts are pane-based using upstream `pkg/ui` pane primitives. Style metrics use rem tokens resolved through the active rem size derived from viewport width; panels switch between docked rails and a scrollable stacked layout rather than clipping. Dark and light themes use semantic contrast tokens meeting WCAG AA (4.5:1 text, 3:1 non-text). Interactive controls expose visible focus indicators, minimum 24 pt targets, accessible names/roles/headings/selected/disabled states, Escape dismissal for overlays and system reduced-motion/high-contrast/theme preferences. Notifications render in overlays or trays with dismiss/recovery actions and never move or resize the layout; nested scrollable panes contain wheel and trackpad input. Controls that require the native supervisor show a non-layout-shifting notice and change no hardware state.

## Evidence model

One open stream feeds preview, recording, raw evidence, derived spool/visualization and replay through independent typed lifecycles and failure states. A failed derived or visualization channel never deactivates acquisition, raw recording, spooling or another channel's recovery. Every queue, buffer, cache and bucket bounds actual owned payload bytes.

- **Raw sensor evidence** is the authoritative acquisition record. The pure Blood supervisor and pipeline keep raw evidence and spooling as independent channels so derived or visualization failures cannot deactivate raw capture or recovery.
- **MCAP** is the primary analysis and replay container. The pure Blood recording and MCAP cores use `speckle-bin-v1` topics `/events` (`EVB1`), `/triggers` (`TRG1`), `/piezo/samples` (`PZO1`), `/lvdt/samples` (`LVD1`), `/clock/anchors` (`CLK1`), derived `/dsp/rates` (`RTE1`) and optional `/dsp/frames` (`FRM1`). Sensor payload timestamps use sensor-clock microseconds; MCAP log/wall timestamps stay separate. External trigger packets are captured rather than discarded. Zstd-compressed chunks decode through Blood `std.compress.zstd`; file, settings and clock paths use Blood `std.sys.Fs` and `std.sys.Clock`.
- **Recording** is independent of preview. The recording topic registry is typed and extensible: adding a channel is one schema/variant plus its producer call site, never new string-match arms. Recording context freezes at start; stop flushes, finalizes, syncs and closes the record before reporting success while preview continues.
- **Replay** validates MCAP structure, declared counts and summary statistics before consuming chunks; bounded batches cap events, triggers and time span. Replay filters cover temporal range, spatial ROI, polarity, per-pixel refractory and spatiotemporal neighbor stages, and reject invalid bounds. Unavailable, empty and failed replay states stay distinct.
- **Preview** is a bounded replace-latest accumulator with a 10-bucket time histogram, a 200,000-event batch limit and a 201,326,592-byte memory bound. The synthetic generator is deterministic and labeled; preview truth checks compare CPU and rendered pixels against the fixed ON/OFF palette. Preview never substitutes synthetic data for live frames.
- **Protocol and diagnostics** use a pure Blood typed protocol envelope (`PCAP`, version 1, 4 MiB payload limit) validated for bounds, identifier, version, payload type, dimensions and sequence before consumption. Diagnostics group by device identity, acquisition health, recording, preview and visualization; units stay in field names, unknown stays unknown and source/lifecycle variants are enums rather than string comparisons.
- **Derived visualization** (Rerun `.rrd` files and views) is never authoritative and never replaces raw or MCAP. The supervisor models the Rerun channel lifecycle independently from acquisition and recording.

## Benchmark comparison

Three cohorts have been measured on the same machine and fixtures using the benchmark contract in [docs/benchmarks.md](docs/benchmarks.md). The retained evidence compares legacy implementations with the intermediate Rune-with-Blood cohort; it is not a pure-Blood-only measurement yet.

| Cohort | Identity | Role in comparison | Evidence |
| --- | --- | --- | --- |
| **1 · GPUI baseline** | GPUI commit `24ed3a8f` | Original GPUI implementation; no event-preview benchmark harness. | `live-gpui.json`, `replay-baseline.json` |
| **2 · Rune before Blood** | Rune commit `3fadaf10`, Rune pin `8d5f857` | Rune rewrite before the Blood backend. | `live-rune.json`, `replay-current.json` (median of `replay-clean-1..15.json`) |
| **3 · Rune with Blood v0.0.19** | Blood v0.0.19 commit `2d107f137191b2c89b36998034017627a48fbf34`, Rune pin `080b6271` | Rune shell with Blood UI plus hybrid Rust FFI/Metal backend; superseded pre-pure-Blood cohort, not the pure Blood app. | `live-blood.json`, `replay-blood.json`, `blood-event-render.json`, `blood-bundle.json` |

### Live desktop — median of 5 independent sequential trials

Measured through the `measure_launch` harness in 5 independent sequential trials per cohort (not paired or interleaved, and not sandboxed), with a 2 s settle and a 4 s idle CPU window; launch is the first on-screen CGWindow proxy, not the first painted event pixel. Raw samples show spread: GPUI launch 350.5–430.8 ms, Rune before Blood 255.9–327.5 ms and Rune with Blood 239.7–1082.0 ms (trial 1 is a 1082.0 ms outlier; its other four trials are 239.7–277.4 ms). The retained live JSONs do not record host/OS/profile/command identity or artifact hashes.

| Metric | GPUI `24ed3a8f` | Rune before Blood `3fadaf10` | Rune with Blood v0.0.19 |
| --- | ---: | ---: | ---: |
| Launch to first window (ms) | 363.2 | 319.7 | 273.7 |
| Idle CPU (% core) | 153.3 | 111.3 | 2.0 |
| Settled RSS (MiB) | 94.4 | 90.3 | 79.7 |
| Window bounds (pt) | 990×750 | 990×720 | 1100×800 |

Measurement dates: GPUI/Rune live evidence `2026-12-20`; Rune with Blood live evidence `2026-12-23`. Window geometries differ across cohorts. GPUI and Rune live were Nix-packaged app bundles with five helper binaries; the Rune with Blood live measurement used the 3,146,048-byte target executable inside a 4,145,152-byte (4048 KiB) ad-hoc-signed minimal launch wrapper, not an installer-packaged bundle (`bundle_bytes` is `null` in `blood-bundle.json`). Bundle-size and packaging comparisons are therefore asymmetric; no competitive ranking or single-run launch superiority claim is supported.

### Replay — same 1,000,000-event MCAP fixture

Fixture: 2,018,471 bytes, 1,000,000 events, 10 triggers, 11 chunks, 500 batches, 64 seeks. GPUI baseline is one frozen debug run from 2026-12-19 (`replay-baseline.json`); Rune before Blood and Rune with Blood are medians of 15 clean debug runs. GPUI n=1 provides no dispersion. Rune before Blood raw runs (`replay-clean-1..15.json`) show substantial spread: sequential throughput 6.30–12.15 M ev/s (median 8.05), seek p50 36.9–47.7 ms, seek p95 56.9–61.9 ms, open 7.1–18.8 ms, first batch 5.6–16.0 ms. Rune with Blood records `_runs: 15` but raw per-run files, dispersion, timestamps and source hashes are absent from the retained evidence. Current pure Blood replay `open_ms` excludes chunk decode, so open-time scope differs from the legacy/FFI evidence. See [docs/benchmarks.md](docs/benchmarks.md) for field definitions, schema differences and provenance gaps.

| Metric | GPUI baseline (n=1 frozen) | Rune before Blood (n=15 median) | Rune with Blood (n=15 median) |
| --- | ---: | ---: | ---: |
| Open fixture (ms) | 18.9 | 13.4 | 17.6 |
| First batch (ms) | 9.7 | 14.0 | 13.9 |
| Sequential 1M events (ms) | 92.3 | 124.2 | 113.0 |
| Sequential throughput (M ev/s) | 10.83 | 8.05 | 8.85 |
| Seek first batch p50 / p95 (ms) | 48.3 / 94.1 | 42.8 / 59.0 | 40.7 / 59.0 |
| Peak retained (bytes) | 2,134,440 | 2,134,440 | 2,134,456 |

### Event render — synthetic EVK4-shaped fixture, not live hardware

Fixture: 1280×720, 10 ms accumulation window, 60 frames × 50,000 events/frame = 3,000,000 events. GPUI has no event-preview benchmark harness; no GPUI event-render numbers exist.

| Path | Frame latency p50 / p95 | Throughput | Pixel truth |
| --- | --- | --- | --- |
| **Rune native preview** (`event-render.json`, Rune pin `080b6271`) | CPU histogram 40.80 / 43.79 ms; Metal histogram 10.92 / 11.55 ms; Rune prepare 4.67 / 5.68 ms | CPU 1.42 M ev/s; Metal 4.89 M ev/s (3.43× CPU) | 0 coordinate, polarity, CPU/Metal pixel, invalid-code or palette mismatches; 60/60 frames accepted, 0 rejected; ON `255,205,0`, OFF `0,184,255`; positive 14,940, negative 14,939 pixels |
| **Hybrid Blood app FFI backend + Metal UI** (`blood-event-render.json`; superseded evidence) | Backend step 20.73 / 22.34 ms; total frame 29.33 / 35.60 ms; texture upload 3.06 / 4.17 ms; UI step 0.77 / 1.45 ms; present 5.09 / 8.53 ms | UI 1.56 M ev/s | 0 mismatches over 921,600 pixels (921,594 background, 3 positive, 3 negative, 0 other); palette and readback truth OK |

Caveats: `event-render.json` measures the Rune native preview pipeline on Rune pin `080b6271` (the cohort 3 pin, not cohort 2's `8d5f857`) in an optimized test-profile bench. Rune pre-generates its 3M events outside timing and measures only accumulator CPU/Metal histograms plus simulated queue preparation, with no texture upload, UI or present stage; its bars are wall-clock averages (Metal 4.89 M ev/s versus a 4.58 M ev/s p50-implied value from 50,000 events per 10.92 ms). The hybrid Blood evidence measures an end-to-end app frame (backend step, upload, UI step, present); its 1.56 M ev/s is measured UI throughput, while the derived backend-stage rate (about 2.41 M ev/s = 50,000 ÷ 20.725 ms) is not an end-to-end measurement. The pure Blood `Preview.step_synthetic` path also generates 50,000 events and allocates its event buffer inside the timed backend step, so final refresh must align or clearly separate stages before comparison. Truth scopes are also distinct: Rune's 12-event truth fixture is separate from its 3M-event CPU/Metal pixel-parity workload; Blood's full-frame 921,600-pixel readback compares a sparse truth frame with 6 non-background pixels (3 positive, 3 negative) on a 921,594-pixel background against the rendered frame (see [docs/benchmarks.md](docs/benchmarks.md)). Both use the same synthetic fixture, not live EVK4. The current `blood-event-render.json` and `blood-bundle.json` are hybrid FFI/Metal evidence whose binary contains Rust native replay/preview symbols; final pure-Blood evidence replaces them and superseded hybrid evidence is archived separately.

The local poster `snapshots/00-benchmark-comparison.png` is the social-media visualization source. It is ignored and local only (not hosted and not an HTML wrapper). The current poster is a 2400×2389 PNG with no SVG, generated by a temporary Python/PIL script off the `just` surface; the audit recorded contrast failures (2.72:1–4.47:1 on secondary text, labels and pills), essential text at 10.2–11.8 px, an unsupported "24/24 passed" label derived from a regex declaration count rather than test execution, an inaccurate "ui v0.0.19" label (the package metadata version is 0.1.0 pinned from Blood tag v0.0.19), and hardcoded historical executable sizes that differ from disk measurements. **The pure Blood final cohort refresh is pending `pcap-w8j.13`:** it must rerun all cohorts with aligned/recorded profiles and stages, archive superseded hybrid evidence, regenerate the local poster from pure-Blood evidence with a Blood-native reproducible generator on the `just` surface (accessible contrast, legible type, verified labels and JSON-to-poster audit), and update this summary and [docs/benchmarks.md](docs/benchmarks.md). Current numbers come only from retained evidence JSONs; do not fabricate, infer or backfill missing cells, and make no competitive single-run claims. Synthetic and replay benchmarks do not qualify live EVK4 performance or hardware acceptance, which remains gated until 2026-01-05.

## Build and run

### Environment

The repository-local Nix flake and `flake.lock` are the only toolchain authority. Blood v0.0.19 is pinned to commit `2d107f137191b2c89b36998034017627a48fbf34` in `tools/blood-pin.toml`, `blood/package.lock` and `flake.nix`; the flake exposes the pinned Blood compiler and pure Blood applications. Upstream `pkg/ui` packages resolve from that pinned commit into the ignored `blood/.blood/` cache, which is not source. Use the `just` task surface; do not invoke compilers, generators or package managers directly. The repository ships `.envrc` for nix-direnv 3.0+ (`direnv allow` once, `direnv reload` after flake changes), or enter `nix develop`.

Blood language, standard-library and package/UI claims follow https://blood-lang.org, https://blood-lang.org/llms.txt and the pinned Blood v0.0.19 references. **Swift is the deliberate exception:** the minimal AppKit helpers in `tools/appkit-bridge` and `tools/application-control` use the host Xcode Swift/SwiftPM toolchain through `tools/system-exec.nu` because nixpkgs Swift does not match the macOS 27 SDK. Do not add nixpkgs Swift or lower the macOS 27.3 deployment target. Blood v0.0.19's pinned `pkg/ui` macOS host is upstream Objective-C fetched only into ignored `blood/.blood/pkgs/...`; no `.m` or `.mm` files are tracked here. Do not add tracked Objective-C or claim a Swift-only Blood host; if strict Swift-only hosting is required, Blood `pkg/ui` `WindowHost` must be replaced.

### Common tasks

| Command | Purpose |
| --- | --- |
| `just build` | Build the pure Blood application through the pinned task surface (alias of `blood-build`). |
| `just blood-check` | Check the Blood package with the pinned Blood v0.0.19 compiler only. |
| `just blood-test` | Run pure Blood tests (including shell, visual, safety and benchmark tests) with the pinned compiler only. |
| `just blood-build` | Build the pure Blood executable to `target/prophesee-capture`. |
| `just blood-run [ARGS]` | Run the Blood app/CLI through the pinned compiler runner; forwards benchmark arguments. |
| `just blood-app` | Build the Nix pure Blood application bundle output. |
| `just swift-build`, `just swift-test` | Build or test the minimal Swift AppKit/application-control helpers with host Xcode Swift. |
| `just test` | Run `blood-test` and `swift-test`. |
| `just check-fast` | Parse/format-check Nix, verify Blood pins, run `blood-check`, `blood-test` and `swift-test`; no packaging and no camera access. |
| `just check` | Full software gate: `check-fast`, `blood-build`, `package` and `package-check`; does not access camera hardware. |
| `just package` | Build the packaged macOS application bundle through the pinned Nix task surface. |
| `just package-check` | Verify the bundle and installer checks without installing. |
| `just run` | Launch the packaged application through the pinned task surface. |
| `just install` | Install the exact packaged artifact into `/Applications`: stage, verify signatures, gracefully stop/replace with rollback, retain the Nix closure and relaunch. Never manually quit, kill, sleep on or relaunch the app around this recipe. |
| `just blood-pin-check` | Verify Blood v0.0.19 pin agreement across `tools/blood-pin.toml`, `flake.nix` and `blood/package.lock`. |
| `just clean` | Remove target build artifacts and the ignored `blood/.blood` package cache. |
| `just bench-replay INPUT OUTPUT [SEEKS=100]` | Run pure Blood `--bench-replay` from `target/prophesee-capture`. |
| `just bench-event-render OUTPUT_JSON SCREENSHOT_PNG [FRAMES=60]` | Run pure Blood `--bench-event-render` from `target/prophesee-capture`. |
| `just benchmark-report INPUT [OUTPUT_DIR=target/bench-evidence] [SEEKS=100] [FRAMES=60]` | Run both pure Blood benchmarks and write `replay.json`, `event-render.json` and `event-render.png` under `OUTPUT_DIR`. |

`just check` and `just package` do not install over the running app or access camera hardware. `just package` and `just install` are the sole supported distribution paths and require the Nix closure. The app is locally ad-hoc signed unless a separate Developer ID/notarization gate is completed; local installation does not imply notarization, publication or permission to push.

### Benchmark CLI

```sh
just blood-build
just bench-replay INPUT.mcap OUTPUT.json 100
just bench-event-render OUTPUT.json SCREENSHOT.png 60
just benchmark-report INPUT.mcap target/bench-evidence 100 60
target/prophesee-capture --bench-replay INPUT.mcap OUTPUT.json [SEEK_SAMPLES]
target/prophesee-capture --bench-event-render OUTPUT.json SCREENSHOT.png [FRAMES]
```

`--bench-replay` defaults to 100 seek samples; `--bench-event-render` defaults to 60 frames and writes both the JSON report and screenshot PNG. `just benchmark-report` runs both and prints the report paths. `just blood-run` forwards the same arguments through the pinned task surface. Report fields, fixture identity, metric definitions and the pure-Blood refresh contract are in [docs/benchmarks.md](docs/benchmarks.md).

### Where things live

| Path | Contents |
| --- | --- |
| `blood/` | Pure Blood v0.0.19 app/UI and cores: shell/panes/layout/palette/responsive/plots, preview, MCAP, replay, recording, filters, pipeline, protocol, settings, supervisor, hardware, safety, platform, diagnostics, visual contracts, benchmark and CLI entry points, package manifest and lock, and tests. `blood/.blood/` is the ignored pinned package cache. |
| `tools/appkit-bridge`, `tools/application-control` | Minimal Swift AppKit/IOKit helpers and application-control executable, built with host Xcode Swift; `tools/system-exec.nu` isolates host Swift calls from Nix-injected variables. |
| `tools/blood-pin.toml`, `tools/blood-pin-check.nu` | Pinned Blood v0.0.19 authority and pin check. |
| `flake.nix`, `flake.lock`, `nix/` | Pinned Nix toolchain, pure Blood application outputs and installer/packaging definitions. |
| `docs/benchmarks.md` | Three-cohort benchmark contract, shared and differing methodology, metric definitions, truth-check scopes, current results, provenance gaps, poster audit/refresh requirements and rerun instructions. |
| `THIRD_PARTY_NOTICES.md` | Upstream versions, licenses, repositories and historical benchmark attribution. |
| `snapshots/00-benchmark-comparison.png` | Local ignored benchmark comparison poster (social-media visualization source; not hosted and not an HTML wrapper). |

## Scope and acceptance

- **Private research scope.** The repository and remote are private. Do not publish, open public PRs, upload credentials, recordings or proprietary artifacts, or import the Qt 6 EBplus UI. Evaluate non-Qt OpenEB only when useful off the recording/UI critical path. REA analysis requires a specific, legitimately obtained artifact and applicable authorization; otherwise record the deferral without blocking software work. Do not edit the dissertation from this project.
- **Task authority.** Beads epic `pcap-w8j` owns work, decisions, evidence and acceptance. Use `bd prime`, `bd children pcap-w8j --sandbox` and `bd show <id> --sandbox`, and record operations/evidence on the owning issue. The parent closes work only after independent verification; this README is not a status ledger.
- **Separate acceptance gates.** Source/tests, packaged/staged/installed bundle verification, visible interaction/responsive layout/accessibility/themes, live EVK4 visual/performance acceptance and apparatus/contact-timing/illuminated-safety/research qualification are distinct. Live EVK4 acceptance requires screenshots of the installed app and Rerun with actual EVK4 data, a preview-only no-file check, recording readback, replay, pause/resume, clean shutdown and post-execution signature verification; a locked screen blocks visual acceptance. Build success, a PID, upstream counters or paint callbacks do not prove visible event pixels. Synthetic fixtures, Blood `--bench-replay`/`--bench-event-render`, the local-only `snapshots/00-benchmark-comparison.png` poster and replay benchmarks do not qualify live performance, sensor safety or a research trial; synthetic EVK4 fixtures are distinct from live EVK4 hardware, and live EVK4 acceptance remains gated until 2026-01-05. Performance claims need target-device measurements with real EVK4 load and are recorded on the owning bead.

## Open source

Prophesee Capture is built on [Blood](https://github.com/anomalyco/blood) v0.0.19 (MIT), pinned at commit `2d107f137191b2c89b36998034017627a48fbf34`, with upstream `pkg/ui` (locked package metadata version `0.1.0` at Blood tag `v0.0.19`), minimal project Swift AppKit helpers built with host Xcode Swift, and macOS system frameworks. Derived visualization retains the independent Rerun 0.43.2 viewer (MIT OR Apache-2.0) bundled as `Rerun.app` in the packaged application. Historical benchmark comparison evidence references GPUI (Apache-2.0) and Rune (MIT) cohorts; neither is shipped.

Versions, licenses, repositories and bundled attribution are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
