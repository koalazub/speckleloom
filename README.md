# Prophesee Capture

Native Apple Silicon macOS software for capturing, replaying, and safely operating a laser-speckle tactile sensing bench.

---

## Why this project exists

Event cameras detect brightness changes asynchronously at microsecond resolution, capturing rapid speckle motion across an illuminated tactile skin without frame-rate blur. Off-the-shelf camera tools treat preview, recording, and lab hardware as disconnected scripts, which risks losing raw sensor evidence or leaving physical bench equipment in an unknown state.

Prophesee Capture brings event capture, bench instrumentation, physical shaker safety, and read-only recording replay into one deterministic desktop application built specifically for tactile sensing experiments.

<img src="docs/diagrams/01-mission-overview.svg" alt="Prophesee Capture end-to-end tactile capture pipeline" width="100%">

---

## How it connects to the experiment

A laser illuminates an elastomer tactile skin while a mechanical shaker applies controlled indentation or shear. A Prophesee EVK4 event camera records the resulting speckle pattern shifts alongside contact and displacement sensors so every trial can be studied on a shared timeline.

- **EVK4 event camera** captures microsecond `ON`/`OFF` speckle events and external triggers.
- **Keysight 33521A waveform generator** drives the power amplifier and mechanical shaker.
- **Keysight DSO-X 2024A oscilloscope** measures LVDT needle displacement across its calibrated stroke.
- **Piezo contact sensor** records tactile contact timing.
- **Bench display darkening** blanks instrument front panels over SCPI to keep ambient light off the dark optical bench during trials.

<img src="docs/diagrams/02-experiment-apparatus.svg" alt="Laser-speckle tactile bench apparatus and instrument connections" width="100%">

---

## Built in Blood

Prophesee Capture is written in [Blood](https://blood-lang.org), a memory-safe native systems language with no garbage collector and compile-time effect tracking. Building the UI and core data paths directly in Blood gives the app predictable low-latency frame pacing for millions of events per second, minimal idle CPU usage, explicit control over memory bounds and side effects, and a single native Apple Silicon executable backed by Blood's GPU-accelerated `pkg/ui` toolkit and standard library (`zstd`, filesystem, clock), paired only with minimal Swift AppKit helpers for macOS hardware hooks.

<img src="docs/diagrams/03-blood-architecture.svg" alt="Pure Blood native architecture on Apple Silicon" width="100%">

---

## One stream, independent channels

The app opens one hardware or file stream and fans data into isolated channels. Starting a live preview never creates a file, pausing preview never interrupts a trial, and a slow or failed visualization path cannot stop raw sensor capture.

- **Raw evidence** preserves untouched sensor blocks as the authoritative record.
- **MCAP recordings** store indexed events, triggers, piezo samples, LVDT samples, clock anchors, and operator context for replay and analysis.
- **Derived views** (live preview, plots, and optional Rerun inspection) stay decoupled and never overwrite source recordings.

<img src="docs/diagrams/04-independent-channels.svg" alt="One open event stream fanning into four fault-isolated channels" width="100%">

---

## Physical safety and truthful state

Because the waveform generator drives a physical shaker through a power amplifier, the interface treats hardware state conservatively: an unreachable or unqueried device stays **`Unknown`** and is never reported as `OFF` or `0`. Arming requires verified readback, and explicit disarming (output off and sync off) governs recording stop, faults, quit, and source changes alongside an always-reachable **`Disarm shaker`** control.

<img src="docs/diagrams/05-shaker-safety-lifecycle.svg" alt="Physical shaker safety and truthful output state machine" width="100%">

---

## Workspace and offline replay

The window is organized into three panes: a left rail for source, setup, and bench controls; a centre viewport for event preview and signal plots; and a right rail for recording, safety status, and replay inspection. Away from the physical bench, the same app opens existing `.mcap` trials read-only for event preview, playback, timecode seeking, loop ranges, and recorded signal plots without modifying the source files. Choose **Open Recording…** in the Source rail or press **⌘O** to pick a recording; playback shortcuts work once a recording is loaded.

<img src="docs/diagrams/06-workspace-and-replay.svg" alt="Three-pane workspace for live bench capture and read-only offline replay" width="100%">

---

## Running and further documentation

The repository uses a Nix flake for reproducible tooling and `just` as its stable task entry point so commands stay discoverable even as workflows evolve. Enter the environment (`nix develop` or `direnv allow`) and run `just --list` to see current build, test, package, and install tasks. Live EVK4 and physical shaker rig validation remain a separate lab acceptance gate from software and offline replay verification; current real-MCAP pipeline benchmarks and report are documented in `docs/benchmarks.md`.

<img src="docs/diagrams/07-dev-workflow.svg" alt="Reproducible Nix environment, just task surface, and separate verification gates" width="100%">

- [docs/benchmarks.md](docs/benchmarks.md) — Three-cohort benchmark methodology, Pure Blood results, caveats, poster provenance, and rerun commands.
- [docs/blood-ui-audit.md](docs/blood-ui-audit.md) — Active UI, host, and physical shaker safety audit findings.
- [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) — Upstream versions, licenses, and attribution.
