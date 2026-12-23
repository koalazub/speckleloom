# Prophesee Capture

**Native Apple Silicon macOS app for EVK4 event-camera acquisition, read-only MCAP replay, and derived Rerun observation in a laser-speckle tactile research workflow.**

| | |
| --- | --- |
| **Platform** | macOS on Apple Silicon (macOS 27.3 deployment target) · [Blood](https://github.com/anomalyco/blood) v0.0.19 (direct app migration in progress) · minimal Swift AppKit helpers · legacy Rust/Rune context pending removal |
| **Sources** | **Camera** (EVK4; live hardware supervisor wiring into Blood is in progress) · **Replay** (`.mcap`, or `.evt3` recovery) · **Synthetic** (explicitly labeled fixtures distinct from live EVK4) |
| **Core contract** | One open stream feeds independent preview, recording, Rerun and spooling. Raw `.evt3` evidence is authoritative; `.mcap` is the primary analysis/replay container; Rerun `.rrd` files and views are derived. |
| **Status** | Private research application. Direct migration to a pure Blood app is in progress; the Blood app in `blood/` is the app path, while legacy Rust crates and Rune UI remain not-yet-removed context and are not part of the Blood build. Software paths, synthetic fixtures and benchmarks are not physical-camera acceptance or validated tactile trials. |

[Using the app](#using-the-app) · [Evidence model](#evidence-model) · [Key capabilities](#key-capabilities) · [Design philosophy](#design-and-engineering-philosophy) · [Controls & settings](#controls-settings-and-shortcuts) · [Development](#development-and-verification) · [Scope & acceptance](#scope-and-acceptance) · [Open source](#open-source)

## Using the app

The app is one native window with a left source/session rail, a centre event preview, and a right inspection rail. **Preview, recording and Rerun are independent operations on the same stream:** starting preview never requires recording or creates a trial file, and pausing preview never stops acquisition or recording.

The direct Blood migration in `blood/` is the app path. The legacy Rune UI remains only as not-yet-removed context and is not part of the Blood build. The Blood app uses upstream `pkg/ui` for its UI shell and pure Blood replay, MCAP, preview and recording cores over Blood stdlib (`std.compress.zstd`, `std.sys.Fs`, `std.sys.Clock`). It builds with the pinned Blood v0.0.19 compiler to `target/blood-prophesee-capture`; the Blood build invokes no Cargo step and links no Rust code.

The Blood shell exposes truthful typed panes for Settings, Camera Controls, Recording Context, Provenance, About and Replay (Controls, Timeline, Needle, Piezo), plus `--bench-replay` and `--bench-event-render` benchmark CLI modes. Native supervisor wiring into Blood for live hardware is not yet complete, so hardware and replay values remain truthful `Unknown`/`Unavailable` placeholders and no hardware or replay values are fabricated.

| Region | What lives there |
| --- | --- |
| **Left rail — Source** | `Camera`, `Synthetic`, `Replay recording`, `Open Recording…` (`⌘O`) and the primary session action. Live modes add the Setup card (`Recheck Camera`, `Camera Controls`, destination folder, `Edit Recording Context`, `Inspect Recording File`), bench/piezo controls and recording-prep toggles. Replay adds `Replay from Start`, `Loop playback`, Clip selection, Filters and Export. The View pane carries `Focus View` in applicable modes. |
| **Centre** | Event preview with centre views **Events**, **Split**, **Contact** (piezo) and **Needle**. Wheel/pinch zooms around the pointer, drag pans, `0`/double-click resets; drag selects a spatial ROI in Replay, Shift-drag freezes. Replay places transport and the sensor-time timeline directly below the preview. |
| **Right rail** | Live Recording card (start/stop, shaker-amplifier operator check, diagnostics), Rerun pane, event/contact metrics and Diagnostics. `Developer → Development metrics` adds Telemetry and raw counters. |
| **Menus & overlays** | File (`Open Recording…`, `Open Live Preview in Rerun`, `Open Output Folder`, context, provenance), Edit (standard actions + `Copy Diagnostics`), View (event view, preview pause/resume, fit/zoom, full screen), Window. `⌘K` opens the Command Palette. Settings and `Camera Controls` open as separate windows. |

Rails collapse from their own headers and keep an expand control. At the minimum window size the workspace scrolls so every control stays reachable while the preview keeps a usable pane. `Focus View` hides both rails, timeline and header; `Esc` or `Exit Focus View` returns. Notifications render as overlays/trays with dismiss and recovery actions and never shift the layout.

### Mental model and workflow

1. **Choose a source.** Camera targets the EVK4 source (live hardware supervisor wiring into Blood is in progress); Synthetic runs the deterministic `synthetic-labeled-fixture`; Replay opens a recording read-only. The startup preference (`Settings → Startup`) applies at the next launch and never itself records or reopens a file; in-session selection overrides it without rewriting it. `Auto-connect EVK4` is a separate setting that starts preview at launch when a camera is detected.
2. **Preview freely.** Display accumulation window and policy are host display settings, not sensor tuning. Preview pause holds the current image while acquisition and recording continue.
3. **Optionally declare context.** `⌘⇧C` opens the Recording context editor. Values distinguish unknown from not-applicable, quantities carry units, and the saved context is frozen at recording start until finalization or source shutdown.
4. **Record when ready.** `Start recording` writes the indexed `.mcap` and raw `.evt3` evidence beside it (same basename, e.g. `trial.mcap` + `trial.evt3`). Optional live Rerun and bench staging run alongside. Stopping flushes, finalizes, syncs and closes the MCAP before reporting success; preview keeps running.
5. **Inspect provenance.** `⌘⇧I` (or `Inspect Recording File`) validates an existing MCAP in the background and shows recorded context, configuration evidence and completion status. Older files missing context stay explicitly unknown.
6. **Replay and observe.** Open an `.mcap` for indexed replay, filtering and clip export. `Open in Rerun` (or `Open Live Preview in Rerun` while live) launches the bundled viewer. Replay never writes a capture file or modifies the source MCAP.

## Evidence model

**EVT3 and MCAP are complementary, not alternatives.** Capture writes the sensor's raw blocks first, then derives an indexed analysis record; Rerun visualizes either the live derived stream or the original MCAP.

| Layer | Artifact | Purpose | Key contracts |
| --- | --- | --- | --- |
| **Raw evidence** | `.evt3` project container (`PCAPEV3E`) | Canonical record of what the sensor sent | Untouched EVT3 driver blocks in arrival order; per-block host receipt (Unix + monotonic ns), sequence, payload CRC and session manifest; sensor-clock start; independent bounded writer; completion marker. Not a bare EVT3 stream and not directly seekable by sensor time because EVT3 decoding is stateful. |
| **Working record** | `.mcap` | Primary analysis and replay container derived from raw evidence | Decoded `/events` and `/triggers` in `speckle-bin-v1`; payload timestamps in sensor-clock microseconds, MCAP log timestamps wall-clock; derived `/dsp/rates` (occupied 10 ms bins, incomplete coverage explicit) and optional `/dsp/frames`; trial metadata, bounded configuration/capability attachments, `recording_context` and `completion.pcapmsg`; chunk/message indexes and CRCs. |
| **Derived views** | Live Rerun stream, `.rrd`, filtered clips, lossless NPY arrays | Visualization and derived analysis | Never authoritative and never replaces raw or MCAP. Bounded queues/cadence; incomplete coverage stays explicit; publication is private-staged, sync-verified and never overwrites an existing destination. |

### Why this split

The raw writer runs before decoding and has its own bounded pool and completion marker. The MCAP writer owns indexing and derived streams, but never becomes the only copy of sensor bytes. If the live MCAP writer fails, raw evidence capture continues and Capture derives a fresh MCAP from the completed raw container at stop. If the raw writer's own pool is exhausted, the trial fails visibly and the raw record is finalized as incomplete. Native recording also reserves 32 MiB for admitted batches, bridge/configuration/compression buffers and MCAP index/finalization storage; exhaustion is reported rather than silently dropping a record, and this reservation is not a total process RSS bound. Embedding raw blocks inside the MCAP would put both planes behind one writer and one completion marker.

For replay, open the **`.mcap`**: it is already indexed and carries every derived stream. Open **`.evt3`** only when the MCAP is missing, incomplete, or a derived-write failed. That recovery path verifies the evidence container, derives an indexed MCAP cache under `~/Library/Caches/me.cokoala.prophesee-capture/derived/`, and replays that cache. Keep both files when archiving a trial: raw evidence can regenerate the derived MCAP, never the reverse. Derived cache files and `.rrd` output are disposable.

### Integrity and provenance

- **Completion markers.** Writers create `<recording>.incomplete` before writing data and remove it only after successful finalization, close and file+directory sync. Readers reject `.incomplete` or `.incomplete.recovery` (including dangling symlinks), even when the MCAP footer and completion attachment look valid. Native inspection, export and Rerun import reject failed, malformed, duplicate or count-mismatched `completion.pcapmsg`; a missing attachment is accepted only as `legacy_unknown`.
- **Configuration snapshots.** Recording start captures bounded configuration and device-capability attachments when available, with explicit availability and missing-reason metadata. Requested settings, driver-call return, acknowledged application shadow and genuine hardware readback stay distinct; unavailable readback is never recorded as zero.
- **Operator declarations.** `recording_context` is authoritative for operator context; legacy bench fields mirror declarations for older consumers. Declaring research intent or calibration does not qualify a trial.
- **Rerun is derived.** Live sessions are capped by a 64 MiB file-size threshold or 600-second duration threshold (final size can exceed the threshold; it does not stop trial recording or MCAP derivation). RRD completion requires encoder finish, footer/checksum validation, sync and incomplete-marker handling. Closing Capture does not terminate an independent replay viewer.

## Key capabilities

| Area | Capabilities |
| --- | --- |
| **Acquisition & preview** | One event stream per open camera or synthetic source. The Blood app path implements pure Blood recording, MCAP replay and preview/truth cores over Blood stdlib (`std.compress.zstd`, `std.sys.Fs`, `std.sys.Clock`) and uses upstream `pkg/ui` only for UI; preview uses a bounded replace-latest display path with active-display cadence up to 240 Hz. Preview pause/resume is independent of recording and Rerun. Live hardware supervisor wiring into Blood is still in progress; unresolved hardware state stays `Unknown`/`Unavailable`. |
| **Recording & provenance** | The recording core preserves full-resolution events and external triggers on exact sensor clocks, plus raw EVT3 blocks, device snapshots, operator context and completion metadata. Background provenance inspection reads without modifying the file. Clip export is half-open, preserves absolute sensor timestamps, distinguishes original from filtered-derived clips and never overwrites a destination. |
| **Hot-pixel calibration** | EVK4 has a 64-slot hardware digital pixel mask, not a software filter. In `Camera Controls → Hot-pixel check`, `Check Hot Pixels` runs a bounded idle baseline (preview live, no recording) and ranks candidates without changing the sensor; `Apply Selected Mask` submits only reviewed and confirmed slots while recording is idle. `Calibrate Hot Pixels + Record` (Recording card) and `Calibrate and Record` (Hot-pixel check) run a bounded baseline, apply all detected or reviewed-and-selected candidates, reopen the camera, verify the fresh session and only then start recording; any failure stops before recording. Recording without a current mask is allowed and warns that hot pixels may remain. See [Hot pixels](docs/hot-pixels.md). |
| **Replay & analysis** | MCAP replay opens validated recordings through a bounded indexed reader with seek, step, 0.1×–2× playback and loop In/Out; the Blood app path includes a pure Blood MCAP replay benchmark core. Ordered non-destructive filters cover temporal range, spatial ROI, polarity, per-pixel refractory and spatiotemporal neighbour stages; the source MCAP stays immutable. Export writes original or filtered-derived MCAP clips or lossless NPY arrays. See [Replay worker](docs/replay-worker.md). |
| **Rerun observation** | Live tabs: Overview, Signal, Polarity, Age, Timing, Contact and Diagnostics. Replay `Open in Rerun` hands the original MCAP path to the independent bundled Rerun 0.43.2 viewer's incremental importer; Capture forwards no event payloads, writes no intermediate RRD and need not be playing. Acknowledgement requires nonempty sensor-time rows for that exact source. Link Playback is off by default and sends only cursor/play state. |
| **Derived signal views** | The Signal tab adds a descriptive polarity layer: balance map, ON/OFF centroids, ON−OFF dipole, local polarity gradient and event-cloud centroid/axis/anisotropy. Defaults: 100 ms trailing window, ten 10 ms bins, 32×18 grid; direction and balance publish only when every configured bin is observed. This is not force, calibrated displacement, shear/pressure proof or a motion estimate. See [Signal views](docs/signal-views.md). |
| **Camera & bench controls** | `Camera Controls` edits supported EVK4 live sensor fields under supervisor guards; open-time settings (clock source, external trigger input, ERC rate limiter) use an explicit apply-and-reconnect. EVK3 HD is exposed read-only. Raw threshold entry `0–255` is a wire-representation bound, not a safe operating range, and driver-call return is not hardware readback. Optional bench automation covers the 33521A waveform generator, DSO-X 2024A scope, piezo contact graph/metrics and needle view; bench display darkening and the shaker power-amplifier check are explicit. See [Camera attributes](docs/camera-attributes.md). |
| **Agent & voice access** | Launch with `--mcp-server` for typed read-only state tools plus six write tools (`pause_preview`, `resume_preview`, `start_rerun_stream`, `stop_rerun_stream`, `start_recording`, `stop_recording`) routed through in-app supervisor gates; the server never opens hardware or writes files. The Recording-pane **Voice commands** toggle (default on) matches whole Hex dictation utterances to the same six commands; `--voice-commands` runs the same matcher through an MCP client subprocess. |

Rerun display transformations are bounded: overview sampling uses a uniform stride of at least 1 in 256 events per polarity, increasing when needed to stay within display capacity; selected-interval inspection is exact up to 100,000 events per polarity and 100,000 trigger edges, failing visibly above capacity. The Viewer has a 512 MB display-memory limit and may evict older displayed data without changing the source. The source MCAP and lossless export arrays are never sampled or downscaled. Raw events, polarity, timing and recording details use separate Rerun tabs on the same sensor clock.

## Design and engineering philosophy

- **Evidence over inference.** Raw sensor evidence is authoritative; derived outputs never overwrite or replace it. Unknown stays unknown, never a fabricated zero. Calibrated force, contact timing, rig metadata, physical readback and research results are not invented. Display summaries are descriptive, not mechanics: a left/right polarity split does not prove shear and a radial ring does not prove pressure. Synthetic fixtures and bench recordings are not validated tactile trials.
- **One stream, isolated channels.** Preview, raw writing, MCAP writing, Rerun, piezo/trigger spooling and replay each have an explicit typed lifecycle with one transition owner. Failure of a derived or visualization channel latches visibly and never deactivates acquisition, raw recording or another channel's recovery. Live camera capture and its live Rerun viewer run under a dedicated cleanup process owner with one four-second shutdown escalation budget; normal Quit defers while cleanup drains, and forced cleanup reports failure without claiming MCAP finalization. See [Architecture](docs/architecture.md).
- **Strong types and transactional state.** External strings parse once into typed enums; invalid states are unrepresentable. Changes commit only after the hardware or worker confirms them; timeouts fence the generation, stale completions are rejected, and late or conflicting requests fail closed. Hardware connection management uses one typed reconciler and plan across camera, piezo, oscilloscope and waveform generator, with identity-driven discovery, visible ambiguity instead of guessing, topology-change revalidation and retryable typed failure state.
- **Event-driven, bounded, quiescent.** Production blocks on notification latches, condition variables, callbacks or explicit deadlines; no polling or permanent tick pumps when idle. Bursts coalesce into replace-latest work, and hot paths stay allocation- and copy-bounded. Queues, buffers, caches and accounting bounds charge actual owned payload bytes. The UI renders immutable bounded snapshots and never mutates supervisor state, blocks on hardware/disk or triggers work during render. Blocking work runs off the UI thread; slow or failed consumers fail visibly without blocking acquisition.
- **Native and reproducible.** Production, protocol, capability and test code is Blood, legacy Rust and Swift AppKit helpers; there is no Python runtime or Qt UI. The direct migration target is Blood for the app path: the Blood UI uses upstream `pkg/ui` and pure Blood replay, MCAP, preview, recording, filesystem and clock cores use Blood stdlib (`std.compress.zstd`, `std.sys.Fs`, `std.sys.Clock`) only; the Blood build invokes the pinned Blood compiler and never Cargo or linked Rust code. Existing Rust crates and Rune UI are legacy context being replaced. `protocol/capture.fbs` is a versioned FlatBuffers contract: size-prefixed envelopes with identifier `PCAP`, version 1 and a 4 MiB payload limit, with bounds, type, dimensions and sequence validated before use. Shared codecs and the `speckle-bin-v1` topic/schema contract live in one place; generated bindings live only in compiler-managed Cargo build output for legacy Rust paths. The pinned Nix flake and lockfile are the toolchain authority for Blood and legacy toolchains, with host Xcode used deliberately for the AppKit Swift helpers.
- **Verification without overclaiming.** Source tests, packaged/installed checks, visible interaction, live EVK4 acceptance and research qualification are separate gates. A build, PID, frame counter, paint callback, synthetic fixture, Blood benchmark (`--bench-replay`, `--bench-event-render`) or replay benchmark establishes none of the later gates. Synthetic EVK4 fixtures are distinct from live EVK4 hardware; live EVK4 acceptance remains gated until 2026-01-05.

## Controls, settings and shortcuts

### App shortcuts

| Shortcut | Action |
| --- | --- |
| `⌘K` | Command Palette |
| `⌘,` | Settings |
| `⌘O` | Open Recording… |
| `⌘⇧C` | Recording context |
| `⌘⇧I` | Inspect recording provenance |
| `⌘0` / `⌘+` / `⌘−` | Fit / zoom in / zoom out preview |
| `⌃⌘F` | Toggle full screen |
| `⌘W` / `⌘Q` | Close window / quit with graceful cleanup |

### Preview and centre views

| Action | Controls |
| --- | --- |
| Zoom / pan | Wheel or pinch zooms around the pointer; drag pans when zoomed; arrow keys pan (Shift pans farther); `+`/`-` also zoom |
| Fit / reset | `0`, double-click, or `View → Fit to Window` (`⌘0`); the Command Palette also offers Fit preview to window |
| Pause / resume preview | `Space` when the live preview is focused, or `View → Pause/Resume Preview` (acquisition and recording continue) |
| Centre view | `C` cycles Events → Split → Contact → Needle; Split panes can be added, removed and filled from the view strip |
| Focus View / frozen selection | `Esc` exits Focus View, cancels a draft, or clears a frozen selection |
| Replay spatial ROI | Drag in the preview; Shift-drag freezes the frame |

### Replay playback shortcuts

Defaults follow YouTube conventions and can be reassigned in `Settings → Playback shortcuts`; changes persist and apply to preview and timeline. Empty bindings or duplicates are rejected, and `Esc` cancels key capture.

| Action | Default | Action | Default |
| --- | --- | --- | --- |
| Play / pause | `Space` or `K` | Seek back / forward 5 s | `←` / `→` |
| Seek back / forward 10 s | `J` / `L` | Step back / forward one event | `,` / `.` |
| Jump to start / end | `Home` / `End` | Slower / faster playback | `<` / `>` |
| Set loop In / Out point | `I` / `O` | Clear loop range | `Shift-O` |
| Toggle loop playback | `Shift-L` | | |

### Settings groups (`⌘,`)

| Group | Options |
| --- | --- |
| **Startup** | Startup source (`Camera` or `Replay`; applies at next launch) and window size on launch (`Match display`, `Large`, `Medium`, `Compact`). |
| **Recordings** | Destination folder for new recordings (default `~/Movies/Prophesee Capture`), with path copy. |
| **Preview** | Appearance (`Dark` default, `Light`, `System`), event accumulation presets (`1–100 ms`, default `50 ms`), fit preview to window and default centre view. |
| **Playback shortcuts** | Edit all 15 playback actions by clicking a shortcut and pressing keys; reset to defaults. |
| **Bench instruments** | `Auto-setup bench` (off by default), `Auto-connect EVK4 on launch` (on by default), `Pre-calibrate hot pixels` (off by default), wavegen/scope configuration, `Darken bench displays` (off by default), waveform/shape and scope/wavegen preset values. |
| **Developer** | `Development metrics` reveals Telemetry and raw counters. |

The Recording card in live modes mirrors the bench and voice toggles, adds the shaker power-amplifier operator confirmation, and persists changes to `~/Library/Application Support/Prophesee Capture/settings.conf`.

## Development and verification

### Environment

The repository-local Nix flake and `flake.lock` are the only toolchain authority. Blood is pinned to v0.0.19, commit `2d107f137191b2c89b36998034017627a48fbf34`, in `tools/blood-pin.toml`, `blood/package.lock` and `flake.nix`; the flake exposes the pinned Blood compiler and will expose the Blood app/check outputs once added. Legacy Rust/Rune toolchains remain pinned for the not-yet-removed legacy paths: nightly Rust (fenix: `rustc`, `cargo`, `rustfmt`, `clippy`), FlatBuffers `flatc` 25.12.19, `cargo-nextest`, macOS SDK 27 for Rust builds and Rune revision `080b6271e3f0d3e15b2d7c0a718265217a6a8084` in `tools/rune-pin.toml`/`Cargo.toml`/`flake.nix`. Use the `just` task surface; do not invoke compilers, generators or package managers directly. The repository ships an `.envrc` for nix-direnv 3.0+ (`direnv allow` once, `direnv reload` after flake changes), or enter `nix develop`.

The direct Blood migration is in progress: `blood/` is the app/UI path using upstream `pkg/ui` plus pure Blood replay, MCAP, preview and recording cores over Blood stdlib (`std.compress.zstd`, `std.sys.Fs`, `std.sys.Clock`). The Blood build runs the pinned Blood compiler only and must not invoke Cargo or link Rust code. Existing Rust crates and Rune UI paths remain only as not-yet-removed legacy context. Use https://blood-lang.org, https://blood-lang.org/llms.txt and the upstream Blood skill/references in the pinned Blood repository as the authority for Blood language, standard-library and package/UI claims.

**Swift exception:** the AppKit helpers use the host Xcode 27.3 SDK through `/usr/bin/xcrun swift` and `/usr/bin/swift` because nixpkgs Swift does not match the macOS 27 SDK. Do not add nixpkgs Swift or lower the macOS 27.3 deployment target. `tools/system-exec.nu` isolates system calls from Nix-injected SDK/developer variables. The AppKit display-capability and USB-watcher helper (`tools/appkit-bridge`) and registered-bundle lookup (`tools/application-control`) are built and tested with the host Swift toolchain.

**Blood upstream host caveat:** Blood v0.0.19's pinned `pkg/ui` macOS native host is implemented in Objective-C (`mac/shell_mac.m`, `metal_mac.m`, `a11y_mac.m`) and fetched only into ignored `blood/.blood/pkgs/...`; no `.m` or `.mm` files are tracked in this repository. This project's own AppKit helpers remain Swift (`tools/appkit-bridge`, `tools/application-control`). Do not add tracked Objective-C or claim a Swift-only Blood host; if a strict Swift-only host is required, Blood `pkg/ui` `WindowHost` must be replaced.

**Rune and Blood continuity:** The direct Blood app path lives in `blood/` with pure Blood UI shell/panes, MCAP replay benchmark, preview accumulator/truth, recording core, `package.blood` and `package.lock`. `just blood-pin-check` checks the Blood pins; `just blood-check`, `just blood-test` (tests including `blood/shell_tests.blood`) and `just blood-build` run the pinned Blood compiler only, with no Cargo step or Rust library link; `just blood-build` emits `target/blood-prophesee-capture`. `blood/.blood` is the ignored pinned package cache, not source; there is no generated native library cache. Legacy Rust/Rune pins remain for legacy context: `just rune-pin-check` verifies upstream Rune crates and ignores the local workspace `rune-smoke` package; `just rune-smoke-headless`, `just rune-smoke-window` and `just rune-smoke-self-check` run the local smoke probes. Legacy compatibility shims, duplicate settings/recording-context UI trees and legacy agent-bridge tests were removed, and the local Rune smoke crate is `rune-smoke`; do not reintroduce removed legacy framework names, backups or generated artifacts.

FlatBuffers bindings are generated for legacy Rust paths into `capture-protocol`'s compiler-managed Cargo build output by `build_support/flatbuffers_codegen.rs` using the locked `flatc` and `tools/flatbuffers-codegen.conf`. Generation verifies compiler identity, tracks schema/include inputs and never writes bindings into the source tree; the Blood build does not run Cargo or depend on this generation step, and Blood cores must not duplicate the schema contract. `just build` and `just rust-test` are legacy Rust checks that build the AppKit bridge first; a raw `cargo build` needs `just swift-appkit-build` first.

### Common tasks

| Command | Purpose |
| --- | --- |
| `just run` | Launch the legacy Rune development app through the pinned flake. |
| `just check-fast` | Fast checks: parse Nix, check Nix/Rust/research formatting, error and style guardrails, deterministic simulation corpus, Rune and Blood pin checks. No app packaging. |
| `just test` | Legacy Rust/Rune checks: build workspace binaries, run both Swift AppKit suites, check Rust formatting and run locked workspace Rust tests. Blood tests run via `just blood-test`. |
| `just check` | Legacy full software gate: fast checks, Clippy for both Rust workspaces, workspace and research tests, package build, bundle/installer checks and byte comparison of rebuilt release outputs. |
| `just package` | Build the legacy `result/Applications/Prophesee Capture.app` with workers, `prophesee-events`, bundled Rerun 0.43.2 viewer and `Contents/Resources/build.json`; the Blood build output is `target/blood-prophesee-capture`. |
| `just install` | Install the exact legacy store artifact into `/Applications`: stages the bundle and verifies signatures, gracefully stops running app/workers, replaces with rollback on failure, retains the Nix closure, registers with macOS and relaunches if it was running. Do not manually quit, kill, sleep on or relaunch around this recipe. |
| `just toolchain-versions` | Report selected legacy Rust, Cargo, nextest, formatter, Clippy and Swift versions. |
| `just sim-test`, `just rust-test`, `just swift-test` | Focused legacy simulation/Rust and Swift AppKit suites; `just --list` exposes all focused/package/CLI recipes. |
| `just rune-pin-check` | Legacy Rune pin check: verify upstream Rune pins; the local workspace `rune-smoke` package is ignored rather than treated as an upstream Rune crate. |
| `just rune-smoke-headless`, `just rune-smoke-window`, `just rune-smoke-self-check` | Legacy Rune smoke probes: run the local `rune-smoke` and `rune-gpu-smoke` probes headless, in a native window or as self-checks. |
| `just blood-pin-check` | Verify Blood v0.0.19 pin agreement across `tools/blood-pin.toml`, `flake.nix` and `blood/package.lock`. |
| `just blood-check`, `just blood-test` | Run the pinned Blood compiler only for checks or the Blood tests (including `blood/shell_tests.blood`); no Cargo or Rust library step. |
| `just blood-build` | Run the pinned Blood compiler only to build `target/blood-prophesee-capture`; no Cargo or Rust library step. |
| `just analyze INPUT OUTPUT`, `just rerun-view INPUT`, `just rerun-observe INPUT OUTPUT START_US END_US [STRIDE]` | Legacy derived Rerun/observation workflows through packaged `prophesee-events`; see [Signal views](docs/signal-views.md) and [Replay worker](docs/replay-worker.md). |

The Blood check, test and build recipes run the pinned Blood compiler only and are separate from `just test` and `just check`; `just check-fast` runs their pin checks. `just camera-test`, `just camera-discover` and `just camera-calibrate` are live-device gates and are not part of default software checks. Neither `just test` nor `just check` installs the app or accesses a camera.

### Where things live

| What | Location |
| --- | --- |
| Settings | `~/Library/Application Support/Prophesee Capture/settings.conf` |
| New recordings default | `~/Movies/Prophesee Capture/` (changed in `Settings → Recordings`) |
| Derived MCAP cache from `.evt3` recovery | `~/Library/Caches/me.cokoala.prophesee-capture/derived/` |
| Installed Nix closure link | `~/.local/state/prophesee-capture/package` (managed by `just install`) |
| Blood package cache | `blood/.blood/` (ignored pinned `pkg/ui` package cache); not source, and no generated native library cache exists. |
| Blood migration output and benchmark poster | `target/blood-prophesee-capture`; local `snapshots/00-benchmark-comparison.png` only, ignored and not hosted or an HTML wrapper. |

### Repository map

| Path | Contents |
| --- | --- |
| `src/` | Legacy Rust/Rune application path (`rune_app`, `rune_ui`), supervisor integration, recording context/provenance UI, replay analysis, MCP/agent bridge and native Rerun worker; pending removal and not part of the Blood build. |
| `src/bin/` | Legacy native workers `capture_native` and `capture_replay`; pending removal and not part of the Blood build. |
| `blood/` | Direct Blood v0.0.19 app path: pure Blood UI shell/panes, MCAP replay benchmark, preview accumulator/truth, recording core, `package.blood`, `package.lock` and `shell_tests.blood`; `.blood/` is the ignored pinned package cache. |
| `crates/` | Legacy Rust libraries (not part of the Blood build): `capture-protocol` (envelope and generated bindings), `native-stream-types` (`speckle-bin-v1` contract), `native-acquisition`, `native-camera`, `native-recording`, `native-raw-evt3`, `native-replay`, `native-preview`, `native-piezo`, `native-instruments`, `event-filters`, `prophesee-events` (CLI/importer/analysis), `capture-sim`, `supervisor-core`, `app-service-core`, `rune-smoke` (Rune/GPU smoke probes), and the pinned `neuromorphic-drivers`. |
| `protocol/capture.fbs` | Versioned FlatBuffers transport contract shared by app and workers. |
| `docs/` | Technical references: [architecture](docs/architecture.md), [software acceptance](docs/software-acceptance.md), [signal views](docs/signal-views.md), [hot pixels](docs/hot-pixels.md), [camera attributes](docs/camera-attributes.md), [replay worker](docs/replay-worker.md). |
| `research/`, `nix/`, `tools/`, `build_support/` | Research workspace; flake application/installer definitions; Swift helpers, guardrails, Blood/Rune pin manifests and check scripts, and codegen config; Cargo build support for legacy paths. |

## Scope and acceptance

- **Private research scope.** The repository and remote are private. Do not publish, open public PRs, upload credentials, recordings or proprietary artifacts, or import the Qt 6 EBplus UI. Evaluate non-Qt OpenEB only when useful off the recording/UI critical path. REA analysis requires a specific, legitimately obtained artifact and applicable authorization; otherwise record the deferral without blocking software work. Do not edit the dissertation from this project.
- **Task authority and ownership.** Beads epic `pcap-n51` owns work, decisions, evidence and acceptance. Run `bd prime`, inspect `bd children pcap-n51 --sandbox` and the owning issue with `bd show <id> --sandbox`, and record operations/evidence on the issue; the parent closes work only after independent verification. Ownership tracks: `pcap-n51.1` native acquisition/FlatBuffers/MCAP; `pcap-n51.2` supervisor/diagnostics/preview/controls; `pcap-n51.3` Rerun views/derived recordings; `pcap-n51.4` packaging/signing/install; `pcap-n51.5` integrated live EVK4 acceptance; `pcap-n51.6` toolchain/docs. This README is not a status ledger.
- **Separate acceptance gates.** Source/protocol tests, packaged/staged/installed bundle verification, visible interaction/responsive layout/themes, live EVK4 visual/performance acceptance and apparatus/contact-timing/illuminated-safety/research qualification are distinct. Live acceptance requires screenshots of the installed app and Rerun with actual EVK4 data, a preview-only no-file check, recording readback, replay, pause/resume, clean shutdown and post-execution signature verification; a locked screen blocks visual acceptance. Build success, a PID, upstream counters or paint callbacks do not prove visible event pixels. Synthetic fixtures, Blood `--bench-replay`/`--bench-event-render` results, the local-only `snapshots/00-benchmark-comparison.png` poster and replay benchmarks do not qualify live performance, sensor safety or a research trial; synthetic EVK4 fixtures are distinct from live EVK4 hardware, and live EVK4 acceptance remains gated until 2026-01-05. Performance claims need target-device measurements with real EVK4 load and are recorded on the owning bead.
- **Signing and distribution.** `just package` and `just install` are the sole supported application distribution paths and require the Nix closure. The app is locally ad-hoc signed unless a separate Developer ID/notarization gate is completed; local installation does not imply notarization, publication or permission to push. Full acceptance criteria live in [Software acceptance](docs/software-acceptance.md) and [AGENTS.md](AGENTS.md).

## Open source

Prophesee Capture builds on open-source software. The EVK4 acquisition path uses [Neuromorphic Drivers](https://github.com/neuromorphicsystems/neuromorphic-rs) (`neuromorphic-drivers` 0.17.0) by the International Centre for Neuromorphic Systems and Alexandre Marcireau, under the MIT license. The app UI migrates directly to [Blood](https://github.com/anomalyco/blood) v0.0.19 (MIT); the legacy [Rune](https://github.com/anomalyco/rune) UI path remains until removed; derived visualization uses Rerun 0.43.2 (Rust SDK and bundled viewer); recordings use MCAP 0.26.0; the transport contract uses FlatBuffers 25.12.19.

Versions, licenses, repositories and bundled license texts are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). The application bundle includes that file and `neuromorphic_drivers.LICENSE` under `Contents/Resources`, and the About window names the primary upstream projects.
