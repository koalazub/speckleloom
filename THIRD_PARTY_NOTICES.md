# Third-party notices

Prophesee Capture is built on open-source software. This file records the primary upstream projects, the versions this repository pins, their licenses and their repositories. The complete resolved legacy Rust dependency graph is pinned in `Cargo.lock`; the Blood package graph is pinned in `blood/package.lock`. Every package retains its own copyright and license.

## Neuromorphic Drivers

- Project: Neuromorphic Drivers (neuromorphic-rs)
- Repository: https://github.com/neuromorphicsystems/neuromorphic-rs
- Authors: International Centre for Neuromorphic Systems; Alexandre Marcireau
- License: MIT, Copyright (c) 2020 International Centre for Neuromorphic Systems
- Used for: EVK4 device access, configuration, clock and rate limiting, EVT3 decoding and native acquisition
- Rust crate: `neuromorphic-drivers` 0.17.0
- License text: `neuromorphic_drivers.LICENSE`, bundled as `Contents/Resources/neuromorphic_drivers.LICENSE`

## Acquisition and data

| Component | Version | License | Repository |
| --- | --- | --- | --- |
| Rerun | 0.43.2 Rust SDK and viewer | MIT OR Apache-2.0 | https://github.com/rerun-io/rerun |
| MCAP | 0.26.0 | MIT | https://github.com/foxglove/mcap |
| FlatBuffers | 25.12.19 | Apache-2.0 | https://github.com/google/flatbuffers |

## Error handling

| Component | Version | License | Repository |
| --- | --- | --- | --- |
| thiserror | 2.0.21 | MIT OR Apache-2.0 | https://github.com/dtolnay/thiserror |
| anyhow | 1.0.104 | MIT OR Apache-2.0 | https://github.com/dtolnay/anyhow |

## macOS application

| Component | Version | License | Repository |
| --- | --- | --- | --- |
| Blood | 0.0.19, commit 2d107f137191b2c89b36998034017627a48fbf34 | MIT | https://github.com/anomalyco/blood |
| Rune (legacy UI context) | 0.0.1, revision 080b6271e3f0d3e15b2d7c0a718265217a6a8084 | MIT | https://github.com/anomalyco/rune |
| Rune forks (winit, wgpu, naga, accesskit) | pinned with Rune | MIT OR Apache-2.0 | https://github.com/anomalyco/rune |
| memmap2 | 0.9.12 | MIT OR Apache-2.0 | https://github.com/RazrFalcon/memmap2-rs |
| metal | 0.33.0 | MIT OR Apache-2.0 | https://github.com/gfx-rs/metal-rs |
| block (vendored, patched 0.1.6) | 0.1.6 | MIT | http://github.com/SSheldon/rust-block |
| sha2 | 0.10.9, 0.11.3 | MIT OR Apache-2.0 | https://github.com/RustCrypto/hashes |
| unicode-segmentation | 1.13.3 | MIT OR Apache-2.0 | https://github.com/unicode-rs/unicode-segmentation |
| libc | 0.2.191 | MIT OR Apache-2.0 | https://github.com/rust-lang/libc |
| RMCP (Rust MCP SDK) | 3.13.0 | Apache-2.0 | https://github.com/modelcontextprotocol/rust-sdk |

Blood packages resolve from the pinned v0.0.19 commit recorded in `tools/blood-pin.toml` and `blood/package.lock`; upstream `pkg/ui` is fetched into the ignored `blood/.blood` package cache. Rune crates resolve from the exact revision recorded in `tools/rune-pin.toml` and `Cargo.lock` for legacy UI context.

## Build and verification tools

The pinned build environment uses the Blood compiler v0.0.19 (MIT), and for legacy paths the Rust toolchain (MIT OR Apache-2.0), fenix (MIT), nixpkgs (MIT), the FlatBuffers compiler (Apache-2.0) and cargo-nextest (MIT OR Apache-2.0). These are development tools and are not redistributed with the application except where their licenses permit it.

The AppKit, Metal, CoreGraphics, Foundation and Swift runtime components are provided by the host Xcode toolchain and macOS. They are not redistributed with this project.

## Licensing notes

Dual-licensed dependencies are used under the terms of either offered license. The full text of each license is available from the upstream repository and in the installed package metadata. The bundled `neuromorphic_drivers.LICENSE` covers the native driver used by the acquisition path. The `block` crate is vendored at `crates/block` with a local edition-2024 compatibility patch (inhabited extern class type, explicit `"C"` ABIs, `unsafe` blocks in unsafe functions); upstream `block` releases predate those requirements and are unmaintained.
