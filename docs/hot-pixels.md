# Hot pixels and the EVK4 64-slot pixel mask

This note measures one large bench recording, explains what the pinned camera driver does and does not provide, and defines the only acceptable use of the EVK4 digital pixel mask. It documents a measurement and the workflow implemented by the application's hot-pixel calibration action. It does not add a software hot-pixel filter, does not change the transport, and does not qualify a tactile trial.

The measured recording is a bench capture (`research_trial: False`), not a validated tactile trial. Its biases are recorded as `unknown`. The numbers below describe this file only.

## Summary

| Quantity | Value |
|---|---|
| Source | `capture-1791799795-001182000-14089-1.mcap` |
| File bytes | 8,160,806,051 |
| Chunk compression | none; all 4,832 chunks store uncompressed data |
| Event messages | 13,712 |
| Events, exact histogram total | 815,889,322 |
| Metadata `run_stats.events_total` | 815,889,322 (matches) |
| Sensor time span | 36.351655 s |
| Wall-clock log span | 45.633324 s |
| Mean rate over sensor span | 22,444,351 events/s |
| Median events per pixel | 45 |
| 100 × median threshold | 4,500 events (123.82 Hz over the sensor span) |
| Pixels above threshold | 12,107 of 921,600 (1.314%) |
| Events from those pixels | 218,920,849 (26.832%) |
| Events from the top 64 pixels | 161,007,225 (19.734%) |
| Largest single pixel | (1167, 601), 160,605,779 events (19.685%) |
| Pixels above 1,000 × median | 1, the same pixel |
| Estimated event reduction, top 64 masked | 161,007,225 events (19.734%) |
| Estimated file-size reduction, top 64 masked | 1,610,449,727 bytes (19.734%) |

The distribution is dominated by one isolated pixel. It alone produces 19.685% of the events, reaches 91.70% of the events in one mid-recording time bin, and is the only pixel above 1,000 × median. The other 12,106 threshold candidates produce 7.147% of events and sit almost entirely just above the 100 × median rule. They are spatially clustered in the central region, consistent with scene activity rather than independent defects.

A 64-slot mask can remove the dominant pixel with one slot. Filling the remaining 63 slots with the next-ranked pixels adds only 401,446 events, 0.049 percentage points of the file. That is not a reason to fill the mask. The 12,107 candidates exceed the 64 slots by 189 times, and even the 938 isolated candidates outside the central region exceed the capacity by 15 times.

## What the upstream driver provides

### No processing algorithms

The upstream library states: "By design, _Neuromorphic drivers_ provides no processing algorithms." It exposes device configuration, packets and status; it does not compute hot pixels, rank candidates, write a mask, or filter events. Any candidate list is application-side analysis over recorded or streamed events.

The production application pins the native Rust crate `neuromorphic-drivers = 0.17.0`. The pixel-mask field belongs to that producer contract; there is no second acquisition producer.

### The EVK4 pixel mask is a 64-slot hardware digital mask

The EVK4 `Configuration` contains `pixel_mask: [u64; 21]` in the pinned crate source `neuromorphic-drivers-0.17.0/src/devices/prophesee_evk4.rs:40-51`. Those 21 words encode exactly 64 slots:

- Each slot holds a 21-bit, one-based pixel code `x + y * 1280 + 1` in the configuration's code convention, before the updater's row decode.
- Code `0` means the slot is empty.
- Valid coordinates are `0 <= x < 1280` and `0 <= y < 720`.
- The upstream Python helper `PropheseeEvk4PixelMask.set(index, x, y)` asserts `0 <= index < 64`; `clear(index)` writes zero to the slot. It is not part of this application.
- The native updater decodes a non-zero code as `x = (code - 1) % 1280` and `y = 720 - 1 - (code - 1) / 1280` before writing the sensor `DigitalMask` register (`prophesee_evk4.rs:1327-1340`). The upstream helper's `pixels()` also flips the row for display.
- The native updater has an error path for a decoded slot outside the sensor (`prophesee_evk4.rs:1300-1343`). That guard is not a full slot or duplicate validator; the application must validate the selected coordinates before submission.

The vertical orientation between a recorded `(x, y)` and a slot code is therefore not a direct copy. Verify it with a known single-pixel mask and a before/after baseline before applying a 64-slot list. This note does not assume the recording row and the `DigitalMask` row are the same.

The mask is a sensor digital mask, not a software bitmap. Prophesee describes the masked pixel's events as cancelled by the sensor's internal digital circuit, so they are not output at all. The host never receives them and cannot recover them from a recording.

The 64 slots cover 0.00694% of the 921,600 pixels. This is a per-pixel facility: it cannot encode a rectangle, a row, a column or a cluster as one slot.

### AFK, STC and Trail are fixed off at open

The native EVK4 `Configuration` has no AFK, STC or Trail field, and the live updater has no setter for them. During open the driver writes fixed registers (`prophesee_evk4.rs:652-703`):

- Anti-flicker: `AfkPipelineControl { bypass: 1 }`.
- Spatio-temporal contrast filter: `StcParam { enable: 0, ... }`.
- Trail filter: `TrailParam { enable: 0 }`.
- Burst pipeline: `BurstPipelineControl { bypass: 1 }`.

These values are startup register writes, not user controls. The application cannot expose them as live camera attributes without a separate, explicit driver capability. The pinned crate also has no readback path proving the sensor accepted them.

### ERC is optional and is not enabled by default

`Configuration.rate_limiter` defaults to `None` (`prophesee_evk4.rs:150-160`). With `None`, open writes `ErcInDropRateControl { enable: 0 }` and `ErcControl { enable: 0 }` (`prophesee_evk4.rs:705-741`). When configured, the event-rate controller is a hardware limiter that randomly drops events above its threshold; the upstream README says so directly. It is therefore not a default for research capture. A rate-limited recording is not a complete record of sensor output. The native application exposes ERC only through the explicit apply-and-reconnect request, not as an always-on setting.

### `evk4_plot_hot_pixels` plots; it does not filter

The upstream example `python/examples/evk4_plot_hot_pixels.py` sweeps `diff_off` from 60 down to 46, counts events for one second at each setting, writes a log-scale spatial count map and a sorted per-pixel count curve, and prints the maximum rate. It never sets `pixel_mask`, never writes a mask, and never removes events from the stream. It is a diagnostic plot of how the pixel population changes with one bias. It is not a hot-pixel filter or a mask generator.

## The 64-slot limit and overflow

The 64-slot mask is a hard capacity limit, not a tuning parameter.

- 12,107 pixels exceed 100 × median in this recording. That is 189.2 times the 64 slots.
- 938 isolated candidates lie outside the central cluster. Even that conservative subset is 14.7 times the capacity.
- The largest 8-connected candidate cluster contains 4,863 pixels. A 64-slot mask cannot cover it. The separate x/y mask registers control rows and columns as a region-of-interest facility; using them to cover a line would affect every pixel on the line, including real signal. They are not a per-pixel substitute.
- When candidates exceed 64, selection is unavoidable. The selection must be explicit, ranked, reviewed and recorded. Silently taking the first 64 is not acceptable.
- A mask does not reduce an existing MCAP. It changes future acquisitions only. Masking during analysis cannot recover events already skipped by readout saturation.
- Masked events are absent from the primary record. There is no raw-event backup behind the hardware mask.

The overflow rule is therefore: rank candidates, apply at most 64, record the residual, and do not claim the recording is hot-pixel-free.

## Measurement method

The source file was opened read-only. No MCAP, protocol, manifest, flake, justfile or production source was modified.

Events are stored on `/events` as `speckle-bin-v1` `EVB1` payloads: a four-byte magic, a little-endian `u32` count, a little-endian `u64` sensor start time, then 10-byte records `(dt_us:u32, x:u16, y:u16, polarity:u8, pad:u8)`. The sensor timestamp of a record is `t_start_us + dt_us`.

Each event message was validated for magic, count-to-length consistency, zero pad, polarity in `{0, 1}`, coordinates inside 1280 × 720, and non-decreasing timestamps within and across messages. All 13,712 event messages passed. The exact per-pixel histogram was accumulated with vectorized `numpy.bincount` over flattened pixel indices. The histogram total equals the metadata `run_stats.events_total` exactly.

The hot-pixel rule is the Prophesee definition: a pixel whose event rate is more than 100 times the median pixel rate. Because every pixel shares the same recording duration, comparing counts is equivalent to comparing rates. The median was taken over all 921,600 pixels, including the 78 pixels with zero events. A pixel qualifies only when its count is strictly greater than 100 × median.

Structure was measured with both 4- and 8-neighbour connected components, per-row and per-column candidate counts and contiguous runs, and 32 × 32 candidate blocks. Temporal stability was measured by repeating the 100 × median rule in ten equal sensor-time bins.

The mask estimate uses the top 64 pixels by full-recording event count. The estimate assumes the mask is applied before the first event and held unchanged for the whole recording, that masked pixels would have produced their observed events, that no other pixel changes behavior, and that no events are revealed by relieving readout saturation. Under those assumptions the event-count reduction is exact. The byte estimate multiplies the removed event count by the observed file bytes per event, 10.002344. It is an estimate, not a measurement of a re-recorded file.

## Baseline recording

Metadata:

- `bench.capture_id`: `bench-1791799795014603000`
- `bench.started_at_utc`: `2026-10-12T10:09:55Z`
- `bench.source_kind`: `camera`
- `bench.sensor_width` × `bench.sensor_height`: 1280 × 720
- `bench.sensor_time_unit`: `microseconds`
- `bench.sensor_time_domain`: `sensor_clock`
- `bench.research_trial`: `False`
- `bench.calibration`, `skin_sample`, `loading_mode`, `drift_rate_setting`, `contact_force_setting`, `contact_timing_setting`, `contrast_threshold_setting`, `biases`: all `unknown`
- `run_stats.events_total`: 815,889,322
- `run_stats.triggers_total`: 0
- `run_stats.rate_window_us`: 10,000

Container:

| Property | Value |
|---|---|
| File bytes | 8,160,806,051 |
| Chunks | 4,832 |
| Chunk compression | empty string for every chunk (none) |
| Compressed chunk bytes | 8,159,755,204 |
| Uncompressed chunk bytes | 8,159,755,204 |
| Messages | 17,036 |
| `/events` messages | 13,712 |
| `/dsp/rates` messages | 3,324 |
| `/triggers`, `/dsp/frames` messages | 0 |
| Event payload bytes, including 16-byte batch headers | 8,159,112,612 |
| 10-byte event record bytes | 8,158,893,220 |
| Batch-header bytes | 219,392 |
| MCAP framing outside event payload | 1,693,439 |
| Attachments | `device.pcapmsg` 116 B, `completion.pcapmsg` 64 B |
| Metadata records | `bench`, `run_stats` |

There is no chunk compression. The file is effectively the raw 10-byte event stream plus batch and MCAP framing, which is why the size estimate is almost exactly proportional to the event count.

The current native writer requests zstd level 1 and its throughput test verifies zstd chunks. This particular recording either predates that writer path or came from a producer that did not enable compression. Re-measure a fresh native recording before attributing the whole file size to hot pixels. The hot-pixel estimate below assumes the observed uncompressed bytes per event and would shrink accordingly for a compressed recording.

Duration needs two numbers. The first sensor timestamp is 14.239330 s and the last is 50.590985 s, a sensor span of 36.351655 s. The wall-clock log range is 10:09:55.015179Z to 10:10:40.648503Z, a span of 45.633324 s. The 9.281669 s difference is not explained by this measurement. Per-pixel rates below use the sensor span. Counts and the 100 × median ratio do not depend on the denominator. Absolute Hz values would be lower if divided by the wall span; the mean over the wall span is 17,879,244 events/s, while the sensor-span figure is 22,444,351 events/s. Treat absolute rates as sensor-clock estimates, not host-time measurements.

Event polarity over the file: 317,853,652 ON and 498,035,670 OFF. The histogram does not separate polarity.

## Candidate distribution

| Rule | Pixels | Events | Share of all events |
|---|---:|---:|---:|
| > 100 × median | 12,107 | 218,920,849 | 26.832% |
| > 1,000 × median | 1 | 160,605,779 | 19.685% |
| > 10,000 × median | 1 | 160,605,779 | 19.685% |
| > 100 × median, excluding (1167, 601) | 12,106 | 58,315,070 | 7.147% |

The candidate rates are concentrated immediately above the threshold: minimum 123.82 Hz, median 130.26 Hz, 90th percentile 142.92 Hz, maximum 4,418,114.64 Hz. The threshold itself is 123.82 Hz because the median is only 45 events over the sensor span, or 1.238 Hz. This is a low-activity bench recording. A bright scene can push a region over the 100 × median rule without any defective pixel.

The dominant pixel is 3,569,017 times the median. Its eight neighbours contain only 14 to 19 events each, so it is isolated, not part of a local cluster.

### Top pixels

| Rank | x | y | Events | Rate (Hz) | × median | Share |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 1167 | 601 | 160,605,779 | 4,418,114.64 | 3,569,017 | 19.685% |
| 2 | 513 | 85 | 7,406 | 203.73 | 164.58 | 0.00091% |
| 3 | 491 | 161 | 7,148 | 196.63 | 158.84 | 0.00088% |
| 4 | 609 | 151 | 7,136 | 196.30 | 158.58 | 0.00087% |
| 5 | 635 | 173 | 6,826 | 187.78 | 151.69 | 0.00084% |
| 6 | 626 | 248 | 6,814 | 187.45 | 151.42 | 0.00084% |
| 7 | 509 | 111 | 6,785 | 186.65 | 150.78 | 0.00083% |
| 8 | 628 | 198 | 6,721 | 184.89 | 149.36 | 0.00082% |
| 9 | 557 | 295 | 6,680 | 183.76 | 148.44 | 0.00082% |
| 10 | 541 | 125 | 6,647 | 182.85 | 147.71 | 0.00081% |
| 64 | 594 | 128 | 6,060 | 166.70 | 134.67 | 0.00074% |

Ranks 2 through 64 differ from the dominant pixel by four orders of magnitude. They form a narrow band just above the threshold, not a second population of severe defects.

### Top-N concentration

| Pixels | Events | Share of all events |
|---:|---:|---:|
| 1 | 160,605,779 | 19.685% |
| 8 | 160,654,615 | 19.691% |
| 16 | 160,707,285 | 19.697% |
| 32 | 160,809,948 | 19.710% |
| 64 | 161,007,225 | 19.734% |
| 128 | 161,386,955 | 19.780% |
| 256 | 162,120,522 | 19.870% |
| 512 | 163,533,044 | 20.044% |
| 1,024 | 166,261,879 | 20.378% |
| 2,048 | 171,521,085 | 21.023% |
| 4,096 | 181,649,356 | 22.264% |
| 8,192 | 201,048,730 | 24.642% |
| 12,107 (all candidates) | 218,920,849 | 26.832% |

The top 64 pixels add only 401,446 events beyond the dominant pixel. That is 0.049 percentage points of the file and 0.249% of the events removed by a 64-slot mask.

## Spatial structure

| Metric | 4-neighbour | 8-neighbour |
|---|---:|---:|
| Candidate pixels | 12,107 | 12,107 |
| Isolated candidates | 3,251 (26.85%) | 1,648 (13.61%) |
| Connected components | 4,886 | 2,633 |
| Singleton components | 3,251 | 1,648 |
| Components with at least 2 pixels | 1,635 | 985 |
| Components with at least 3 pixels | 930 | 564 |
| Largest component pixels | 228 | 4,863 |
| Largest component events | 1,109,313 | 23,611,922 |
| Largest component bounding box | x 593–620, y 125–157 | x 505–629, y 99–251 |

The largest 8-connected component contains 40.17% of the candidates but only 10.79% of the candidate events. It is a dense area around x 505–629, y 99–251, not a line. The busiest 32 × 32 block contains 533 candidates out of 1,024 pixels (52.05%) at x 576, y 160; adjacent blocks around x 512–608, y 128–224 are similarly dense. This is consistent with an illuminated region or speckle field, not with independently failing pixels.

No line or row/column pattern is present:

- Candidates occur on 331 distinct rows and 289 distinct columns.
- The busiest row, y = 155, has 93 candidates, 0.768% of all candidates, with a longest contiguous run of 9.
- The busiest column, x = 586, has 104 candidates, 0.859% of all candidates, with a longest contiguous run of 5.
- No row or column holds even 1% of the candidates. Contiguous runs are short.

The population is therefore mixed:

- One isolated catastrophic pixel at (1167, 601).
- A dense, threshold-marginal central cluster consistent with scene activity.
- 938 isolated candidates outside an expanded central window of x 500–670, y 90–300; 1,762 candidates in total lie outside that window.

The 938 isolated outside candidates still exceed the 64 slots by 14.7 times. Their top 64 account for 160,948,958 events, but 160,605,779 of those are the dominant pixel; the other 63 add 343,179 events, or 0.042% of the file.

## Temporal structure

Ten equal sensor-time bins, each 3.6351655 s:

| Bin | Sensor window (s) | Events | Dominant pixel events | Dominant share | Candidate pixels | Candidate share of events |
|---:|---|---:|---:|---:|---:|---:|
| 0 | 14.239–17.874 | 56,897,731 | 25,798,575 | 45.34% | 12 | 45.35% |
| 1 | 17.874–21.510 | 25,349,117 | 1,981,104 | 7.82% | 1 | 7.82% |
| 2 | 21.510–25.145 | 78,708,187 | 490,869 | 0.62% | 1 | 0.62% |
| 3 | 25.145–28.780 | 69,375,163 | 11,007,743 | 15.87% | 1 | 15.87% |
| 4 | 28.780–32.415 | 33,307,328 | 26,391,027 | 79.23% | 2 | 79.24% |
| 5 | 32.415–36.050 | 33,198,605 | 29,075,878 | 87.58% | 9 | 87.59% |
| 6 | 36.050–39.685 | 33,159,543 | 29,927,945 | 90.25% | 6 | 90.26% |
| 7 | 39.685–43.321 | 33,143,597 | 30,393,148 | 91.70% | 135 | 91.76% |
| 8 | 43.321–46.956 | 190,487,022 | 5,539,489 | 2.91% | 148,688 | 78.74% |
| 9 | 46.956–50.591 | 262,263,029 | 1 | 0.0001% | 230,109 | 97.43% |

Two phases are visible. In bins 4 through 7 the dominant pixel takes 79% to 92% of all events, which is consistent with the readout saturation and skipped events described by Prophesee. In bins 8 and 9 the pixel stops dominating: 5.5 million events in bin 8 and one event in bin 9, while the scene produces 452,750,051 events, 55.49% of the file. Bin 8 and bin 9 have 148,688 and 230,109 threshold candidates because the per-bin median falls to 6 and 2 events, making the 100 × median threshold 600 and 200 events.

No pixel is a candidate in all ten bins. The dominant pixel is a candidate in nine bins and falls to one event in the last bin. Candidate sets are not stable under a moving median. A single full-file median mixes the hot-pixel phase with the scene phase and is not sufficient evidence for a mask decision. The workflow below therefore requires a bounded, controlled baseline and persistence across windows, not one full-file histogram.

## Estimated effect of applying 64 slots

This estimate is illustrative. It selects the top 64 pixels by full-recording event count; it is not a recommended automatic mask. It assumes the mask is fixed for the whole recording and that the scene and readout behave identically.

| Estimate component | Value |
|---|---:|
| Mask slots | 64 |
| Removed events | 161,007,225 |
| Event reduction | 19.734% |
| Remaining events | 654,882,097 |
| Observed bytes per event | 10.002344 |
| Estimated bytes removed | 1,610,449,727 |
| Estimated remaining file bytes | 6,550,356,324 |
| Estimated file reduction | 19.734% |

Of the removed events, 160,605,779 come from one pixel. The other 63 slots remove 401,446 events. Masking only (1167, 601) would achieve 99.75% of the estimated benefit.

The event-count reduction is exact only under the stated assumption that masked pixels would otherwise have produced exactly their observed events. It is not a prediction for a new recording. In this file the dominant pixel suppresses the scene for much of the capture; removing it may allow previously skipped events to reach the host. A re-recorded file could therefore lose fewer than 19.734% of its events, or even contain more events than before if suppressed scene events reappear. The byte estimate is approximate for the same reason, although the absence of chunk compression makes the byte-per-event factor stable.

The estimate does not apply backwards. An existing MCAP cannot be shrunk by applying a sensor mask.

## Calibration workflow

### 1. Bounded idle baseline

Measure candidates while the camera is open and recording is idle. Preview may run; preview must not require recording or create a file.

Hold the biases, clock, trigger mode, illumination, optics and camera temperature fixed. Prefer a dark or covered aperture for the defect baseline so scene activity does not dominate the candidate list. If the application requires an illuminated baseline, record it separately and label it as scene-dependent.

Use a bounded window defined before measurement: a fixed duration or a fixed event budget, long enough to give a stable median. The candidate rule needs a meaningful median. A zero or very low median makes the 100 × threshold degenerate; bin 9 above, with a median of 2 events and a threshold of 200, flags 230,109 pixels. Treat that as invalid for mask selection, not as 230,109 defects.

Repeat the baseline at least twice under the same conditions. Require persistence across the repeats. A pixel that appears in one window only is not a mask candidate.

### 2. Candidate ranking

Rank candidates by excess events above the threshold and by multiple of the median, not by a single raw count. Exclude the following from automatic selection:

- Candidates that fail the repeat/persistence check.
- Candidates inside a dense scene cluster unless a dark baseline confirms them.
- Candidates whose neighbours are similarly active, unless the cluster is a confirmed defect.
- Candidates whose count is dominated by one short burst.

Keep the evidence for every candidate: coordinates, counts per baseline window, rate, multiple of median, neighbour counts, and the reason it was accepted or rejected. Rank the accepted set and cap it at 64. If more than 64 remain, record the residual and do not claim the mask removed all hot pixels.

### 3. Manual apply only while recording is idle

Applying a mask is an acquisition change, not an analysis operation.

- Require the recording state to be idle and confirmed. Do not apply while a recording is starting, active or stopping.
- Require an explicit operator confirmation of the slot list.
- Validate every slot: `0 <= index < 64`, `0 <= x < 1280`, `0 <= y < 720`, no duplicates, zero for unused slots.
- Verify the coordinate convention with one known pixel before applying the full list. The native updater flips the row when decoding a slot code (`y = 720 - 1 - row`), so a recorded `(x, y)` cannot be assumed to map directly to a slot value. Confirm that the selected pixel goes quiet in the post-application baseline.
- Apply the complete 64-slot vector in one configuration update. Do not apply partial or incremental masks.
- Keep preview running. Preview must not create a file merely because a mask was applied.
- Do not change the mask again until the recording has stopped, flushed, finalized, synced and closed.

The native path already exposes the pixel-mask field. The application must still gate the update on recording-idle and must not treat `DriverCallReturned` as proof that the sensor applied the mask. Verify with a post-application baseline.

### 4. Provenance in MCAP

Every recording must carry the mask state that was active for that recording, including the empty mask. Without it, masked and unmasked files cannot be compared and the absence of a mask cannot be inferred.

Record at least:

- Mask state: `empty` or the ordered slot list of `{index, x, y, code}` and the coordinate convention used.
- Mask verification: the single-pixel orientation result and the post-application baseline where each slot's pixel went quiet.
- Selection rule and threshold: median events, 100 × median threshold, baseline duration, event count.
- Candidate counts: total candidates, accepted slots, residual candidates.
- Baseline evidence: per-slot counts/rates, persistence across windows, illumination condition.
- Configuration: biases, clock, trigger mode, ERC state, and any ROI.
- Device identity: model and serial, if available.
- Versions: application and native driver.
- Operator confirmation and UTC application time.

The current `bench` and `run_stats` metadata records in this file have no pixel-mask field. Their absence means the mask state is unknown, not that the mask was empty. Adding this recording metadata is a recording-format change and is outside this note; until it exists, the mask state must not be claimed from the file.

### 5. Before/after measurement

After applying a mask, repeat the bounded baseline under the same conditions and compare:

- Total event rate and file bytes per second.
- Each masked pixel's rate. A working hardware mask should drive it to zero.
- Neighbour and region rates. Check that the mask did not disturb other pixels.
- Remaining candidate count and residual event share.
- Signs of readout saturation or dropped packets, if the acquisition path exposes them.

Store the before and after measurements as separate evidence. Do not overwrite the primary trial MCAP. If the total event count does not fall by the estimated amount, treat that as evidence of readout saturation relief or a changed scene, not as a failed estimate to hide.

## Policy: no software filtering, no mid-recording changes

The primary MCAP is the research analysis record; the raw EVT3 evidence remains the authoritative acquisition record. Do not add a hot-pixel filter that silently drops events in the recorder, the Rust supervisor, the replay path or the Rerun data plane. Software filtering after acquisition cannot restore events that the sensor never transmitted, and it hides the readout-saturation behavior that a hardware mask is meant to fix.

If an analysis needs to ignore selected pixels, derive a separate view or derived recording, label the excluded coordinates and keep the complete primary MCAP unchanged. A derived view is not a substitute for the full event record.

Do not change the mask between recording start and recording stop. A mid-recording change makes pixel sensitivity time-varying and unrecorded in the event stream. If a mask change is required:

1. Stop recording.
2. Flush, finalize, sync and close the MCAP.
3. Confirm the recording is idle.
4. Apply the new mask.
5. Start a new recording with new provenance.

## Limits of this measurement

- One bench file, `research_trial: False`, biases `unknown`, no dark reference and no device serial in the metadata. The candidate population is not a device-qualified defect list.
- The 100 × median rule is a definition, not a classifier. It flags scene activity when the median is low. The central cluster and the 230,109 candidates in bin 9 demonstrate that.
- The single dominant pixel is a clear outlier, but its cause (stuck, oscillating, optically saturated or otherwise) is unknown. The measurement does not diagnose the mechanism.
- The sensor-time span is 36.351655 s but the wall-clock span is 45.633324 s. Absolute rates depend on the chosen denominator; relative comparisons and the 100 × rule do not.
- The mask estimate assumes the top 64 full-file pixels, fixed mask, unchanged scene and no saturation relief. It is not a before/after experiment.
- No post-mask recording exists. The hardware mask's actual effect on this camera, including slot orientation and persistence, is unverified here.
- No mask metadata exists in the file, so the mask state of this recording is unknown.

## Reproduction

The per-pixel histogram, temporal bins and spatial summary were produced by analysis scripts that lived outside this repository in a temporary workspace. Those scripts were removed with the Python toolchain and are not part of the project. The recorded evidence and run results are carried by the owning Bead; the source MCAP was read-only throughout.

The measurement run reported 815,889,322 events and 12,107 candidates. Source SHA-256: `670b9dcc26c3fd4c5025cb6c9f240bf2f2d9c17a7347ade818a707cf9e27ce04`.

The reproducible in-repo path is the application's bounded Hot-pixel check, which runs a native baseline against the live camera, reports candidates and applies a 64-slot sensor mask. It does not recompute this file-wide histogram.

## References

- Neuromorphic drivers README, including "provides no processing algorithms", rate-limiter behavior and the hot-pixel example description: https://github.com/neuromorphicsystems/neuromorphic-drivers
- EVK4 driver source, pinned `neuromorphic-drivers 0.17.0`: `neuromorphic-drivers-0.17.0/src/devices/prophesee_evk4.rs:40-51` (configuration), `:652-703` (AFK/STC/Trail), `:705-771` (ERC), `:1145-1345` (update path), `:1300-1343` (pixel-mask decode and error path).
- Pixel-mask helper: `neuromorphic_drivers/mask.py`, class `PropheseeEvk4PixelMask`; upstream https://github.com/neuromorphicsystems/neuromorphic-drivers/blob/main/python/python/neuromorphic_drivers/mask.py
- Hot-pixel example: https://github.com/neuromorphicsystems/neuromorphic-drivers/blob/main/python/examples/evk4_plot_hot_pixels.py
- Prophesee support, "How to mask the effect of crazy/hot pixel", hot-pixel definition, cluster definition, digital event mask and readout saturation: https://support.prophesee.ai/portal/en/kb/articles/how-to-mask-the-effect-of-crazy-hot-pixel
- Application attribute catalog, `PixelMask` packing and 64 slots: `docs/camera-attributes.md`
