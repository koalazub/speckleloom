# Acquisition architecture

## Processes and ownership

`src/backend_paths.rs` selects the backend by the typed source. Camera uses the native `capture_native` executable. Replay and the explicitly labeled synthetic source use the native `capture_replay` executable; packaged paths resolve relative to the application. The application bundle contains no Python runtime or Python worker.

```text
GPUI application
  Supervisor: commands, binary pipe drains, snapshots, child exit
    Camera: capture_native cleanup owner
      capture_native acquisition process
        one camera owner
        native preview worker
        native MCAP recorder
        sampled live Rerun worker
      owned live Rerun viewer
    Replay or synthetic: capture_replay
      bounded source reader
      preview and optional derived Rerun work
      synthetic MCAP writer when requested
  NativeEventJobManager
    prophesee-events inspect, export or original-source viewing
  RerunPlaybackLink
    cursor/playback control connection to independent source viewer
```

The live viewer belongs to the capture cleanup owner. The original-source viewer opened from replay is independent of the capture session. Its playback link sends cursor commands, not event payloads. `src/native_event_job/lifecycle.rs` owns CLI cancellation, pipe draining and process-group cleanup while an import or export job runs.

The UI thread renders snapshots and submits commands. Device calls, file admission, replay scans, compression, process waiting and viewer operations run elsewhere. `src/process_supervisor.rs` publishes change notifications; `src/command_state.rs` reconciles pending UI actions against backend diagnostics. Enqueuing a command does not acknowledge that it took effect.

## Native stream

`crates/native-camera` owns the pinned driver connection and converts its batches into `native-stream-types`. A read returns `Wake`, `Batch` or `Finished`. A wake does not consume a queued batch or clear a terminal failure. Terminal state reaches consumers before driver destruction.

The EVK4 `Biases`, `Clock` and `RateLimiter` types are re-exported from the pinned driver. Only the PCAP protocol conversion and application validation remain local. The USB transport keeps the 32 KiB driver buffer required by the 200,000-record batch contract, uses the upstream transfer-queue depth, and scales the ring to an explicit 32 MiB transport budget. That budget is burst headroom, separate from the recorder's 32 MiB admission budget. It neither filters nor drops events; hot-pixel masking remains the sensor-side rate reduction.

`src/bin/capture_native.rs` coordinates acquisition, controls and independent consumers. Native batches retain integer sensor-clock microseconds, sensor coordinates, polarity and trigger edge/id tuples. Batch admission is bounded at 200,000 records. Shared `Arc<NativeBatch>` ownership avoids copying the same batch for each consumer, but decoding, display rasterization and file encoding still allocate.

Recording uses the ordered, byte-accounted recorder bridge and `crates/native-recording`. It reserves at most 32 MiB for admitted batch storage, bridge storage, configuration, compression and MCAP index/finalization storage. Index reservations persist after payloads drain. Exhaustion fails the recording visibly. This reservation does not bound total process RSS.

Preview and live Rerun each use replace-latest work. Replacing display work increments skipped-work counters and cannot discard a batch already admitted to primary recording. `crates/native-preview` renders the sensor-resolution raster when the explicit per-instance memory budget permits; the legacy wire constructor retains the 640-edge form. `src/native_rerun.rs` projects full-resolution activity and age images under a separate 128 MiB budget and keeps its own sampling and derived-file limits. Derived counts with missing temporal coverage remain incomplete.

`src/preview_texture.rs` retains the displayed texture and at most one retiring texture. Retirement waits for the renderer's ownership boundary. A paused preview keeps its current image while acquisition and recording continue.

Display cadence is a host capability, not a fixed constant. `src/display_capabilities.rs` queries the active AppKit display through the Swift bridge. On the current Apple M3 Pro Liquid Retina XDR this is a 3024 × 1964 backing-pixel panel at 120 Hz with a 2× scale factor. The launch path passes that refresh rate to the worker; configuration validation accepts up to 240 Hz for external displays. Sensor events remain 1280 × 720 because that is the EVK4's spatial resolution. The panel presents that raster at its backing resolution; the preview does not fabricate 3024 × 1964 sensor cells, and the 192 MiB preview budget rejects upsampled histogram allocations that cannot fit.

`src/native_display_policy.rs` adjusts only the preview accumulation window. Automatic mode uses up to nine observed preview batches, a median intra-batch rate, 20% hysteresis and at most four changes per 100 ms on both sensor and host clocks. Balanced permits 5–500 ms, Detail 5–250 ms and Context 10–1000 ms. Typed diagnostics identify the last applied window, policy, reason and available supporting statistics. The telemetry panel labels these as adjustment evidence; they are not the current full-stream rate. Manual mode uses the requested window. Sensor configuration and the primary recording remain independent of these display adjustments.

## Protocol and state

`protocol/capture.fbs` is the cross-language contract. Every pipe message is a size-prefixed FlatBuffers envelope with identifier `PCAP`, version 1 and a payload limit of 4 MiB. The four-byte prefix is additional. Generated Rust bindings live once in `capture-protocol`'s compiler output; `build_support/flatbuffers_codegen.rs` drives the pinned `flatc` from `tools/flatbuffers-codegen.conf`. `crates/capture-protocol` owns the shared Rust envelope, validation, common messages and outgoing packet encoders; the camera worker, replay worker, recording crate and app extension reuse that module instead of generating or duplicating framing. App-only replay-analysis payload decoding stays in `src/capture_protocol.rs` and `src/replay_analysis_wire.rs`.

Consumers validate envelope length, identifier, version, union type and payload-specific bounds before using data. Frames validate dimensions, pixel count and increasing sequence. Configuration and replay commands additionally validate session generation and request identity. The wire protocol has no CRC field; MCAP checksum validation belongs to the file readers.

Configuration distinguishes a requested value, an application shadow, a returned driver call and hardware readback. Unknown readback remains unavailable. Live sensor changes do not implicitly reopen a camera at recording start. Explicit reconnect requires an idle recording, creates a fresh generation, restarts preview time and disconnects the live Rerun stream.

Preview pause, recording start/stop, Rerun enable/disable and source shutdown are separate operations. UI controls use typed source and lifecycle state rather than parsing display labels. Transport failures and unsuccessful finalization remain visible even if a child subsequently exits.

## Primary and derived files

The primary MCAP is the analysis container and preserves `speckle-bin-v1` messages on `/events` and `/triggers`; the raw EVT3 evidence remains the authoritative acquisition record. `native_stream_types::mcap_contract` is the single definition of those topics, schema names, schema bytes and event record widths, consumed by recording, replay, derivation and clip export. Payload timestamps use sensor-clock microseconds; MCAP log timestamps use wall-clock time. `/dsp/rates`, optional `/dsp/frames`, RRD views and filtered clips are derived products. The native writer produces sparse 10 ms rate bins. Native capture registers `/dsp/frames` without producing frame messages.

`crates/native-recording/src/rates.rs` retains one pending occupied bin and writes at most 4,096 RTE1 rows per message, reusing the primary writer's reserved scratch buffer. Empty windows are counted as omitted without allocating or iterating over the gap. Falling trigger edges occupy a bin but do not increment its rising-edge rate. The last uint64 bin uses its actual truncated width. The final pending bin is written before completion metadata. Late derived input stops rate production and records seen, published, skipped and stranded counts while preserving the primary event and trigger stream. An output I/O failure still fails the recording. Rate state and the additional MCAP indexes are included in the existing 32 MiB reservation.

Recording-start configuration/capability attachments are bounded snapshots. Their availability, hashes and missing reasons travel with the record. Readers retain legacy records with explicitly unknown completion or provenance; they do not invent missing settings.

`native-stream-types::recording_context` defines operator context. Values distinguish unknown, not applicable and supplied data; quantities carry units. The supervisor owns the editable context and freezes it under the same mutex used to admit a recording start. The queued command contains the encoded snapshot. Pending admission also locks sensor changes, and unrelated or unfinalized diagnostics cannot release that lock. A completed recording retains its frozen context while the next draft is edited.

The separate `recording_context` MCAP metadata record is authoritative for operator declarations. Legacy bench fields mirror those declarations for older consumers. Camera biases and readback provenance still come from the actual configuration attachment. Declaring research intent or calibration does not qualify a trial. Missing context in an older recording remains missing.

Native MCAP finalization flushes the writer, writes completion, syncs and closes the file, and syncs its directory before clearing its incomplete marker. A recovery hard link protects marker removal. Either `<file>.incomplete` or `<file>.incomplete.recovery`, including a dangling symlink, vetoes successful read admission. A valid footer cannot override that veto.

Readers check both the supplied path and its resolved target for those markers, including at later source-identity checks. Clip export retains the supplied path through publication so an alias-local marker remains effective. Resolution errors fail explicitly. This covers the known paths; it does not discover arbitrary hard links elsewhere on the filesystem.

`src/replay_clip.rs` exports half-open intervals, including an exclusive endpoint of `2**64`. Original clips preserve event and trigger fields and provenance. Filtered clips identify their derivation. Counts and completion describe the clip, not the whole source. Export rechecks source identity and incomplete markers before publication and never overwrites a destination.

RRD writers explicitly finish their encoder and validate the bounded footer/checksum structure. Offline output uses private staging, file sync, no-overwrite publication and directory sync. Ambiguous publication retains recoverable incomplete state. RRD completion is independent of primary MCAP completion.

## Replay and inspection

`crates/native-replay/src/reader/` limits record reads and decompression. `crates/native-replay/src/source.rs` and `src/bin/capture_replay/` validate schemas, geometry, provenance, completion and chronological event/trigger merging. `crates/native-replay/src/index.rs` builds the bounded sensor-time index and retains a bounded decoded-chunk cache. `src/bin/capture_replay/` and `src/replay_worker_protocol.rs` own playback, seek requests, temporal-filter reset and derived display work. These modules share source identity and marker checks.

Indexed admission validates the data-section CRC before exposing readiness. A zero CRC is explicitly treated as absent. Valid unchunked or mixed layouts raise a typed unsupported-layout result after validation; ordinary replay uses the bounded sequential reader, while indexed analysis reports the unsupported layout. Corruption never selects a weaker fallback. Sensor-time searches use uint64 keys and handle the exclusive `2**64` endpoint without floating-point conversion.

Replay runs in the native `capture_replay` worker. It opens MCAP through `native-replay`, validates schemas, geometry, provenance and message indexes, and builds the sensor-time catalogue, exact 256-bin ON/OFF activity and bounded chunk reader in process. Filters, in/out selection, preview, clip export and the replay protocol are handled by that worker.

Native inspection and export live in `crates/prophesee-events`. They validate source records before treating coverage as complete, preserve exact payload fields, and expose sampled display limits separately from decoded counts. Sequential traversal remains the compatibility path for layouts without usable indexes.

Selected-interval observations cache at most 16,384 validated batch summaries from one source per process. Reuse checks file identity, batch position, kind, size and geometry. Every call still traverses the complete file, checks available CRCs and compares its SHA-256 before confirming integrity. A new importer process starts uncached. The cache does not provide indexed seeking or avoid source reads.

`src/recording_provenance.rs` calls the native `provenance::inspect` API on the background executor. The scanner admits only regular files, checks local cancellation, validates the complete recording and retains bounded metadata and configuration packets. The adapter decodes those packets through the application's configuration codecs. The inspector keeps absent context and legacy bench declarations distinct. Cancelling, replacing or closing an inspection cancels its scan; stale results cannot replace a newer inspection.

`crates/event-filters` defines non-destructive ordered filtering. Filter state resets on seek or source-generation change. Filtering affects derived output only. Original MCAP is opened read-only and remains immutable through replay, inspection and export.

## Shutdown and installation

Closing stops admission of new recording and native jobs before requesting cleanup. The supervisor drains diagnostics and waits for the child and pipes. The native cleanup owner has one four-second escalation budget shared by capture and its live viewer. Forced cleanup reports failure; reaping a process does not prove a finalized recording.

`tools/appkit-bridge` owns AppKit delegate coexistence in the Swift dynamic library `libPropheseeAppKitBridge.dylib`. Its `NSApplicationDelegate` proxy retains GPUI's existing delegate and forwards selectors the proxy does not implement. External normal Quit calls a Rust `@convention(c)` callback and returns `NSTerminateLater`; Rust starts the existing cleanup owners and waits off the UI thread for up to eight seconds. The completion reply is scheduled in the main thread's common and modal run-loop modes. At nine seconds the bridge wakes Rust, which replies cancel if the completion was lost, invalidates the cleanup generation so a late result cannot revive the quit, and reopens admission. Cleanup still active at the cleanup deadline cancels Quit; terminal failures remain in the supervisor/job snapshots and are emitted before termination. GPUI's shorter `on_app_quit` observer budget is not the cleanup budget. The application bundle carries the signed bridge in `Contents/Frameworks`; Rust links it through `@rpath` and contains no Objective-C runtime calls for termination.

`flake.nix` and `nix/application.nix` own the release application and installer. `just package` and `just install` forward to those outputs. The installer rejects replacement while an installed application or worker is running. It verifies the staged and installed identities and retains the declared Nix closure.

The flake supplies one nightly Rust toolchain through its locked `fenix` input. Both Rust build derivations use that toolchain through `makeRustPlatform`; the development shell and check formatter/Clippy paths use the same aggregate. Other packages come from the original nixpkgs input. Development builds use `opt-level = 2` with dependencies at `opt-level = 3`; release builds use thin LTO. Other compiler and linker flags remain at their existing defaults.

## Verification boundaries

`just test` exercises the source, protocol, native readers and writers, process lifecycle and packaged-tool contracts. `docs/software-acceptance.md` defines staged and installed execution, actual visible pixels, recording readback, replay, independent controls and signature checks. Synthetic throughput and software lifecycle evidence do not establish device delivery loss, camera-to-screen latency or physical-trial qualification.
