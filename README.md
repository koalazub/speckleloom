# Prophesee Capture

Native Apple Silicon macOS software for capturing, replaying, and safely operating a laser-speckle tactile sensing bench.

---

## Why this project exists

Event cameras detect brightness changes asynchronously at microsecond resolution, capturing rapid speckle motion across an illuminated tactile skin without frame-rate blur. Off-the-shelf camera tools treat preview, recording, and lab hardware as disconnected scripts, which risks losing raw sensor evidence or leaving physical bench equipment in an unknown state.

Prophesee Capture brings event capture, bench instrumentation, physical shaker safety, and read-only recording replay into one deterministic desktop application built specifically for tactile sensing experiments.

```mermaid
flowchart LR
    Lab["Tactile Bench Experiment"] --> App["Prophesee Capture (macOS)"]
    App --> Preview["Live Preview & Signal Plots"]
    App --> Record["Lossless Raw & MCAP Trials"]
    Record --> Analysis["Offline Replay & Rerun Analysis"]
```

---

## How it connects to the experiment

A laser illuminates an elastomer tactile skin while a mechanical shaker applies controlled indentation or shear. A Prophesee EVK4 event camera records the resulting speckle pattern shifts alongside contact and displacement sensors so every trial can be studied on a shared timeline.

- **EVK4 event camera** captures microsecond `ON`/`OFF` speckle events and external triggers.
- **Keysight 33521A waveform generator** drives the power amplifier and mechanical shaker.
- **Keysight DSO-X 2024A oscilloscope** measures LVDT needle displacement across its calibrated stroke.
- **Piezo contact sensor** records tactile contact timing.
- **Bench display darkening** blanks instrument front panels over SCPI to keep ambient light off the dark optical bench during trials.

```mermaid
flowchart TB
    Laser["Coherent Laser & Tactile Skin"] --> EVK4["Prophesee EVK4 Event Camera"]
    Wavegen["Keysight 33521A Waveform Generator"] --> Amp["Power Amplifier"]
    Amp --> Shaker["Mechanical Shaker & Needle"]
    Shaker --> Laser
    Shaker --> LVDT["LVDT via DSO-X 2024A Scope"]
    Shaker --> Piezo["RP2040 Piezo Contact Sensor"]
    EVK4 --> Host["Prophesee Capture (Apple Silicon Mac)"]
    LVDT --> Host
    Piezo --> Host
    Host -->|"SCPI stage, arm, disarm, darken"| Wavegen
    Host -->|"SCPI darken & readout"| LVDT
```

---

## Built in Blood

Prophesee Capture is written in [Blood](https://blood-lang.org), a memory-safe native systems language with no garbage collector and compile-time effect tracking. Building the UI and core data paths directly in Blood gives the app predictable low-latency frame pacing for millions of events per second, minimal idle CPU usage, explicit control over memory bounds and side effects, and a single native Apple Silicon executable backed by Blood's GPU-accelerated `pkg/ui` toolkit and standard library (`zstd`, filesystem, clock), paired only with minimal Swift AppKit helpers for macOS hardware hooks.

```mermaid
flowchart LR
    UI["Blood UI (pkg/ui + Metal)"] --> Core["Blood Core (Preview, Recording, Replay, Safety, Supervisor)"]
    Core --> Std["Blood Stdlib (zstd, Fs, Clock)"]
    Core --> Swift["Minimal Swift AppKit & IOKit Helpers"]
    Std --> Binary["Single Native ARM64 macOS App"]
    Swift --> Binary
```

---

## One stream, independent channels

The app opens one hardware or file stream and fans data into isolated channels. Starting a live preview never creates a file, pausing preview never interrupts a trial, and a slow or failed visualization path cannot stop raw sensor capture.

- **Raw evidence** preserves untouched sensor blocks as the authoritative record.
- **MCAP recordings** store indexed events, triggers, piezo samples, LVDT samples, clock anchors, and operator context for replay and analysis.
- **Derived views** (live preview, plots, and optional Rerun inspection) stay decoupled and never overwrite source recordings.

```mermaid
flowchart LR
    Stream["Single Open Event Stream"] --> Raw["Raw Sensor Evidence (Authoritative)"]
    Stream --> MCAP["Indexed MCAP Trial (Analysis & Replay)"]
    Stream --> Prev["Live Preview (Replace-Latest)"]
    Stream --> Viz["Derived Plots & Rerun Viewer"]
```

---

## Physical safety and truthful state

Because the waveform generator drives a physical shaker through a power amplifier, the interface treats hardware state conservatively: an unreachable or unqueried device stays **`Unknown`** and is never reported as `OFF` or `0`. Arming requires verified readback, and explicit disarming (`OUTPut OFF` and sync off) governs recording stop, faults, quit, and source changes alongside an always-reachable **`Disarm Shaker`** control.

```mermaid
stateDiagram-v2
    [*] --> Unknown
    Unknown --> ConfirmedOff : Verified Readback OFF
    ConfirmedOff --> ConfirmedOn : Readback Pass & Arm
    ConfirmedOn --> DisarmPending : Stop, Quit, Fault, or Disarm
    DisarmPending --> ConfirmedOff : Verified Readback OFF
    DisarmPending --> Faulted : Link Lost or Timeout
    ConfirmedOn --> Faulted : USB Disconnect or Interlock
    Faulted --> Unknown : Manual Physical Check & Reconnect
```

---

## Workspace and offline replay

The window is organized into three panes: a left rail for source, setup, and bench controls; a centre viewport for event preview and signal plots; and a right rail for recording, safety status, and replay inspection. Away from the physical bench, the same app opens existing `.mcap` trials read-only for timeline scrubbing, filtering, provenance inspection, and Rerun export without modifying the source files.

```mermaid
flowchart LR
    subgraph Live["At the Bench"]
        Cam["EVK4 + Bench Instruments"] --> LiveUI["Preview, Arm, Record, Disarm"]
    end
    subgraph Offline["Away from the Bench"]
        Files["Saved MCAP Trials (Read-Only)"] --> ReplayUI["Scrub, Filter, Plots & Provenance"]
    end
    LiveUI --> Workspace["Three-Pane Capture Workspace"]
    ReplayUI --> Workspace
```

---

## Running and further documentation

The repository uses a Nix flake for reproducible tooling and `just` as its stable task entry point so commands stay discoverable even as workflows evolve. Enter the environment (`nix develop` or `direnv allow`) and run `just --list` to see current build, test, package, and install tasks. Live EVK4 and physical shaker rig validation remain a separate lab acceptance gate from software and offline replay verification.

```mermaid
flowchart LR
    Env["Nix Flake Environment"] --> Tasks["just --list (Task Surface)"]
    Tasks --> Verify["Build & Test"]
    Tasks --> Bundle["Package & Install App"]
```

- [docs/benchmarks.md](docs/benchmarks.md) — Three-cohort benchmark methodology, metrics, and refresh contract.
- [docs/blood-ui-audit.md](docs/blood-ui-audit.md) — Active UI, host, and physical shaker safety audit findings.
- [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) — Upstream versions, licenses, and attribution.
