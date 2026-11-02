# Prophesee Capture development

This private native ARM64 macOS app supports the dissertation's laser-speckle tactile acquisition workflow. The research sources are `/Users/koalazub/uni/dissertation/proposal/proposal.typ` and `/Users/koalazub/uni/dissertation/practical/practical-report.typ`. Read them before changing acquisition semantics. Do not edit the dissertation from this project.

## Coordination

Beads is the task system. Run `bd prime` from this repository, then `bd show <id> --sandbox`. Epic `pcap-n51` owns the current acquisition migration. Delegate by Beads ID, not Markdown brief. Append progress, exact commands, exit codes and evidence paths to the owning bead. Raw logs and screenshots are evidence artifacts, not competing task ledgers.

- `pcap-n51.1`: Python acquisition, FlatBuffers transport and MCAP recording. Owner `capture-backend`.
- `pcap-n51.2`: Rust supervisor, typed diagnostic groups, preview renderer and controls. Owner `capture-ui`.
- `pcap-n51.3`: Rerun views and derived recordings. Owner `capture-backend`.
- `pcap-n51.4`: Runtime packaging, signing and local installation. Owner `parent`.
- `pcap-n51.5`: Integrated real-camera visual and performance acceptance. Owner `parent`.
- `pcap-n51.6`: Declarative toolchain and project documentation. Owner `parent`.

Only the parent closes tasks after independently checking their full acceptance criteria. Keep incomplete gates open. Use guarded status updates when an issue has an active assignee. Never reset the tracker, push, sync a remote, publish an artifact or alter another worker's claim without authorization. Pass `--sandbox` to tracker writes to disable auto-push. Use jj, never raw Git. Isolated jj workspaces inherit the inspected source snapshot and have disjoint file ownership. Do not modify another worker's workspace.

## Code and transport

Author code without line, block or documentation comments. Use descriptive types, names, interfaces and tests. Keep generated bindings in compiler-managed build output when possible.

`protocol/capture.fbs` is the versioned Rust/Python transport contract. Messages are size-prefixed FlatBuffers envelopes with identifier `PCAP`, version 1 and a maximum payload of 4 MiB. Validate bounds, identifier, version, payload type, dimensions and sequence before consuming buffers. Device discovery uses the same typed protocol, not JSON or raw textual UI output. Keep entity paths and field identifiers at serialization and visualization boundaries.

Group diagnostics by device identity, acquisition health, recording, preview and visualization. Preserve units in field names. Unknown hardware status remains unknown, not a fabricated zero. Source and lifecycle variants are enums, not scattered string comparisons.

## Acquisition and research records

Open one camera connection. Preview must not require recording or create a file. Recording start/stop, preview pause/resume and Rerun connection are independent operations on that stream.

MCAP is the primary trial container. Preserve the established `speckle-bin-v1` event and trigger layouts under `/events` and `/triggers`, with derived `/dsp/rates` and optional `/dsp/frames`. Rerun `.rrd` files and sampled spatial views are derived, not substitutes for the full event record. Sensor payload timestamps use sensor-clock microseconds. MCAP wall-clock log timestamps are separate. Capture external-trigger packets rather than discarding them.

Keep sensor biases fixed during a trial. Do not invent contact timing, calibrated force, rig metadata or research results. Bench camera tests and synthetic fixtures are not validated tactile trials. The apparatus, contact timing and illuminated experiment safety are separate qualification gates.

## Performance and lifecycle

Use vectorized binary event batches, not CSV or per-event JSON formatting. Bound recording buffers by bytes and fail visibly rather than silently dropping research data. Preview and Rerun use bounded replace-latest work queues and explicit sampling limits. Slow visualization must not block acquisition or recording.

Target 30 fps for the display path and measure actual cadence, latency, backlog and dropped packets on the device. Cache uploaded preview textures by frame sequence. Do not claim zero-copy or lossless operation without measurements. Keep hardware access, pipe drains, disk work and viewer operations off the UI thread.

Stop recording by flushing, finalizing, syncing and closing the MCAP before reporting success. Keep preview running. Quit requests bounded graceful cleanup, drains diagnostics and reaps child processes. Never replace an installed app while it is recording.

## Toolchain and verification

Use project-local `flake.nix` and `flake.lock`. Do not change global SDK selection or PATH. FlatBuffers compiler and both language runtimes must be version-compatible. Python runtime packages are pinned in `requirements-capture.txt` when introduced and embedded in the application. A user's external environment must not hide a missing dependency. The AppKit helper uses the host Xcode Swift toolchain because the nixpkgs-pinned Swift 6.2.4 cannot compile against the macOS 27 SDK; Rust, Python, FlatBuffers and the application SDK remain flake-pinned.

The flake owns the release application and install application. Keep `just package` and `just install` as forwards to those outputs, not host-side packaging or installer implementations. Use the root `justfile` inside pinned Nix for development. Discover recipes with `just --list` and inspect commands with `just --show`. Use `just python-fix` for Python runtime repairs and `just test` for acceptance. Verify tool flags with actual `--help`. Run final Nix checks after the complete edit and integration batch.

Build success, a PID, upstream frame counters and canvas callbacks do not prove visible event pixels. Parent acceptance requires screenshots of the new installed app and Rerun with actual EVK4 data, a preview-only no-file check, recording readback, replay, pause/resume, clean shutdown and signature verification after execution. A locked screen blocks visual acceptance. Keep software tests, live-device evidence and research claims distinct.
