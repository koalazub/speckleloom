# Benchmarks

Real-MCAP pipeline benchmark for Prophesee Capture. The benchmark runs the pure Blood replay decoder, CPU histogram preview accumulator, and headless Metal UI/display pipeline over the actual EVK4 recordings in `~/Movies/Prophesee Capture`.

<img src="bench-report.svg" alt="Prophesee Capture real-MCAP pipeline benchmark report" width="100%">

## What is measured

- **MCAP decode throughput and truth** — every root `.mcap` recording is read and decoded end to end. The benchmark records events/s, scan/decode time, chunk and trigger counts, and truth errors from declared-vs-decoded event/trigger/message counts plus timestamp monotonicity.
- **Event preview pipeline (CPU vs GPU/display)** — real MCAP events are decoded into 10 ms windows, accumulated with the Blood CPU histogram preview, rendered to RGBA, uploaded as an external texture, drawn through a headless UI frame, presented, and read back. CPU decode/accumulate/render stages are reported separately from GPU/display upload/UI/present/readback stages.
- **Truth error rates** — event preservation and pixel-level readback are compared with an independent reference derived from the decoded MCAP events; dropped events, event-count mismatches, CPU reference mismatches, and readback pixel mismatches are counted against events/pixels checked.

Companion machine-readable output is in [`docs/bench-report.json`](bench-report.json), with raw per-recording evidence in [`benchmarks/evidence/`](../benchmarks/evidence/).

## Regenerating

```sh
just benchmark-comparison "$HOME/Movies/Prophesee Capture" benchmarks/evidence docs/bench-report.json docs/bench-report.svg
```
