# Third-party notices

Prophesee Capture is a pure Blood macOS application. This file records the primary upstream projects, pinned versions, licenses and repositories used by the shipped product, plus historical benchmark attribution for the legacy comparison cohorts that remain in retained benchmark evidence. The Blood package graph is pinned in `blood/package.lock`; every package retains its own copyright and license.

## Application runtime

| Component | Version | License | Repository | Use |
| --- | --- | --- | --- | --- |
| Blood | 0.0.19, commit `2d107f137191b2c89b36998034017627a48fbf34` | MIT | https://github.com/anomalyco/blood | Application language and compiler, standard library (`std.compress.zstd`, `std.sys.Fs`, `std.sys.Clock`) and upstream `pkg/ui` UI/runtime packages |
| Rerun viewer | 0.43.2 | MIT OR Apache-2.0 | https://github.com/rerun-io/rerun | Independent derived-visualization viewer bundled as `Rerun.app` in the packaged application; not linked into the Blood binary |

Blood packages resolve from the pinned v0.0.19 commit recorded in `tools/blood-pin.toml`, `blood/package.lock` and `flake.nix`; the locked `ui` package carries package metadata version `0.1.0` from Blood tag `v0.0.19`. Upstream `pkg/ui` packages are fetched into the ignored `blood/.blood` package cache; its upstream macOS host sources are not tracked in this repository.

## Minimal Swift helpers and system frameworks

The project's minimal Swift helpers in `tools/appkit-bridge` and `tools/application-control` are built with the host Xcode Swift/SwiftPM toolchain through `tools/system-exec.nu`. They import Apple-provided AppKit, Foundation, Darwin, IOKit and Synchronization modules. The AppKit, Foundation, Darwin, IOKit, CoreGraphics, Metal, Synchronization, LaunchServices and Swift runtime components are provided by the host Xcode toolchain and macOS; they are not redistributed with this project. No third-party Swift packages are linked.

## Build and verification tools

The pinned build environment uses the Blood compiler v0.0.19 (MIT) and Nix/nixpkgs (MIT) through the repository-local flake and `flake.lock`, plus the host Xcode Swift toolchain for the minimal Swift helpers. These are development tools and are not redistributed with the application except where their licenses permit it.

## Historical benchmark cohorts (not shipped)

Retained benchmark evidence and the local `snapshots/00-benchmark-comparison.png` poster reference historical comparison cohorts that are not part of the shipped pure Blood application:

| Component | Version / revision | License | Repository | Historical role |
| --- | --- | --- | --- | --- |
| GPUI and gpui_platform | 0.3.0, gpui revision `29358526635178823e10facbc4c0d1f713deeb0f` | Apache-2.0 | https://github.com/zed-industries/gpui | Cohort 1 GPUI baseline (commit `24ed3a8f`) |
| font-kit | Zed fork, revision `94b0f28` | MIT OR Apache-2.0 | https://github.com/zed-industries/font-kit | Cohort 1 GPUI baseline font dependency |
| Rune | 0.0.1, historical pins `8d5f85715696d29f424ffc80a0d0c5f89957e0d0` (pin `8d5f857`) and `080b6271e3f0d3e15b2d7c0a718265217a6a8084` (pin `080b6271`) | MIT | https://github.com/anomalyco/rune | Cohort 2 Rune before Blood (commit `3fadaf10`) and the archived superseded Cohort 3 Rune-with-Blood hybrid evidence |
| Rune forks (winit, wgpu, naga, accesskit) | Historical pins as above | MIT OR Apache-2.0 | https://github.com/anomalyco/rune | Cohort 2 and archived superseded hybrid Rune UI stack |

GPUI and Rune were used by the legacy comparison implementations only; the shipped product and active Cohort 3 are pure Blood and contain no GPUI, Rune or other legacy runtime code.

## Licensing notes

Dual-licensed components are used under the terms of either offered license. The full text of each license is available from the upstream repositories and installed package metadata. Blood is distributed under the MIT license; the pinned release archive and package graph are recorded in `tools/blood-pin.toml`, `blood/package.lock` and `flake.nix`. The application bundle includes this file as `Contents/Resources/THIRD_PARTY_NOTICES.md`.
