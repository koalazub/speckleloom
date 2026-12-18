# Native replay worker preview/control slice

`capture_replay` is a Rust worker built on `native-replay`,
`native-preview`, `native-recording`, `event-filters` and the shared capture
protocol. `Supervisor` selects it for `Source::Replay` and `Source::Synthetic`;
the packaged application ships it beside `prophesee-capture`.

## Invocation

```sh
capture_replay replay --input <recording.mcap> [--accumulation-ms 50] [--preview-fps 120] [--playback-start-us N] [--playback-end-us-exclusive N] [--playback-loop]
capture_replay synthetic [--accumulation-ms 50] [--preview-fps 120]
```

Replay never creates a recording from `--output`; recording starts only after an
explicit `StartRecording` command. Synthetic generates the deterministic 128
batch, 64×48 fixture and advances one batch per control message, matching the
fixture used by the Rust tests. Playback runs at 1.0x and can be changed via `SetRate`.

## Implemented messages

Outgoing:

- `SessionReady` with source `Replay`. Device name/serial/geometry come from
  the MCAP `device.pcapmsg` attachment when present; absent metadata stays
  absent instead of being fabricated.
- `ConfigurationState` with `readback_mode=Unavailable`, initial request id 1,
  and no sensor readback. Display-only requests are acknowledged or rejected
  as typed state.
- `ReplayAnalysisReady` with the source path, sensor bounds, cursor, playing
  state, step targets, geometry, rate and 256 ON/OFF activity bins reduced from
  exact 10 ms event buckets during catalogue construction.
- `Diagnostics` at preview cadence with delivered event counts, sensor clock,
  preview sequence/fps/accumulation/pause state and processing cost.
- `Frame` at `--preview-fps`, accumulated by `native-preview` with CPU
  replace-latest semantics. Pending frames are replaced, never queued without
  bound. Seek, step and display-setting changes request an immediate frame.
- `SessionError` for recording, Rerun and control errors.
- `ReplayAnalysisProgressEvent` during clip export at a bounded cadence.
- `ReplayAnalysisResult` with `Exported`, `ExportFailed` or `ExportCancelled`
  and a `ClipExportReceipt` on success.
- `SessionFinished` with the delivered event total after shutdown or stdin EOF.

Incoming:

- `Command`: shutdown, preview pause/resume, record start/stop, Rerun controls.
  Recording is explicitly unavailable and record stop is a no-op. Replay Rerun
  visualization is owned by the replay analysis panel's native event job, so
  the live Rerun toggle is disabled for `Source::Replay`.
- `ConfigurationState`: display-only FPS/accumulation/mode/preset updates.
  Sensor/transport/recording changes are rejected as unavailable for replay.
- `ReplayAnalysisRequest`: `SetPlayback`, `SetRate`, `Seek`, `StepBackward`,
  `StepForward`, `SetInPoint`, `SetOutPoint`, `SetRange`, `SetPlaybackLoop` and
  `RelocateSource`. Requests carry the session generation and exact source
  path; stale generations, stale paths and stale step targets are rejected. In
  and out points are validated against the indexed bounds and against each
  other, and every applied snapshot reports the current half-open selection.
  Loop playback restarts at the In point after the Out point and stays inside
  the selected range. With no In/Out selection it loops the whole recording.
  The worker stays alive after the Out point so analysis requests still apply.
- `SetFilters`, `SetBypass` and `ResetFilters`: temporal range, spatial ROI,
  polarity, per-pixel refractory and spatiotemporal-neighbour stages are
  validated and applied with per-stage and total counts. The worker rejects
  duplicate filter kinds, out-of-geometry ROIs and over-budget temporal state,
  and never replaces the original source events.
- `ExportClip`: original or filtered-derived MCAP clips are written on a
  dedicated export thread. The source is read from the beginning, selected on
  the half-open sensor range, encoded as EVB1/TRG1, and published through a
  temporary file plus hard link after flush and sync. Reports, metadata,
  provenance and completion attachment are preserved.
- `ReplayExportCancelRequest`: cancels the matching export; the export thread
  returns `ExportCancelled` and removes its temporary file.

Unknown operations are rejected as typed `ReplayAnalysisResult` outcomes.

## Pacing and cursor rules

The worker streams from `NativeReplayReader` at 1.0x sensor time, bounded by
the reader's chunk and batch limits. `SetRate` supports 0.1x to 2.0x. Pause
stops source consumption; preview pause drops preview submission but keeps
counting delivered events. Seeking or stepping loads the target chunk through
`native-replay` and requests an immediate frame.

While playback is paused, an immediate seek/step frame does not advance the
timeline cursor past the acknowledged target. While playing, the cursor
advances to the delivered batch endpoint, matching the existing runtime. In
loop mode the worker trims the crossing batch at the Out point, emits the final
accumulated frame, seeks back to In and resets pacing without restarting the
process.

## Unsupported live behavior

- `DeviceCapabilities` (replay has no live sensor readback)
- index-build progress (the native catalogue opens in process)
- live worker-owned Rerun streaming; replay analysis opens its own native event
  job and the global live Rerun toggle is disabled for replay
- camera reconnect and sensor configuration requests

`native-replay` uses MCAP summary chunk/message indexes when present and the
documented sequential fallback otherwise. The worker never writes or mutates
the source MCAP and never creates a recording file.

## Shared protocol codec

`crates/capture-protocol` (library name `capture_protocol_core`) owns the
size-prefixed envelope, the `PCAP` identifier, protocol version, 4 MiB bound,
common message decoding, frame validation and the outgoing device-list, ready,
diagnostics, frame, session-error, session-finished and command encoders. Its
build script uses the same locked `flatc` identity/version checks and schema
include paths as the other Rust crates, and the crate depends only on
`flatbuffers` and `native-stream-types`.

`src/capture_protocol.rs` is now an app-side extension: it adds the
`ReplayAnalysisReady`, `ReplayAnalysisProgressEvent` and `ReplayAnalysisResult`
arms and keeps their Rerun-specific decoding in `src/replay_analysis_wire.rs`.
The shared decoder calls that extension only for payloads it does not own, so
the app has one envelope implementation rather than a second codec.

`src/replay_worker_protocol.rs` keeps replay-only policy and encoding:
playback-rate bounds, replay operation mapping, display-request validation,
control queue limits and the replay-analysis request/ready/result packets. It
uses the shared envelope, diagnostic, frame, session and command encoders. The
worker still does not link `src/capture_protocol.rs`, so the Rune UI,
`process_supervisor`, `native_event_job` and Rerun stay out of the replay
binary. The narrow control decoder still rejects unsupported payloads, unknown
command kinds, stale generations and invalid configuration requests with typed
errors.

## Protocol benchmark

`tests/capture_replay_bench.rs` is an ignored integration test that spawns the
real `capture_replay` binary, drives the FlatBuffers protocol over stdin and
stdout, and emits one JSON object. Run it with:

```sh
just replay-protocol-benchmark 1000000 64 2000
just replay-protocol-benchmark 10000000 64 2000
```

Arguments are event count, seek count (clamped to at least 50) and sequential
measurement window in milliseconds. The fixture is generated with the existing
`native-replay` writer under `target/` and excluded from measured intervals.
A separate warm-up process runs first. The measured process reports spawn to
`SessionReady`, first-frame latency, sequential frame intervals and effective
FPS over the fixed window, seek/step request-to-matching-frame latency, pause
and resume acknowledgement latency, delivered events, frames, dropped pending
frames, peak RSS from `ps`, reader/preview retained bytes from the worker's
opt-in metrics line, shutdown latency and exit code.

The harness uses `CAPTURE_REPLAY_METRICS=1` to read worker counters from
stderr. Normal application use does not set that variable.

The benchmark reports spawn-to-ready, first-frame latency, sequential cadence,
effective FPS, seek, pause and resume latency, delivered counts, dropped
frames, retained bytes, peak RSS and shutdown. Its numbers are specific to the
host, build and synthetic fixture, so record measured runs on the owning Bead
instead of treating them as a permanent contract. They are not camera-path,
preview-authenticity or tactile-trial evidence.

The reader batch span is 2 ms so preview is not capped by batch cadence. The
pacing poll is 250 microseconds. A seek or step frame carries the
acknowledged cursor timestamp rather than the containing batch endpoint.

## Verification

- `just rust-test`
- `just rust-format-check`
- `just rust-clippy`

The ignored protocol benchmark is skipped by the default test run.
