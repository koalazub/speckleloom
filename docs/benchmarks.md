# Benchmarks

This contract records the three-cohort benchmark structure, shared and differing harness methodology, metric definitions, current evidence, audit caveats, poster requirements, rerun commands and the pure-Blood refresh contract. The local social-media visualization source is `snapshots/00-benchmark-comparison.png`; it is ignored and local only, not hosted and not an HTML wrapper.

No cell in this document is inferred or fabricated. Where evidence does not exist, the missing measurement is stated explicitly. Synthetic and replay benchmarks are not live EVK4 hardware validation or performance acceptance, which remains gated until 2026-01-05. No competitive ranking or single-run superiority claim is supported by the current evidence.

## Cohorts and evidence

| Cohort | Implementation | Commit / pins | Measurement dates | Canonical evidence |
| --- | --- | --- | --- | --- |
| **1 · GPUI baseline** | Original GPUI macOS app | GPUI commit `24ed3a8f` | Live `2026-12-20T06:32:31Z`; frozen replay baseline `2026-12-19` | `live-gpui.json`; `replay-baseline.json` |
| **2 · Rune before Blood** | Rune rewrite before the Blood backend | Rune commit `3fadaf10`; Rune pin `8d5f857` (`8d5f85715696d29f424ffc80a0d0c5f89957e0d0`) | Live `2026-12-20T06:33:30Z`; replay runs `2026-12-20` | `live-rune.json`; `replay-current.json` (median of `replay-clean-1..15.json`) |
| **3 · Rune with Blood v0.0.19** | Rune shell with Blood UI plus hybrid Rust FFI/Metal backend; superseded pre-pure-Blood cohort, **not** the pure Blood app | Blood v0.0.19 commit `2d107f137191b2c89b36998034017627a48fbf34`; Rune pin `080b6271` (`080b6271e3f0d3e15b2d7c0a718265217a6a8084`) | Live `2026-12-23T05:00:49Z`; replay/event/bundle evidence `2026-12-23` | `live-blood.json`; `replay-blood.json`; `blood-event-render.json`; `blood-bundle.json` |

Additional retained evidence: `event-render.json` (Rune native preview pipeline on Rune pin `080b6271`, see caveat below); `replay-after-1..10.json` (earlier 10-run replay series present in the evidence directory, not used for the canonical 15-run median).

Current caveats on identity:
- Cohort 3 is the intermediate Rune-with-Blood hybrid, not a pure Blood measurement. `live-blood.json` records revision `blood-v0.0.19-rune-080b6271`; `blood-event-render.json` has `backend_use_metal: true`, `truth_metal_ok: true` and no `preview_accumulator`; `blood-event-render.json` and `blood-bundle.json` describe the hybrid FFI/Metal binary whose 3,146,048-byte executable contains Rust `native_replay`/`native_preview` symbols. **The final pure-Blood cohort refresh (`pcap-w8j.13`) replaces these hybrid FFI/Metal evidence files; archive the superseded hybrid evidence separately rather than mixing schemas.** Until new pure-Blood evidence JSONs exist, the cohort 1–3 numbers below are the retained comparison and must not be replaced with guesses or placeholder cells.
- The `event-render.json` run is Rune native preview on Rune pin `080b6271` (the cohort 3 pin), not the cohort 2 pin `8d5f857`; do not label it as a cohort 2 measurement.
- `blood/package.lock` pins the `ui` package whose package metadata version is `0.1.0` at Blood tag `v0.0.19` and commit `2d107f137191b2c89b36998034017627a48fbf34`; do not describe it as "ui v0.0.19".

## Shared and differing harness methodology

| Harness | Shared method | Cohort differences and caveats |
| --- | --- | --- |
| **Live desktop** | `measure_launch` harness: 5 independent sequential trials per cohort (not paired/interleaved and not sandboxed), 2 s settle then 4 s idle CPU delta; median reported; launch is the first on-screen CGWindow proxy, not the first painted event pixel. | Measurement dates differ (GPUI/Rune live on 2026-12-20; Rune with Blood live on 2026-12-23). Window geometries differ: GPUI `990×750`, Rune before Blood `990×720`, Rune with Blood `1100×800`. GPUI and Rune live used Nix-packaged app bundles with five helper binaries; Rune with Blood used the built target executable (3,146,048 B) inside a minimal ad-hoc-signed 4,145,152 B (4048 KiB) launch wrapper, not an installer-packaged bundle (`bundle_bytes: null` in `blood-bundle.json`). Packaging and bundle-size comparisons are asymmetric; no paired/interleaved control exists, and retained live JSONs omit host/OS/profile/command identity and artifact hashes. Raw launch samples: GPUI 350.5–430.8 ms; Rune before Blood 255.9–327.5 ms; Rune with Blood 239.7–1082.0 ms, where trial 1 is a 1082.0 ms outlier and the other four trials are 239.7–277.4 ms. |
| **Replay** | Same 1,000,000-event MCAP fixture: 2,018,471 bytes, 1,000,000 events, 10 triggers, 11 chunks, 500 batches, max 65,536 events/batch, 64 seeks. Debug-profile harness; indexed seek strategy `chunk_message_index` in the retained reports. | GPUI baseline is one frozen debug run on `baseline-replay.mcap` from 2026-12-19 (`n=1`; `summary_load_ms` is `null`/not reported; no dispersion). Rune before Blood and Rune with Blood are medians of 15 clean debug runs (`replay-current.json` and `replay-blood.json` both record `_runs: 15`). Rune before Blood raw runs (`replay-clean-1..15.json`) are present and show substantial spread: sequential throughput 6.30–12.15 M ev/s (median 8.05), sequential elapsed 82.29–158.61 ms, seek p50 36.86–47.71 ms, seek p95 56.87–61.92 ms, open 7.12–18.80 ms, first batch 5.58–16.01 ms. Rune with Blood raw 15-run files and dispersion are absent; `replay-blood.json` has no timestamp or source hash, and `replay-current.json` has no timestamp or source hash either. `replay-blood.json` reports `fixture: false` even though its source path, byte size and counts match the same fixture; identify the fixture by path/bytes/counts, never by that flag. Pure Blood `replay.blood` currently excludes chunk decode from `open_ms` (`open_chunks_decoded: 0`, `open_bytes_decompressed: 0`) whereas retained legacy evidence decoded 3 chunks / 1,482,137 bytes during open; open-time scope is not comparable until aligned. |
| **Event render** | Same synthetic EVK4-shaped fixture, explicitly **not live hardware**: 1280×720 sensor, 10 ms accumulation window, 60 frames, 50,000 events/frame, 3,000,000 events, frame interval 16,666 µs, timestamp span 999,960 µs, truth fixture 12 events. | GPUI has no event-preview benchmark harness; no GPUI event-render numbers exist and none are inferred. `event-render.json` is the Rune native preview optimized test-profile bench on Rune pin `080b6271` (the cohort 3 pin, not `8d5f857`): it pre-generates the 3M events outside timing and measures only accumulator CPU/Metal histograms plus Rune frame prepare/simulated queue, with no texture upload, UI or present stage; its throughput bars are wall-clock averages. `blood-event-render.json` is the hybrid Blood app FFI backend + Metal UI headless bench in a `1100×800@2x` window, measuring end-to-end UI frame stages (backend step, texture upload, UI step, present, total frame) plus full-frame readback. The stage boundaries, event generation timing and throughput definitions differ; they are not interchangeable. Pure Blood `Preview.step_synthetic` generates 50,000 events and allocates its event `Vec` inside the timed backend step, unlike Rune's pre-generated fixture; align harnesses or separate stage metrics before the final comparison. |

## Truth check scopes

- **Rune (`event-render.json`)**: `truth_fixture_events: 12` drives coordinate and polarity truth checks; `cpu_metal_pixel_mismatches: 0` is a separate CPU-vs-Metal parity check over the workload; `rune_palette_mismatches: 0`, `invalid_pixel_codes: 0`, `rune_positive_pixels: 14940`, `rune_negative_pixels: 14939` and palette RGBA checks cover the rendered pixels. The 12-event truth fixture, 3M-event throughput workload and CPU/Metal parity are distinct scopes; a zero mismatch count does not mean a dense 3M-event truth image was compared.
- **Hybrid Blood (`blood-event-render.json`)**: `truth_cpu_ok: true` and `truth_metal_ok: true` are backend truth booleans over 3,000,000 processed events and 60 built frames; `blood_truth_frame_ok`, `blood_truth_upload_ok` and `blood_readback_ok` confirm the host frame/upload/readback path. The full-frame comparison covers 921,600 pixels, but the truth frame is sparse: 921,594 background, 3 positive and 3 negative pixels (0 other), with rendered counts 921,594/3/3/0 and 0 mismatches. This is a sparse palette/readback check, not dense visual equivalence across all 3M events. `blood_rendered_palette_ok` and `blood_rendered_truth_ok` are true.
- Pure Blood `bench.blood` extends the report with `truth_ui_render_ok` and `backend_use_metal: false`, `preview_accumulator: "blood_cpu_histogram"`; the refresh must state its truth scope explicitly and must not imply dense 3M-event pixel coverage from a sparse truth frame.

## Metric definitions

### Live desktop

- **Launch to first window (`launch_to_first_window_ms`)**: elapsed milliseconds from process launch to the first on-screen CGWindow proxy; a launch proxy, not rendered event pixels.
- **Idle CPU (`idle_cpu_percent`)**: process CPU percentage over the 4 s window after the 2 s settle; percent of one core and may exceed 100% across threads/cores.
- **Settled RSS (`idle_rss_kib`)**: resident memory in KiB after settle; MiB = KiB / 1024.
- **Window bounds**: window width × height in points recorded by the harness.
- **Minimal wrapper / executable bytes**: on-disk bytes for the un-packaged launch wrapper and target executable in `blood-bundle.json`; `bundle_bytes: null` means no installer-packaged bundle was measured.

### Replay

- **Fixture**: 2,018,471-byte MCAP with 1,000,000 events, 10 triggers, 11 chunks, 500 batches, max 65,536 events/batch and 64 seeks.
- **Open (`open_ms`)**: MCAP summary load plus scan/open time. Scope differs between retained legacy/FFI evidence (decodes chunks during open) and pure Blood `replay.blood` (metadata scan only, no chunk decode).
- **Summary load (`summary_load_ms`)**: summary probe time; GPUI baseline reports `null`.
- **First batch (`first_batch_latency_ms`)**: time to first decoded batch.
- **Sequential scan (`sequential_elapsed_ms`, `sequential_events_per_s`)**: full scan/decode of all events; throughput = event count / elapsed seconds.
- **Seek first batch (`seek_first_batch_p50_ms`, `seek_first_batch_p95_ms`)**: p50 and p95 first-batch latency across 64 indexed seeks.
- **Peak retained (`peak_retained_bytes`)**: peak reader/index plus batch payload accounted in bytes; subcomponents (`peak_reader_retained_bytes`, `peak_batch_retained_bytes`) are retained in evidence JSONs.
- **Index/chunk fields**: `chunk_count`, `index_bytes`, `batches`, `max_events_per_batch`, `seek_strategy`; see the schema notes below before comparing pure-Blood reports with legacy/FFI reports.

### Event render

- **Fixture**: 1280×720 synthetic EVK4-shaped fixture, 10 ms accumulation window, 60 frames × 50,000 events/frame = 3,000,000 events, 16,666 µs frame interval, 999,960 µs timestamp span, 12-event truth fixture. Synthetic, not live EVK4.
- **Rune native preview (`event-render.json`)**: CPU and Metal histogram frame p50/p95 latency (`cpu_frame_p50_ms`/`p95_ms`, `metal_frame_p50_ms`/`p95_ms`); CPU/Metal wall-clock throughput in events per second (`cpu_events_per_s`, `metal_events_per_s`) and `metal_speedup`; Rune frame preparation p50/p95 (`rune_frame_prepare_p50_ms`/`p95_ms`); retained bytes; queue accepted/rejected frames and backlog bytes; truth checks (coordinate, polarity, CPU/Metal pixel, invalid pixel code, palette mismatches) and positive/negative pixel counts with palette RGBA. Events are pre-generated outside timing; no upload/UI/present stage is measured. The 4.89 M ev/s Metal figure is a wall-clock average; the p50-implied value from 50,000 events / 10.918 ms is about 4.58 M ev/s.
- **Hybrid Blood app FFI backend + Metal UI (`blood-event-render.json`)**: backend step p50/p95 (event accumulation/build), texture upload p50/p95, UI step p50/p95, present p50/p95, total frame p50/p95, all in microseconds in JSON and milliseconds in tables; `ui_millions_events_per_s_milli` is thousandths of millions of events per second (1560 = 1.560 M ev/s measured end-to-end); `backend_events_processed`/`backend_frames_built` and `backend_retained_bytes`; full-frame truth flags (`truth_cpu_ok`, `truth_metal_ok`, `blood_truth_frame_ok`, `blood_truth_upload_ok`, `blood_readback_ok`, `blood_rendered_palette_ok`, `blood_rendered_truth_ok`) and pixel counts/mismatches.
- **Pixel truth**: background RGBA `(0,0,0,255)`, positive `(255,205,0,255)`, negative `(0,184,255,255)`. The Blood renderer readback is compared pixel-by-pixel over all 921,600 pixels (1280×720); palette truth requires nonzero pixels, zero `other` pixels and equal background/positive/negative counts; truth requires frame/upload/readback success, palette truth and zero mismatches. The 921,600-pixel comparison uses a sparse 6-non-background-pixel truth frame; it is not a dense 3M-event reference image.
- **Derived values**: the hybrid Blood backend-stage rate `50,000 events/frame ÷ backend step p50` is about 2.41 M ev/s for the current `20.725 ms` step; it is a derived estimate from backend p50, not the measured end-to-end UI throughput (`1.560 M ev/s`). Rune's wall-clock Metal throughput (4.89 M ev/s) differs from its p50-implied rate (about 4.58 M ev/s). Do not mix derived, p50-implied and measured end-to-end rates in one comparison.

## Current results

### Live desktop (median of 5 independent sequential trials)

| Metric | GPUI `24ed3a8f` | Rune before Blood `3fadaf10` | Rune with Blood v0.0.19 | Units / notes |
| --- | ---: | ---: | ---: | --- |
| Launch to first window | 363.2 | 319.7 | 273.7 | ms, median; ranges 350.5–430.8 / 255.9–327.5 / 239.7–1082.0 (trial 1 outlier) |
| Idle CPU | 153.3 | 111.3 | 2.0 | % core, 4 s delta after 2 s settle |
| Settled RSS | 94.4 | 90.3 | 79.7 | MiB, median (`96704`, `92496`, `81648` KiB) |
| Window | 990×750 | 990×720 | 1100×800 | points |
| Profile | Nix-packaged bundle | Nix-packaged bundle | target exe in 4048 KiB minimal wrapper, ad-hoc signed, not installer-packaged | packaging asymmetric |
| Evidence | `live-gpui.json` | `live-rune.json` | `live-blood.json` | `blood-bundle.json` for wrapper/executable scope |

### Replay (same 1,000,000-event MCAP fixture)

| Metric | GPUI baseline (n=1 frozen debug run) | Rune before Blood (n=15 median) | Rune with Blood (n=15 median, raw runs absent) | Units / notes |
| --- | ---: | ---: | ---: | --- |
| Open fixture | 18.9 | 13.4 | 17.6 | ms (`18.889`, `13.357`, `17.622`); scope differs in pure Blood |
| Summary load | not reported (`null`) | 0.1 | 0.2 | ms (`0.11`, `0.2`) |
| First batch | 9.7 | 14.0 | 13.9 | ms (`9.745`, `13.956`, `13.861`) |
| Sequential 1M events | 92.3 | 124.2 | 113.0 | ms (`92.326`, `124.185`, `112.996`) |
| Sequential throughput | 10.83 | 8.05 | 8.85 | M ev/s (`10831141.155`, `8052510.42`, `8849834.921` ev/s); Rune before Blood range 6.30–12.15 |
| Seek first batch p50 | 48.3 | 42.8 | 40.7 | ms over 64 seeks (`48.27`, `42.752`, `40.749`); Rune before Blood range 36.86–47.71 |
| Seek first batch p95 | 94.1 | 59.0 | 59.0 | ms over 64 seeks (`94.076`, `58.962`, `59.031`); Rune before Blood range 56.87–61.92 |
| Peak retained | 2,134,440 | 2,134,440 | 2,134,456 | bytes |
| Index bytes | 2,344 | 2,344 | 2,352 | bytes |
| Evidence | `replay-baseline.json` | `replay-current.json` | `replay-blood.json` | Rune before Blood median under `replay-clean-1..15.json`; provenance gaps below |

### Event render (synthetic 1280×720, 10 ms, 60 frames × 50,000 events)

#### Rune native preview (`event-render.json`, Rune pin `080b6271`)

| Metric | Value | Units / notes |
| --- | ---: | --- |
| CPU frame p50 / p95 | 40.80 / 43.79 | ms (`40.795792` / `43.786916`) |
| Metal frame p50 / p95 | 10.92 / 11.55 | ms (`10.918334` / `11.546292`) |
| CPU throughput | 1.42 | M ev/s wall-clock average (`1423466.803` ev/s) |
| Metal throughput | 4.89 | M ev/s wall-clock average (`4887112.459` ev/s; `3.43×` CPU speedup) |
| Rune frame prepare p50 / p95 | 4.67 / 5.68 | ms (`4.66875` / `5.677458`) |
| Frames accepted / rejected | 60 / 0 | queue; backlog `55,296,000` bytes |
| Retained bytes CPU / Metal | 73,736,456 / 8,456 | bytes |
| Truth mismatches | 0 coordinate; 0 polarity; 0 CPU/Metal pixel; 0 invalid pixel code; 0 palette | 12-event truth fixture separate from 3M parity workload; positive 14,940; negative 14,939 pixels |
| Palette RGBA | positive `[255,205,0,255]`; negative `[0,184,255,255]` | matches Blood palette constants |
| Stage scope | accumulator CPU/Metal histogram + simulated queue prepare; 3M events pre-generated outside timing | no texture upload/UI/present stage measured |

#### Hybrid Blood app FFI backend + Metal UI (`blood-event-render.json`, superseded evidence)

| Metric | Value | Units / notes |
| --- | ---: | --- |
| Backend step p50 / p95 | 20.73 / 22.34 | ms (`20725` / `22335` µs) |
| Texture upload p50 / p95 | 3.06 / 4.17 | ms (`3059` / `4171` µs) |
| UI step p50 / p95 | 0.77 / 1.45 | ms (`767` / `1448` µs) |
| Present p50 / p95 | 5.09 / 8.53 | ms (`5088` / `8527` µs) |
| Total frame p50 / p95 | 29.33 / 35.60 | ms (`29328` / `35598` µs) |
| UI throughput | 1.56 | M ev/s measured end-to-end (`ui_millions_events_per_s_milli = 1560`) |
| Processed | 3,000,000 events; 60 frames built | `backend_retained_bytes = 8456` |
| Truth | frame/upload/readback OK; palette OK; 0 mismatches | 921,600 pixels: 921,594 background, 3 positive, 3 negative, 0 other (sparse truth frame) |
| Evidence scope | headless `1100×800@2x`; `backend_use_metal: true`; hybrid binary contains Rust `native_replay`/`native_preview` symbols | synthetic fixture, not live EVK4; superseded by pure-Blood refresh |

#### GPUI baseline

No event-preview benchmark harness exists for GPUI. The event-render row is not measured for GPUI and no value is inferred.

## Provenance gaps and poster audit

### Evidence provenance gaps to close in `pcap-w8j.13`

- Live JSONs contain trial samples and timestamps but no host/OS/architecture/kernel, build profile, command/flags, bundle hash or paired/interleaved order; raw launcher logs are not attached.
- Replay evidence contains no host/OS/profile/command or source/fixture SHA-256; GPUI is `n=1` frozen, Rune before Blood has 15 raw runs, Rune with Blood records `_runs: 15` but its raw per-run files, dispersion, timestamp and source hash are absent. `replay-baseline.json` has `summary_load_ms: null`; current pure Blood `open_ms` excludes chunk decode. `event-render.json` and `blood-event-render.json` carry no JSON timestamps; dates rely on file mtimes.
- Live/packaging asymmetry and differing window geometries/dates remain unadjusted; no paired control exists. Blood's trial-1 1082 ms launch outlier is retained and must not be dropped without recording the exclusion rule.
- Poster source audit (`snapshots/00-benchmark-comparison.png`): current poster is a 2400×2389 PNG only, with no SVG. Its generator is a temporary Python/PIL script outside the `just` task surface; the final refresh must use a reproducible Blood-native generator invoked through the task surface. Known poster defects: contrast failures (SUBTLE/CARD 3.04:1, SUBTLE/BG 2.72:1, MUTED/BG 4.23:1, GPUI/CARD 4.37:1, pills GPUI 3.30:1, RUNE 4.25:1, GOOD 4.47:1, BAD 4.33:1, AMBER 3.97:1), essential text at 10.2–11.8 px too small for social scaling; ambiguous "Live desktop profile" label; "24/24 passed" derived from a regex count of `shell_tests.blood` declarations, not test execution and excluding other `*_tests.blood` files; "ui v0.0.19" label while package metadata version is `0.1.0` at tag `v0.0.19`; hardcoded historical executable sizes `23540`/`61436` KiB that differ from `stat` measurements `23536`/`61433` KiB; `blood_ready` gate does not validate truth flags/mismatches/screenshot or identity fields; timestamps inferred from mtimes rather than JSON.

### Poster refresh requirements

The final pure-Blood poster must be regenerated locally from pure-Blood evidence only, with a Blood-native reproducible generator on the `just` surface, accessible contrast (WCAG AA for essential text, >= 3:1 for large labels/pills), legible social-scale typography, correct identities (`ui` package metadata 0.1.0 pinned from Blood tag `v0.0.19`; no FFI/Metal/Rune-pin claims for the pure Blood cohort), no amber Metal truth placeholder, validated JSON-to-poster numbers/timestamps, and no "24/24 passed" declaration-count claim. Keep it local and ignored; do not add hosted HTML wrappers. Archive superseded hybrid evidence and poster separately.

## Report schema and pure-Blood refresh notes

The pure Blood CLI emits new evidence reports through `blood/replay.blood` (`bench_report_json`) and `blood/bench.blood` (`bench_json`). When refreshing cohort 3 from the pure Blood app, preserve the raw JSON and update tables from the new reports only. Known schema/semantic differences from the retained FFI/legacy evidence:

- **Replay `fixture`**: pure Blood sets `fixture: false` unconditionally. It is still the synthetic 1,000,000-event benchmark fixture; identify it by source path, byte size and counts, not this flag.
- **Replay index/open fields**: pure Blood emits `seek_strategy: "chunk_index"`, populates `indexed_event_count`/`indexed_trigger_count` and `activity_bins` (256 bins), and reports `open_chunks_decoded: 0`, `open_bytes_decompressed: 0`, `index_phase_at_first_batch: "Pending"`, `index_wait_ms` separately from open. The retained evidence has `seek_strategy: "chunk_message_index"`, `indexed_event_count: 0`, `indexed_trigger_count: 0`, `activity_bins: 0`, `open_chunks_decoded: 3`, `open_bytes_decompressed: 1482137` (old Rust schema). Treat these fields as harness-specific and state the schema when they change; do not mix old and new definitions in one delta.
- **Replay report fields**: `source`, `fixture`, `source_bytes`, `event_count`, `trigger_count`, `declared_event_count`, `declared_trigger_count`, `declared_message_count`, `chunk_count`, `index_bytes`, `open_ms`, `summary_load_ms`, `open_chunks_decoded`, `open_bytes_decompressed`, `index_phase_at_first_batch`, `index_wait_ms`, `indexed_event_count`, `indexed_trigger_count`, `activity_bins`, `first_batch_latency_ms`, `batches`, `sequential_elapsed_ms`, `sequential_events_per_s`, `seek_count`, `seek_first_batch_p50_ms`, `seek_first_batch_p95_ms`, `peak_retained_bytes`, `peak_reader_retained_bytes`, `peak_batch_retained_bytes`, `seek_strategy`, `max_events_per_batch`.
- **Event-render report fields**: pure Blood emits `fixture: "synthetic_evk4_shaped_not_live_hardware"`, `cohort: "blood"`, `window`, `backend_use_metal: false`, `preview_accumulator: "blood_cpu_histogram"`, width/height, `accumulation_ms`, `frames`, `events_per_frame`, `events`, `frame_interval_us`, `backend_events_processed`, `backend_frames_built`, `backend_retained_bytes`, `truth_cpu_ok`, `truth_ui_render_ok`, `backend_step_p50_us`/`p95_us`, `texture_upload_p50_us`/`p95_us`, `ui_step_p50_us`/`p95_us`, `present_p50_us`/`p95_us`, `total_frame_p50_us`/`p95_us`, `screenshot_saved`, `ui_millions_events_per_s_milli`, `blood_truth_frame_ok`, `blood_truth_upload_ok`, `blood_readback_ok`, `blood_rendered_pixels`, truth/rendered background/positive/negative/other pixel counts, `blood_rendered_palette_ok`, `blood_rendered_pixel_mismatches`, `blood_rendered_truth_ok`. Pure Blood has no `truth_metal_ok`, `backend_use_metal: true` or FFI/Metal backend claim; it uses the Blood CPU histogram backend and still uploads/presents through the `pkg/ui` host. Its `truth_ui_render_ok` field is new relative to `blood-event-render.json`. The timed backend step currently includes synthetic event generation and `Vec` allocation; record that scope explicitly.
- **Missing data**: write "not reported (`null`)" or "not measured — reason" explicitly. Never infer, interpolate or backfill a missing cell. Validate `blood_ready`-style gates against truth flags, zero mismatches and screenshot existence as well as identity fields before regenerating any poster.

## Re-run commands

Run through the pinned task surface and pinned Blood v0.0.19 compiler only:

```sh
just blood-check
just blood-test
just blood-build
just bench-replay INPUT.mcap OUTPUT.json 100
just bench-event-render OUTPUT.json SCREENSHOT.png 60
just benchmark-report INPUT.mcap target/bench-evidence 100 60
target/prophesee-capture --bench-replay INPUT.mcap OUTPUT.json [SEEK_SAMPLES]
target/prophesee-capture --bench-event-render OUTPUT.json SCREENSHOT.png [FRAMES]
```

- `just blood-build` emits `target/prophesee-capture`.
- `just bench-replay INPUT OUTPUT [SEEKS=100]` runs `target/prophesee-capture --bench-replay ...` (default 100 seek samples).
- `just bench-event-render OUTPUT_JSON SCREENSHOT_PNG [FRAMES=60]` runs `target/prophesee-capture --bench-event-render ...` (default 60 frames) and writes the JSON report plus screenshot PNG.
- `just benchmark-report INPUT [OUTPUT_DIR=target/bench-evidence] [SEEKS=100] [FRAMES=60]` runs both modes and writes `replay.json`, `event-render.json` and `event-render.png` under `OUTPUT_DIR`.
- `just blood-run` forwards the same arguments through the pinned Blood compiler runner when a direct task invocation is preferred.

### Refresh contract (`pcap-w8j.13`)

1. Package and launch the pure Blood app, then collect 5 live-launch trials (record order, host/OS/profile, command/hash, window bounds, raw samples and dispersion), a median of clean replay runs with raw per-run files, fixture/source SHA-256 and timestamps on the same 1,000,000-event MCAP fixture, and the 60-frame × 50,000-event synthetic event-render report from the pure Blood build. Align profiles/stages or document remaining stage differences; pre-generate or explicitly scope event generation; keep `open_ms` scope explicit.
2. Preserve raw evidence JSONs and archive superseded hybrid FFI/Metal evidence separately on `pcap-w8j.13`; record paths, commands, exit codes, dates, commits/pins and hashes on the bead. Do not edit code or flake/justfile from a docs-only task.
3. Regenerate the local poster `snapshots/00-benchmark-comparison.png` from pure-Blood evidence with the Blood-native reproducible generator on the `just` surface, meeting the poster audit requirements above; update `README.md` and this file from the new numbers and keep cohorts 1 and 2 as historical identities.
4. Keep synthetic/replay results distinct from live EVK4 acceptance, which remains gated until 2026-01-05. No fabricated, missing-as-zero, pending or placeholder cells, and no unsupported competitive single-run claims.
