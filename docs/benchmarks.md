# Benchmarks

High-level guide to how Prophesee Capture measures startup, replay, and event rendering across its three architectural cohorts — backed by continuously regenerated charts rather than hand-copied tables.

---

## Why we benchmark & the three cohorts

Migrating from GPUI to Rune and then to pure Blood changed the UI toolkit, packaging footprint, and core data paths. Fixing three named cohorts lets us measure real engineering trade-offs (startup latency, idle CPU, memory footprint, MCAP seek speed, and frame pacing) on verifiable evidence instead of guesswork.

- **Cohort 1 · GPUI baseline (`24ed3a8f`)** — Original Rust + GPUI desktop app (`5` live trials, `1` frozen debug replay run, no event-render harness).
- **Cohort 2 · Rune before Blood (`3fadaf10`, Rune pin `8d5f857`)** — Rust + Rune rewrite before Blood (`5` live trials, `15` verified replay runs; separate historical Rune preview measured on pin `080b6271`).
- **Cohort 3 · Pure Blood `v0.0.19` (`2d107f13`)** — Current pure Blood app (`0.1.0`, `ui 0.1.0 @ v0.0.19`) with native Blood CPU-histogram preview and zero Rust/FFI runtime (`5` installed-bundle live trials, `15` verified replay runs, `60`-frame end-to-end UI loop). *(The report JSON retains the internal key `rune_with_blood` for schema compatibility only.)*

Superseded intermediate hybrid FFI/Metal evidence is archived separately under [`benchmarks/evidence/superseded-hybrid/`](../benchmarks/evidence/superseded-hybrid/) and excluded from active results.

![Three fixed benchmark cohorts across the architecture migration](diagrams/bench-01-cohorts.svg)

---

## What we measure

Each benchmark targets a distinct operator cost using fixed synthetic workloads so runs remain repeatable away from the lab rig:

- **Live desktop** — Launches the packaged `.app` bundle `5` independent sequential times under isolated `HOME`, waits `2 s` to settle, then samples `4 s` of idle CPU and settled RSS alongside verified executable/bundle sizes.
- **MCAP replay** — Scans and performs `64` indexed seeks across a shared synthetic `1,000,000`-event MCAP fixture (`2,018,471 B`, `10` triggers, `11` chunks), reporting medians with min–max dispersion across `15` runs (`n=1` frozen for GPUI).
- **Event render & pixel truth** — Runs `60` synthetic `1280×720` frames (`50,000` events/frame = `3,000,000` events, `10 ms` accumulation) for throughput, plus a separate `12`-event sparse truth fixture checked across all `921,600` rendered pixels against the fixed ON (`255,205,0`) / OFF (`0,184,255`) palette.

![Three benchmark harnesses and exact stage boundaries](diagrams/bench-02-harnesses.svg)

---

## Latest generated benchmark report

Numbers, deltas, sample ranges, and audit notes are continuously regenerated from [`benchmarks/evidence/manifest.json`](../benchmarks/evidence/manifest.json) directly into [`docs/bench-report.svg`](bench-report.svg) (with companion JSON at [`docs/bench-report.json`](bench-report.json) and the local ignored raster poster at `snapshots/00-benchmark-comparison.png`).

![Continuously regenerated three-way benchmark comparison report](bench-report.svg)

---

## Scope boundaries & honest caveats

Read the live report above alongside four structural boundaries:

- **Synthetic & replay only — not live EVK4:** None of these harnesses exercise live camera USB streaming, physical Keysight 33521A shaker actuation, or LVDT interlocks; live rig qualification remains a separate lab gate (held until `2026-01-05`).
- **Live desktop comparability:** Trials are sequential and unpaired across separate dates and window bounds (`990×750` vs `990×720`); Pure Blood's trial-1 cold launch outlier (`1902.6 ms`, trials 2–5 `244.2–360.0 ms`) is retained rather than trimmed, and bundle helper counts differ across toolchains (`4`/`4`/`0`).
- **Replay schema scope:** GPUI is a single frozen debug run (`n=1`, no dispersion). Legacy `open_ms` decodes `3` chunks up front, whereas Pure Blood opens metadata only (`open_chunks_decoded: 0`) and records `index_wait_ms` separately (`chunk_index` vs `chunk_message_index`), so compare open times with that schema split in mind.
- **Event render & truth scope:** GPUI has no preview harness (`N/A` — never inferred). Historical Rune preview pre-generates events outside timing and measures accumulator + simulated queue only, while Pure Blood measures the full end-to-end CPU-histogram UI loop (generation, upload, UI step, present). Derived backend-p50 rates stay separate from measured UI-loop throughput, and the `12`-event truth check verifies palette/pixel fidelity rather than dense `3M`-event equivalence.

![Evidence regeneration pipeline and qualification boundaries](diagrams/bench-03-evidence-gates.svg)

---

## Regenerating benchmarks

Enter the pinned Nix environment (`nix develop` or `direnv allow`) and inspect current benchmark recipes via `just --list`. To rebuild the tracked vector report and machine-readable JSON from checked-in evidence while keeping the raster poster local, run:

```sh
just benchmark-comparison benchmarks/evidence docs/bench-report.json docs/bench-report.svg target/bench-poster.png
```

- [`benchmarks/evidence/manifest.json`](../benchmarks/evidence/manifest.json) — Authoritative host metadata, pinned commits, commands, raw run files, and SHA-256 hashes.
- [`docs/bench-report.svg`](bench-report.svg) — Tracked vector comparison report rendered natively by Blood.
- [`docs/bench-report.json`](bench-report.json) — Tracked machine-readable companion report.
- `snapshots/00-benchmark-comparison.png` — Local ignored raster poster generated by the same Blood pipeline (never hosted or wrapped in HTML).
