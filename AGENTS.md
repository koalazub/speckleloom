# Prophesee Capture development

This private native ARM64 macOS app supports the dissertation's laser-speckle tactile acquisition workflow. The research sources are `/Users/koalazub/uni/dissertation/proposal/proposal.typ` and `/Users/koalazub/uni/dissertation/practical/practical-report.typ`. Read them before changing acquisition semantics. Do not edit the dissertation from this project.

## Coordination

Beads is the task system. Read the epic and the owning task through the tracker before starting work. Delegate by Beads ID, not Markdown brief. Append progress, the operations performed, exit codes and evidence paths to the owning bead. Tracker writes stay sandboxed and never auto-push. Raw logs and screenshots are evidence artifacts, not competing task ledgers.

Documentation is not a deliverable. Beads carries decisions, evidence and acceptance. Do not create Markdown design notes, audit reports, migration summaries or architecture records; put the contract in types, tests, schemas and the owning bead. Keep only legal attribution, operator instructions that cannot live in the UI, and protocol contracts consumed outside this repository.

- `pcap-n51.1`: Native Rust acquisition, FlatBuffers transport and MCAP recording. Owner `capture-backend`.
- `pcap-n51.2`: Rust supervisor, typed diagnostic groups, preview renderer and controls. Owner `capture-ui`.
- `pcap-n51.3`: Rerun views and derived recordings. Owner `capture-backend`.
- `pcap-n51.4`: Runtime packaging, signing and local installation. Owner `parent`.
- `pcap-n51.5`: Integrated real-camera visual and performance acceptance. Owner `parent`.
- `pcap-n51.6`: Declarative toolchain and project documentation. Owner `parent`.

Only the parent closes tasks after independently checking their full acceptance criteria. Keep incomplete gates open. Never reset the tracker, push, sync a remote, publish an artifact or alter another worker's claim without authorization. Use jj, never raw Git. Isolated jj workspaces inherit the inspected source snapshot and have disjoint file ownership. Do not modify another worker's workspace.

## Code and transport

Author code without line, block or documentation comments. Use descriptive types, names, interfaces and tests. Keep generated bindings in compiler-managed build output when possible.

Native only: production, protocol, capability, configuration and test code is Rust or Swift. No Python. Remove Python paths, legacy shims, dead code and build artifacts; do not preserve them as an exception.

Lifecycle is explicit. Each stream, recording, calibration, preview, worker and viewer lifecycle has one typed state enum and one owning transition function. Do not encode state as parallel booleans, Options, string tags, counters or duplicated shadow fields. Derived predicates are computed from the state. Invalid transitions are rejected and tested.

`protocol/capture.fbs` is the versioned Rust transport contract. Messages are size-prefixed FlatBuffers envelopes with identifier `PCAP`, version 1 and a maximum payload of 4 MiB. Validate bounds, identifier, version, payload type, dimensions and sequence before consuming buffers. Device discovery uses the same typed protocol, not JSON or raw textual UI output. Keep entity paths and field identifiers at serialization and visualization boundaries.

Group diagnostics by device identity, acquisition health, recording, preview and visualization. Preserve units in field names. Unknown hardware status remains unknown, not a fabricated zero. Source and lifecycle variants are enums, not scattered string comparisons.

## Acquisition and research records

Open one camera connection. Preview must not require recording or create a file. Recording start/stop, preview pause/resume and Rerun connection are independent operations on that stream.

Raw EVT3 evidence is the authoritative acquisition record; MCAP is the primary analysis and replay container. Preserve the established `speckle-bin-v1` event and trigger layouts under `/events` and `/triggers`, with derived `/dsp/rates` and optional `/dsp/frames`. Rerun `.rrd` files and sampled spatial views are derived, not substitutes for the full event record. Sensor payload timestamps use sensor-clock microseconds. MCAP wall-clock log timestamps are separate. Capture external-trigger packets rather than discarding them.

Keep sensor biases fixed during a trial. Do not invent contact timing, calibrated force, rig metadata or research results. Bench camera tests and synthetic fixtures are not validated tactile trials. The apparatus, contact timing and illuminated experiment safety are separate qualification gates.

## Performance and lifecycle

Use vectorized binary event batches, not CSV or per-event JSON formatting. Bound recording buffers by bytes and fail visibly rather than silently dropping research data. Preview and Rerun use bounded replace-latest work queues and explicit sampling limits. Slow visualization must not block acquisition or recording.

Use the active display refresh rate for the display path, up to 240 Hz, and measure actual cadence, latency, backlog and dropped packets on the device. Cache uploaded preview textures by frame sequence. Do not claim zero-copy or lossless operation without measurements. Keep hardware access, pipe drains, disk work and viewer operations off the UI thread.

Stop recording by flushing, finalizing, syncing and closing the MCAP before reporting success. Keep preview running. Quit requests bounded graceful cleanup, drains diagnostics and reaps child processes. Never replace an installed app while it is recording.

## Toolchain and verification

The project-local flake and lockfile are the only toolchain authority. Do not change global SDK selection or PATH, and do not let an external environment satisfy or hide a project dependency. Rust, FlatBuffers and the Rust application SDK are flake-pinned and must stay version-compatible.

Swift is the deliberate exception. The AppKit helpers use the machine's host Xcode Swift and SwiftPM toolchain because nixpkgs Swift does not match it and fails against the macOS 27 SDK. Do not add nixpkgs Swift, and do not lower the macOS 27.3 deployment target.

The flake owns the release application and the install application; packaging and installation are forwards to those outputs, never host-side reimplementations. The repository's task surface is the only supported interface for building, testing, generating, packaging and inspecting the project. Enter the pinned environment and use that surface. Do not invoke compilers, language runtimes, generators or package managers directly, even from inside the pinned shell: that bypasses version pinning, drifts from the reproducible path and invalidates evidence. When an operation is missing, extend the task surface first, then use it. Discover and inspect operations through the surface itself instead of assuming their arguments.

Verification runs at the granularity of the work: focused checks while a child task is active, one full gate when an epic's children are complete and integrated. Record the operation, result and evidence location on the owning bead. Confirm tool capabilities from the tools themselves rather than assuming flags.

Build success, a PID, upstream frame counters and canvas callbacks do not prove visible event pixels. Parent acceptance requires screenshots of the new installed app and Rerun with actual EVK4 data, a preview-only no-file check, recording readback, replay, pause/resume, clean shutdown and signature verification after execution. A locked screen blocks visual acceptance. Keep software tests, live-device evidence and research claims distinct.
