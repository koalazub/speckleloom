# Prophesee Capture

Private macOS Apple Silicon experiment app using Rust + Zed Industries GPUI. Qt 6 is intentionally out of scope.

## Acquisition workflow

Beads epic `pcap-n51` owns the acquisition work. Beads is the task authority. Run `bd prime`, then inspect `bd children pcap-n51 --sandbox` and the exact issue with `bd show <id> --sandbox`. Record progress and evidence on the issue. The parent closes work only after independent verification of the integrated change. Do not create Markdown task briefs or use this README as a status ledger. `AGENTS.md` defines file ownership, contracts and verification rules.

Camera mode selects the native Rust `capture_native` worker and the existing `neuromorphic-drivers` connection. One camera stream feeds independent preview, optional full MCAP recording and sampled Rerun views. The Python worker remains the replay and separately labelled synthetic-source backend. These software paths are not physical-camera acceptance or validated research trials. MCAP is the primary record. Rerun files are derived visualization output.

Settings offers Camera or Recorded-file replay as the default input. The preference applies at the next launch and never connects a camera, starts recording or reopens a file automatically. Explicit source selection overrides it for the current session without rewriting the preference. Older preference files retain Camera as the default.

## Development environment

Use the pinned Nix flake and lockfile from the repository root. `flake.nix` selects macOS SDK 27 through `apple-sdk_27` and provides Rust, Cargo, FlatBuffers, Python 3.13 and uv. Nix manages the compiler, linker, SDK variables and `xcrun`. Python dependencies and Ruff come from `uv.lock`.

The flake owns the release application and installation. `just package` builds its application output from `Cargo.lock` and produces `result/Applications/Prophesee Capture.app`. Its Python runtime is a Nix dependency built offline from hash-verified wheels in `uv.lock`, not the host virtualenv. The bundle records its source and dependency store paths in `Contents/Resources/build.json`.

`just install` invokes the flake's install application for that exact store artifact in `/Applications`, verifies executable and resource identity, retains its Nix dependency closure, and registers the installed copy with macOS and Spotlight. Quit through the application's menu first and wait for capture/export workers to exit. The installer refuses replacement while the installed application or any of its workers is running. It does not terminate them. A Swift AppKit helper checks macOS application registration. This is the sole supported application distribution and requires its retained Nix store closure.

Enter `nix develop` once. Use two verification commands:

- `just check-fast` parses Nix, checks Nix/Rust formatting, and runs Python lint and format checks. It does not build or package the application.
- `just check` runs the fast checks, builds the workspace, runs all Python and Rust tests plus FlatBuffers drift and reproducibility checks, builds the application, verifies the bundle and installer, and rebuilds the release outputs to compare their bytes. A failed stage stops the check with a nonzero exit.

The root `justfile` owns these workflows. Supporting recipes remain available for focused diagnosis and formatting. `just package` and `just install` forward to the flake outputs. `just test` includes the AppKit helper's native Swift Testing suite through `just swift-test`. Neither verification command installs the app or accesses a camera.

The AppKit helper uses the host Xcode Swift toolchain through `/usr/bin/swift`. The nixpkgs-pinned Swift 6.2.4 cannot compile against the macOS 27 SDK (`unknown argument: '-target-arch-variant'`), while the host Swift 6.4 toolchain builds the helper with a macOS 14 deployment target and runs its Swift Testing suite. Rust, Python, FlatBuffers and the application SDK remain pinned by the flake; the Swift helper is the only host-toolchain build input.

Rust builds use the default Cargo profiles and the compiler and linker from the pinned Nix environment. The project does not add Rust compiler flags, linker flags or per-package optimisation overrides. The extensive check compares rebuilt outputs byte-for-byte and retains differing outputs for `just binary-diff`.

The `build.nu`, `launch.nu` and `test.nu` entry points delegate to the root Justfile. They do not define a second build, runtime or test policy.

The Nix package uses `nix/Info.plist` for application metadata. The SDK wheel's recorded provenance supplies its runtime identity. Installation compares the whole staged and installed bundle with the Nix artifact, rather than maintaining a separate list of executable hashes. Signature checks, the running-app guard and rollback remain in place.

The flake's `checks.aarch64-darwin.application` uses the same `just test` entry point in `checkPhase`. `buildRustPackage` enables checks by default. Rust dependencies come from `Cargo.lock`. Python test dependencies are installed offline from hash-verified wheels in `uv.lock`, including the vendored private driver. GPUI uses its locked `runtime_shaders` feature, embedding shader source for compilation by macOS Metal when the renderer starts. This adds shader compilation to renderer startup but removes the downloaded Xcode Metal compiler from the build dependencies. Metal rendering remains enabled. A software check does not establish physical-camera, live Viewer or installed GUI behavior.

Launch the native development app with:

```text
just run
```

Development backend processes resolve Python to the project's `.venv/bin/python`. `pyproject.toml` and `uv.lock` pin the private driver build `neuromorphic-drivers` 0.18.2+pcap.n51.15.3 and Rerun 0.36.2. The Nix application resolves its interpreter through its declared runtime closure and its worker resources relative to the bundle. It does not require uv or an external virtualenv at launch. Nix artifact, runtime, signature and installed-workflow acceptance are tracked separately in Beads.

Rust and Python FlatBuffers bindings share `tools/flatbuffers-codegen.conf` and the locked Nix `flatc` 25.12.19. Both Rust build scripts require the Nix-provided absolute `FLATC` path, verify its package identity and version, track schema/include inputs, and generate compiler-owned Rust files only into Cargo build output. Regenerate checked-in Python bindings with `nix develop --command just flatbuffers-generate`; `just flatbuffers-check` checks the complete output tree without changing it, and `just flatbuffers-reproducible` compares two independent clean generations byte-for-byte. `just test` runs both gates, and packaging checks bindings before staging them. Do not edit generated bindings by hand or run generation at capture or app startup.

## Records and runtime limits

The camera path opens one decoded device stream. Preview is independent of recording and creates no trial file by itself. When recording is requested, `RecordingSink` writes MCAP messages on `/events`, `/triggers` and `/dsp/rates`. Event and trigger payload timestamps use sensor-clock microseconds. MCAP log timestamps are wall-clock timestamps. The `/dsp/rates` channel is derived data. The full event and trigger stream belongs in MCAP. The native writer publishes chunk and message indexes so bounded replay can locate sensor-time ranges without a full-file scan; recordings without summary indexes remain readable through the bounded sequential fallback.

`EventBatch` limits an event batch to 200,000 events, and camera polarity arrays are split into batches at that size. This is an acquisition batch limit, not a writer-side event-count limit. `RecordingSink` separately caps queued encoded payload bytes at 32 MiB and uses a 16-item queue; it reports overflow rather than silently dropping a record. The event-batch limit does not establish corresponding count or memory bounds for trigger batches or rate aggregation, and this documentation does not claim those limits or fixes are complete.

The native recorder stores every event and trigger at full sensor resolution and exact sensor-clock microseconds. Recording start also preserves bounded `configuration-state.pcapmsg` and `device-capabilities.pcapmsg` FlatBuffers attachments when available, with explicit availability and missing-reason metadata. The snapshot distinguishes requested settings, driver-call return, acknowledged application shadow and genuine hardware readback; an unavailable readback is not recorded as a zero or a calibrated value. The snapshot is captured once at start and is not rebuilt on the event path.

The synthetic source is labeled `synthetic-labeled-fixture` and writes synthetic data through the worker path. It is not camera output or a validated trial. The separate `record.py` tool writes headerless EVT3 `.raw` packets or NPZ data. Its RAW output is not an SDK-validated container and is not the app's MCAP recording.

Rerun is a derived visualization consumer. Its `.rrd` output does not replace MCAP. Native capture launches the pinned companion viewer away from the acquisition and UI threads. A bounded replace-latest queue feeds activity, event-age, polarity, sensor-time rate, trigger and XY-time views. Incomplete or skipped temporal coverage does not publish a rate as complete. The `Connecting` state is not a viewer acknowledgement and remains cancellable. Failures permit retry without restarting the camera.

Native derived sessions stop at a 64 MiB file-size threshold or a 600-second duration threshold. Final file size can exceed the threshold, so it is not a strict cap. These limits do not stop the primary MCAP recording. RRD destinations are exclusively reserved, and incomplete markers remain until successful flush, close and sync. File-only sessions do not launch a viewer.

Offline `observe` and `analyze` write RRDs in a private staging directory beside the destination. Publication uses a no-overwrite hard link after finalization and file sync, followed by a directory sync. Failed conversions remove their private staging files without touching an existing destination. NPY exports still use their `INCOMPLETE.txt` marker.

Replay uses bounded MCAP decoding and indexed sensor-time navigation. Replay-analysis requests and results use the FlatBuffers transport for scrubbing, stepping, playback state, ordered filters and clip export. Clip intervals are half-open, preserve absolute sensor timestamps and distinguish original clips from explicitly derived filtered clips. Exports never overwrite an existing destination. Software fixtures and source tests do not establish installed GUI behavior.

Open in Rerun gives the original MCAP path to an independent companion Viewer. Its native external importer reads and validates the source incrementally. Capture does not forward event payloads, wait for an entire scan, or create an intermediate RRD. Capture playback need not be running. Rerun opens with activity-count and last-event-age maps beside event-rate and window-count plots. Raw events, polarity comparisons, timing and recording details have separate tabs on the same sensor clock. Descriptive counts use every decoded event in the displayed interval, not the point sample. Maps use at most 320 × 180 cells and disclose their sensor-pixel footprint. Sensor-aligned 50 ms bins publish rates only when complete; initial and final partial bins retain counts without a rate, and unseen age cells remain unavailable. These are display summaries, not loading or contact inference.

The raw overview samples one in 256 events per polarity across the recording. Selected-interval inspection retains individual events up to an explicit one-million-event per-polarity display capacity and 100,000 trigger edges, then reports incomplete coverage rather than truncating silently. It uses stride 1 and preserves exact event coordinates, polarity and microsecond timestamps; larger overview coverage samples uniformly across the whole interval instead of an initial prefix. The Viewer has a 512 MB memory limit and may evict older displayed data without changing the source. All views share the absolute sensor-time duration timeline and exact microsecond sequence. Raw 50 ms trails and the X/Y/time axis are display transformations, not inferred physical measurements. The primary MCAP and the lossless export arrays are never sampled or downscaled.

Link playback is off by default. When enabled, a separate loopback control connection validates the source identity and moves Rerun's cursor and play/pause state with Capture's sensor clock. It sends no event data. Unlinking restores independent controls, and closing Capture does not terminate the independent Viewer. `just rerun-view INPUT.mcap` opens the same source without starting Capture. `just rerun-observe INPUT.mcap OUTPUT.rrd START_US END_US [STRIDE]` writes the same observation writer to a derived RRD for headless readback without a Viewer session. `just rerun-viewer-state INPUT.mcap ENDPOINT` and `just rerun-viewer-seek INPUT.mcap ENDPOINT MICROSECONDS` exercise the actual pinned Viewer control service. These recipes use the packaged artifact selected by `just package`.

Display modes, presets and automatic display-window adjustments are separate from sensor tuning. Recording-start configuration snapshots preserve requested values, generation and the acknowledged application shadow. Device readback remains unavailable and is recorded as such. Physical control behavior is unverified. Do not claim zero-copy transport, calibrated force or energy savings without measurements.

## Remaining acceptance

Beads owns acceptance details and current status. See `pcap-n51.3.3.1` and `pcap-n51.3.4` for Rerun review and lifecycle integration, `pcap-n51.9`, `pcap-n51.10`, `pcap-n51.11` and `pcap-n51.2.2` for capability and control work, `pcap-n51.14` for production MCAP replay wiring, `pcap-n51.4.1` for packaging and installation, and `pcap-n51.5.1` for integrated real-device evidence. The current worker source, an unmerged sibling workspace and software fixtures do not satisfy those acceptance gates.

## Scope

The repository and remote are private. Do not publish, open a public PR, upload credentials, recordings or proprietary artifacts, or import the Qt 6 EBplus UI. Evaluate non-Qt OpenEB only when useful off the recording and UI critical path. REA analysis requires a specific, legitimately obtained artifact and applicable authorization. Otherwise record the deferral without blocking software work.
