use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::Write,
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, mpsc::SyncSender},
    thread::{self, JoinHandle},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use flatbuffers::FlatBufferBuilder;
use mcap::records::{MessageHeader, Metadata};
use mcap::{Attachment, Compression, WriteOptions, Writer as McapWriter};
use native_stream_types::{
    MAX_NATIVE_BATCH_EVENTS, MAX_NATIVE_RECORDING_BYTES, NativeBatch, NativeEvent, NativeTrigger,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

mod wire {
    include!(concat!(env!("OUT_DIR"), "/capture_generated.rs"));
    pub use capture::wire::*;
}

pub use native_stream_types::{
    NativeDeviceInfo, NativeRecordingConfiguration, NativeRecordingReceipt,
};

pub const NATIVE_WRITER_MEMORY_RESERVE_BYTES: usize = 8 * 1024 * 1024;
pub const SOURCE_KIND_METADATA_KEY: &str = "source_kind";

const MAX_METADATA_FIELDS: usize = 32;
const MAX_METADATA_TEXT_BYTES: usize = 4096;
const MAX_METADATA_TOTAL_BYTES: usize = 256 * 1024;
const BUILTIN_METADATA_RESERVE_BYTES: usize = 4096;
const MAX_ATTACHMENT_COUNT: usize = 8;
const MAX_ATTACHMENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOTAL_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;
const BUILTIN_ATTACHMENT_RESERVE_BYTES: usize = 16 * 1024;
const MAX_TEXT_BYTES: usize = 1024;
const EVENT_RECORD_BYTES: usize = 10;
const EVENT_HEADER_BYTES: usize = 16;
const MAX_EVENT_PAYLOAD_BYTES: usize =
    EVENT_HEADER_BYTES + MAX_NATIVE_BATCH_EVENTS * EVENT_RECORD_BYTES;
const CHUNK_SIZE_BYTES: u64 = 1024 * 1024;
const MIN_ADMITTED_BATCH_BYTES: usize =
    size_of::<NativeBatch>() + 2 * size_of::<usize>() + size_of::<NativeEvent>();
const FORMAT_EVENT_SCHEMA: &[u8] = b"EVB1:dt_us:u32,x:u16,y:u16,polarity:u8,pad:u8;t_start_us:u64";
const FORMAT_TRIGGER_SCHEMA: &[u8] = b"TRG1:t_us:u64,id:u8,rising:u8";
const FORMAT_RATE_SCHEMA: &[u8] =
    b"RTE1:center_us:u64,total_hz:f32,on_hz:f32,off_hz:f32,trig_rising_hz:f32";
const FORMAT_FRAME_SCHEMA: &[u8] = b"FRM1:frame_center_us:u64,width:u16,height:u16,rgb8";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeRecordingPhase {
    Starting,
    Recording,
    Flushing,
    Completed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeRecordingStats {
    pub phase: NativeRecordingPhase,
    pub queue_bytes: usize,
    pub queue_batches: usize,
    pub queue_capacity_bytes: usize,
    pub queue_storage_bytes: usize,
    pub queue_high_water_bytes: usize,
    pub queue_high_water_batches: usize,
    pub configuration_bytes: usize,
    pub writer_reserve_bytes: usize,
    pub retained_bytes: usize,
    pub retained_limit_bytes: usize,
    pub events_written: u64,
    pub triggers_written: u64,
    pub bytes_written: u64,
    pub error: Option<String>,
}

struct SharedState {
    pending: VecDeque<Arc<NativeBatch>>,
    phase: NativeRecordingPhase,
    queue_bytes: usize,
    queue_batches: usize,
    queue_capacity_bytes: usize,
    queue_storage_bytes: usize,
    queue_high_water_bytes: usize,
    queue_high_water_batches: usize,
    configuration_bytes: usize,
    events_written: u64,
    triggers_written: u64,
    events_on_written: u64,
    events_off_written: u64,
    rising_triggers_written: u64,
    bytes_written: u64,
    error: Option<String>,
    finish_requested: bool,
}

impl SharedState {
    fn admit_batch(&mut self, batch: Arc<NativeBatch>) -> Result<(), String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        if self.phase != NativeRecordingPhase::Recording || self.finish_requested {
            return Err(format!(
                "recording is not accepting batches: {:?}",
                self.phase
            ));
        }
        if batch.events.is_empty() && batch.triggers.is_empty() {
            return Ok(());
        }
        let batch_bytes = batch_retained_bytes(&batch);
        if batch_bytes > self.queue_capacity_bytes.saturating_sub(self.queue_bytes) {
            let error = format!(
                "native MCAP recording overflow: batch needs {batch_bytes} bytes with {} of {} queue bytes retained",
                self.queue_bytes, self.queue_capacity_bytes
            );
            self.error = Some(error.clone());
            self.phase = NativeRecordingPhase::Failed;
            return Err(error);
        }
        self.queue_bytes += batch_bytes;
        self.queue_batches += 1;
        self.queue_high_water_bytes = self.queue_high_water_bytes.max(self.queue_bytes);
        self.queue_high_water_batches = self.queue_high_water_batches.max(self.queue_batches);
        self.pending.push_back(batch);
        Ok(())
    }

    fn snapshot(&self) -> NativeRecordingStats {
        NativeRecordingStats {
            phase: self.phase,
            queue_bytes: self.queue_bytes,
            queue_batches: self.queue_batches,
            queue_capacity_bytes: self.queue_capacity_bytes,
            queue_storage_bytes: self.queue_storage_bytes,
            queue_high_water_bytes: self.queue_high_water_bytes,
            queue_high_water_batches: self.queue_high_water_batches,
            configuration_bytes: self.configuration_bytes,
            writer_reserve_bytes: NATIVE_WRITER_MEMORY_RESERVE_BYTES,
            retained_bytes: self
                .queue_bytes
                .saturating_add(self.queue_storage_bytes)
                .saturating_add(self.configuration_bytes)
                .saturating_add(NATIVE_WRITER_MEMORY_RESERVE_BYTES),
            retained_limit_bytes: MAX_NATIVE_RECORDING_BYTES,
            events_written: self.events_written,
            triggers_written: self.triggers_written,
            bytes_written: self.bytes_written,
            error: self.error.clone(),
        }
    }
}

struct SharedRecording {
    state: Mutex<SharedState>,
    changed: Condvar,
}

#[derive(Debug)]
pub struct NativeRecordingFinalization {
    pub stats: NativeRecordingStats,
    pub result: Result<NativeRecordingReceipt, String>,
}

pub struct NativeRecorder {
    worker: Option<JoinHandle<Result<NativeRecordingReceipt, String>>>,
    shared: Arc<SharedRecording>,
}

impl NativeRecorder {
    pub fn start(
        path: &Path,
        device: &NativeDeviceInfo,
        configuration: Option<&NativeRecordingConfiguration>,
    ) -> Result<Self, String> {
        validate_device(device)?;
        let source = source_from_configuration(configuration)?;
        validate_configuration(configuration)?;
        let empty_configuration = NativeRecordingConfiguration::default();
        let requested_configuration = configuration.unwrap_or(&empty_configuration);
        let input_configuration_bytes =
            configuration_retained_bytes(device, requested_configuration, path);
        if input_configuration_bytes
            .saturating_add(NATIVE_WRITER_MEMORY_RESERVE_BYTES)
            .saturating_add(MIN_ADMITTED_BATCH_BYTES)
            > MAX_NATIVE_RECORDING_BYTES
        {
            return Err("recording metadata and writer reserve exceed the 32 MiB budget".into());
        }
        let owned_device = device.clone();
        let owned_configuration = requested_configuration.clone();
        let owned_path = path.to_path_buf();
        let configuration_bytes =
            configuration_retained_bytes(&owned_device, &owned_configuration, &owned_path);
        let queue_capacity_bytes = MAX_NATIVE_RECORDING_BYTES
            .checked_sub(NATIVE_WRITER_MEMORY_RESERVE_BYTES)
            .and_then(|value| value.checked_sub(configuration_bytes))
            .ok_or_else(|| "recording configuration exceeds the 32 MiB budget".to_string())?;
        if queue_capacity_bytes < MIN_ADMITTED_BATCH_BYTES {
            return Err("recording configuration leaves no room for a native batch".into());
        }
        let pending = VecDeque::with_capacity(queue_capacity_bytes / MIN_ADMITTED_BATCH_BYTES);
        let queue_storage_bytes = pending.capacity() * size_of::<Arc<NativeBatch>>();
        let queue_capacity_bytes = queue_capacity_bytes
            .checked_sub(queue_storage_bytes)
            .filter(|capacity| *capacity >= MIN_ADMITTED_BATCH_BYTES)
            .ok_or_else(|| {
                "recording queue storage leaves no room for a native batch".to_string()
            })?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
        let stats_file = file.try_clone().map_err(|error| {
            format!("cannot inspect {} while recording: {error}", path.display())
        })?;
        let shared = Arc::new(SharedRecording {
            state: Mutex::new(SharedState {
                pending,
                phase: NativeRecordingPhase::Starting,
                queue_bytes: 0,
                queue_batches: 0,
                queue_capacity_bytes,
                queue_storage_bytes,
                queue_high_water_bytes: 0,
                queue_high_water_batches: 0,
                configuration_bytes,
                events_written: 0,
                triggers_written: 0,
                events_on_written: 0,
                events_off_written: 0,
                rising_triggers_written: 0,
                bytes_written: 0,
                error: None,
                finish_requested: false,
            }),
            changed: Condvar::new(),
        });
        let (ready_sender, ready_receiver) = std::sync::mpsc::sync_channel(1);
        let worker_shared = Arc::clone(&shared);
        let worker = match thread::Builder::new()
            .name("native-mcap-writer".into())
            .spawn(move || {
                worker_entry(
                    file,
                    stats_file,
                    worker_shared,
                    owned_path,
                    owned_device,
                    owned_configuration,
                    source,
                    ready_sender,
                )
            }) {
            Ok(worker) => worker,
            Err(error) => {
                let _ = fs::remove_file(path);
                return Err(format!("cannot start native MCAP writer: {error}"));
            }
        };
        match ready_receiver.recv() {
            Ok(Ok(())) => Ok(Self {
                worker: Some(worker),
                shared,
            }),
            Ok(Err(error)) => {
                let _ = worker.join();
                let cleanup = fs::remove_file(path);
                match cleanup {
                    Ok(()) => Err(error),
                    Err(cleanup_error) if cleanup_error.kind() == std::io::ErrorKind::NotFound => {
                        Err(error)
                    }
                    Err(cleanup_error) => Err(format!(
                        "{error}; cannot remove failed recording {}: {cleanup_error}",
                        path.display()
                    )),
                }
            }
            Err(_) => {
                let worker_error = worker
                    .join()
                    .err()
                    .map(|_| "native MCAP writer panicked during startup".to_string())
                    .unwrap_or_else(|| "native MCAP writer stopped during startup".to_string());
                let _ = fs::remove_file(path);
                Err(worker_error)
            }
        }
    }

    pub fn submit(&mut self, batch: Arc<NativeBatch>) -> Result<(), String> {
        let result = lock_shared(&self.shared).admit_batch(batch);
        self.shared.changed.notify_one();
        result
    }

    pub fn stats(&self) -> NativeRecordingStats {
        lock_shared(&self.shared).snapshot()
    }

    pub fn mark_incomplete(&mut self, reason: String) {
        set_failure(&self.shared, reason);
    }

    pub fn finish(self) -> Result<NativeRecordingReceipt, String> {
        self.finalize().result
    }

    pub fn finalize(mut self) -> NativeRecordingFinalization {
        {
            let mut state = lock_shared(&self.shared);
            state.finish_requested = true;
            if state.error.is_none() {
                state.phase = NativeRecordingPhase::Flushing;
            }
        }
        self.shared.changed.notify_one();
        let worker_result = match self.worker.take() {
            Some(worker) => match worker.join() {
                Ok(result) => result,
                Err(_) => Err("native MCAP writer thread panicked".to_string()),
            },
            None => Err("native MCAP writer handle is missing".to_string()),
        };
        if let Err(error) = &worker_result {
            set_failure(&self.shared, error.clone());
        }
        let state = lock_shared(&self.shared);
        let result = match &state.error {
            Some(error) => Err(error.clone()),
            None => worker_result,
        };
        NativeRecordingFinalization {
            stats: state.snapshot(),
            result,
        }
    }
}

impl Drop for NativeRecorder {
    fn drop(&mut self) {
        if self.worker.is_none() {
            return;
        }
        set_failure(
            &self.shared,
            "native MCAP recorder dropped without explicit finalization".into(),
        );
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone, Copy)]
enum RecordingSource {
    Camera,
    Synthetic,
}

struct ChannelIds {
    events: u16,
    triggers: u16,
}

fn worker_entry(
    file: File,
    stats_file: File,
    shared: Arc<SharedRecording>,
    path: PathBuf,
    device: NativeDeviceInfo,
    configuration: NativeRecordingConfiguration,
    source: RecordingSource,
    ready: SyncSender<Result<(), String>>,
) -> Result<NativeRecordingReceipt, String> {
    let panic_ready = ready.clone();
    let panic_shared = Arc::clone(&shared);
    match catch_unwind(AssertUnwindSafe(|| {
        writer_thread(
            file,
            stats_file,
            shared,
            path,
            device,
            configuration,
            source,
            ready,
        )
    })) {
        Ok(Ok(receipt)) => Ok(receipt),
        Ok(Err(error)) => {
            let error = set_failure(&panic_shared, error);
            let _ = panic_ready.send(Err(error.clone()));
            Err(error)
        }
        Err(payload) => {
            let panic = panic_message(payload.as_ref());
            let error = set_failure(
                &panic_shared,
                format!("native MCAP writer panicked: {panic}"),
            );
            let _ = panic_ready.send(Err(error.clone()));
            Err(error)
        }
    }
}

fn writer_thread(
    file: File,
    stats_file: File,
    shared: Arc<SharedRecording>,
    path: PathBuf,
    device: NativeDeviceInfo,
    configuration: NativeRecordingConfiguration,
    source: RecordingSource,
    ready: SyncSender<Result<(), String>>,
) -> Result<NativeRecordingReceipt, String> {
    let started = Instant::now();
    let started_at_ns = wallclock_ns()?;
    let started_at_utc = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|error| format!("cannot format recording start time: {error}"))?;
    let mut writer = match McapWriter::with_options(file, writer_options()) {
        Ok(writer) => writer,
        Err(error) => {
            let message = format!("cannot initialize MCAP writer: {error}");
            set_failure(&shared, message.clone());
            let _ = ready.send(Err(message.clone()));
            return Err(message);
        }
    };
    let setup = write_initial_records(
        &mut writer,
        &device,
        &configuration,
        source,
        started_at_ns,
        &started_at_utc,
    );
    let channels = match setup {
        Ok(channels) => channels,
        Err(error) => {
            let message = format!("cannot initialize native MCAP recording: {error}");
            set_failure(&shared, message.clone());
            let _ = writer.into_inner();
            let _ = ready.send(Err(message.clone()));
            return Err(message);
        }
    };
    if let Err(error) = update_bytes_written(&shared, &stats_file) {
        let message = format!("cannot inspect native MCAP output: {error}");
        set_failure(&shared, message.clone());
        let _ = writer.into_inner();
        let _ = ready.send(Err(message.clone()));
        return Err(message);
    }
    lock_shared(&shared).phase = NativeRecordingPhase::Recording;
    if ready.send(Ok(())).is_err() {
        let message = "native MCAP start acknowledgement was abandoned".to_string();
        set_failure(&shared, message.clone());
        let _ = writer.into_inner();
        return Err(message);
    }

    let mut scratch = Vec::with_capacity(MAX_EVENT_PAYLOAD_BYTES);
    let mut sequence = 0u32;
    let mut last_event_timestamp = None;
    let mut last_trigger_timestamp = None;
    let mut worker_data_error = None;
    while let Some(batch) = next_batch(&shared) {
        let retained_bytes = batch_retained_bytes(&batch);
        let validation = validate_batch(
            &batch,
            &device,
            last_event_timestamp,
            last_trigger_timestamp,
        );
        if let Err(error) = validation {
            drop(batch);
            release_batch(&shared, retained_bytes);
            worker_data_error = Some(error);
            break;
        }
        let result = write_batch(
            &mut writer,
            &channels,
            &batch,
            &mut scratch,
            &mut sequence,
            &shared,
        );
        if result.is_ok() {
            if let Some(event) = batch.events.last() {
                last_event_timestamp = Some(event.t_us);
            }
            if let Some(trigger) = batch.triggers.last() {
                last_trigger_timestamp = Some(trigger.t_us);
            }
        }
        drop(batch);
        release_batch(&shared, retained_bytes);
        if let Err(error) = result {
            let message = set_failure(
                &shared,
                format!("native MCAP message write failed: {error}"),
            );
            discard_queued_batches(&shared);
            let mut file = writer.into_inner();
            let _ = file.flush();
            let _ = file.sync_all();
            let _ = update_bytes_written(&shared, &stats_file);
            drop(file);
            drop(stats_file);
            return Err(message);
        }
        if let Err(error) = update_bytes_written(&shared, &stats_file) {
            let message = set_failure(
                &shared,
                format!("cannot inspect native MCAP output: {error}"),
            );
            discard_queued_batches(&shared);
            let mut file = writer.into_inner();
            let _ = file.flush();
            let _ = file.sync_all();
            drop(file);
            drop(stats_file);
            return Err(message);
        }
    }
    if let Some(error) = worker_data_error {
        set_failure(&shared, error);
        discard_queued_batches(&shared);
    }
    let requested_finish = lock_shared(&shared).finish_requested;
    if !requested_finish {
        set_failure(
            &shared,
            "native MCAP channel closed without an explicit finish request".into(),
        );
    }
    let output_error = lock_shared(&shared).error.clone();
    if let Err(error) = write_final_records(
        &mut writer,
        &shared,
        started,
        device.width,
        device.height,
        output_error.as_deref(),
    ) {
        let message = set_failure(
            &shared,
            format!("cannot finalize native MCAP records: {error}"),
        );
        let mut file = writer.into_inner();
        let _ = file.flush();
        let _ = file.sync_all();
        let _ = update_bytes_written(&shared, &stats_file);
        drop(file);
        drop(stats_file);
        return Err(message);
    }
    if let Err(error) = writer.finish() {
        let message = set_failure(&shared, format!("cannot finalize MCAP summary: {error}"));
        let mut file = writer.into_inner();
        let _ = file.flush();
        let _ = file.sync_all();
        let _ = update_bytes_written(&shared, &stats_file);
        drop(file);
        drop(stats_file);
        return Err(message);
    }
    let mut file = writer.into_inner();
    if let Err(error) = file.flush() {
        let message = set_failure(&shared, format!("cannot flush native MCAP output: {error}"));
        let _ = file.sync_all();
        let _ = update_bytes_written(&shared, &stats_file);
        drop(file);
        drop(stats_file);
        return Err(message);
    }
    if let Err(error) = file.sync_all() {
        let message = set_failure(&shared, format!("cannot sync native MCAP output: {error}"));
        let _ = update_bytes_written(&shared, &stats_file);
        drop(file);
        drop(stats_file);
        return Err(message);
    }
    let bytes_written = match file.metadata() {
        Ok(metadata) => metadata.len(),
        Err(error) => {
            let message = set_failure(&shared, format!("cannot read finalized MCAP size: {error}"));
            drop(file);
            drop(stats_file);
            return Err(message);
        }
    };
    let receipt = {
        let mut state = lock_shared(&shared);
        state.bytes_written = bytes_written;
        NativeRecordingReceipt {
            events_written: state.events_written,
            triggers_written: state.triggers_written,
            bytes_written,
        }
    };
    drop(file);
    drop(stats_file);
    let parent = output_parent(&path);
    let directory = match File::open(parent) {
        Ok(directory) => directory,
        Err(error) => {
            let message = set_failure(
                &shared,
                format!(
                    "cannot open recording directory {}: {error}",
                    parent.display()
                ),
            );
            return Err(message);
        }
    };
    if let Err(error) = directory.sync_all() {
        let message = set_failure(
            &shared,
            format!(
                "cannot sync recording directory {}: {error}",
                parent.display()
            ),
        );
        return Err(message);
    }
    {
        let mut state = lock_shared(&shared);
        if state.error.is_none() {
            state.phase = NativeRecordingPhase::Completed;
        } else {
            state.phase = NativeRecordingPhase::Failed;
        }
    }
    Ok(receipt)
}

fn writer_options() -> WriteOptions {
    WriteOptions::new()
        .profile("")
        .library("Prophesee Capture")
        .compression(Some(Compression::Zstd))
        .chunk_size(Some(CHUNK_SIZE_BYTES))
        .compression_level(1)
        .compression_threads(0)
        .use_chunks(true)
        .emit_summary_records(true)
        .emit_summary_offsets(true)
        .emit_statistics(true)
        .emit_message_indexes(false)
        .emit_chunk_indexes(false)
        .emit_attachment_indexes(true)
        .emit_metadata_indexes(true)
        .repeat_channels(true)
        .repeat_schemas(true)
        .calculate_chunk_crcs(true)
        .calculate_data_section_crc(true)
        .calculate_summary_section_crc(true)
        .calculate_attachment_crcs(true)
}

fn write_initial_records(
    writer: &mut McapWriter<File>,
    device: &NativeDeviceInfo,
    configuration: &NativeRecordingConfiguration,
    source: RecordingSource,
    started_at_ns: u64,
    started_at_utc: &str,
) -> Result<ChannelIds, String> {
    let channels = [
        ("/events", "speckle.events.v1", FORMAT_EVENT_SCHEMA),
        ("/triggers", "speckle.triggers.v1", FORMAT_TRIGGER_SCHEMA),
        ("/dsp/rates", "speckle.rates.v1", FORMAT_RATE_SCHEMA),
        ("/dsp/frames", "speckle.frames.v1", FORMAT_FRAME_SCHEMA),
    ];
    let mut events = None;
    let mut triggers = None;
    for (topic, schema_name, schema_data) in channels {
        let schema_id = writer
            .add_schema(schema_name, "speckle-bin-v1", schema_data)
            .map_err(|error| error.to_string())?;
        let channel_id = writer
            .add_channel(schema_id, topic, "speckle-bin-v1", &BTreeMap::new())
            .map_err(|error| error.to_string())?;
        match topic {
            "/events" => events = Some(channel_id),
            "/triggers" => triggers = Some(channel_id),
            _ => {}
        }
    }
    let bench = bench_metadata(device, source, started_at_ns, started_at_utc);
    writer
        .write_metadata(&Metadata {
            name: "bench".into(),
            metadata: bench,
        })
        .map_err(|error| error.to_string())?;
    writer
        .write_metadata(&Metadata {
            name: "recording_configuration".into(),
            metadata: configuration
                .metadata
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        })
        .map_err(|error| error.to_string())?;
    let ready = encode_session_ready(device, source);
    writer
        .attach(&Attachment {
            log_time: started_at_ns,
            create_time: started_at_ns,
            name: "device.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(ready),
        })
        .map_err(|error| error.to_string())?;
    for (name, media_type, payload) in &configuration.attachments {
        writer
            .attach(&Attachment {
                log_time: started_at_ns,
                create_time: started_at_ns,
                name: name.clone(),
                media_type: media_type.clone(),
                data: Cow::Borrowed(payload.as_slice()),
            })
            .map_err(|error| error.to_string())?;
    }
    Ok(ChannelIds {
        events: events.ok_or_else(|| "native /events channel was not registered".to_string())?,
        triggers: triggers
            .ok_or_else(|| "native /triggers channel was not registered".to_string())?,
    })
}

fn validate_batch(
    batch: &NativeBatch,
    device: &NativeDeviceInfo,
    previous_event: Option<u64>,
    previous_trigger: Option<u64>,
) -> Result<(), String> {
    let mut last_event = previous_event;
    for event in &batch.events {
        if u32::from(event.x) >= device.width || u32::from(event.y) >= device.height {
            return Err(format!(
                "event coordinate ({}, {}) exceeds device geometry {}x{}",
                event.x, event.y, device.width, device.height
            ));
        }
        if last_event.is_some_and(|timestamp| event.t_us < timestamp) {
            return Err("event timestamps regress within or across native batches".into());
        }
        last_event = Some(event.t_us);
    }
    let mut last_trigger = previous_trigger;
    for trigger in &batch.triggers {
        if last_trigger.is_some_and(|timestamp| trigger.t_us < timestamp) {
            return Err("trigger timestamps regress within or across native batches".into());
        }
        last_trigger = Some(trigger.t_us);
    }
    Ok(())
}

fn write_batch(
    writer: &mut McapWriter<File>,
    channels: &ChannelIds,
    batch: &NativeBatch,
    scratch: &mut Vec<u8>,
    sequence: &mut u32,
    shared: &Arc<SharedRecording>,
) -> Result<(), String> {
    write_events(
        writer,
        channels.events,
        &batch.events,
        scratch,
        sequence,
        shared,
    )?;
    write_triggers(
        writer,
        channels.triggers,
        &batch.triggers,
        scratch,
        sequence,
        shared,
    )
}

fn write_events(
    writer: &mut McapWriter<File>,
    channel_id: u16,
    events: &[NativeEvent],
    scratch: &mut Vec<u8>,
    sequence: &mut u32,
    shared: &Arc<SharedRecording>,
) -> Result<(), String> {
    let mut start = 0;
    while start < events.len() {
        let base_timestamp = events[start].t_us;
        let max_end = start
            .saturating_add(MAX_NATIVE_BATCH_EVENTS)
            .min(events.len());
        let mut end = start + 1;
        while end < max_end
            && events[end].t_us.saturating_sub(base_timestamp) <= u64::from(u32::MAX)
        {
            end += 1;
        }
        let count = u32::try_from(end - start)
            .map_err(|error| format!("event fragment count is invalid: {error}"))?;
        scratch.clear();
        scratch.extend_from_slice(b"EVB1");
        scratch.extend_from_slice(&count.to_le_bytes());
        scratch.extend_from_slice(&base_timestamp.to_le_bytes());
        let mut on_count = 0u64;
        for event in &events[start..end] {
            let delta = event
                .t_us
                .checked_sub(base_timestamp)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| "event timestamp delta exceeds EVB1 uint32".to_string())?;
            scratch.extend_from_slice(&delta.to_le_bytes());
            scratch.extend_from_slice(&event.x.to_le_bytes());
            scratch.extend_from_slice(&event.y.to_le_bytes());
            scratch.push(u8::from(event.on));
            scratch.push(0);
            on_count += u64::from(event.on);
        }
        write_message(writer, channel_id, scratch, sequence)?;
        let event_count = u64::from(count);
        let mut state = lock_shared(shared);
        state.events_written = state
            .events_written
            .checked_add(event_count)
            .ok_or_else(|| "written event count exceeds uint64".to_string())?;
        state.events_on_written = state
            .events_on_written
            .checked_add(on_count)
            .ok_or_else(|| "written positive event count exceeds uint64".to_string())?;
        state.events_off_written = state
            .events_off_written
            .checked_add(event_count - on_count)
            .ok_or_else(|| "written negative event count exceeds uint64".to_string())?;
        start = end;
    }
    Ok(())
}

fn write_triggers(
    writer: &mut McapWriter<File>,
    channel_id: u16,
    triggers: &[NativeTrigger],
    scratch: &mut Vec<u8>,
    sequence: &mut u32,
    shared: &Arc<SharedRecording>,
) -> Result<(), String> {
    let mut start = 0;
    while start < triggers.len() {
        let end = start
            .saturating_add(MAX_NATIVE_BATCH_EVENTS)
            .min(triggers.len());
        let count = u32::try_from(end - start)
            .map_err(|error| format!("trigger fragment count is invalid: {error}"))?;
        scratch.clear();
        scratch.extend_from_slice(b"TRG1");
        scratch.extend_from_slice(&count.to_le_bytes());
        let mut rising_count = 0u64;
        for trigger in &triggers[start..end] {
            scratch.extend_from_slice(&trigger.t_us.to_le_bytes());
            scratch.push(trigger.id);
            scratch.push(u8::from(trigger.rising));
            rising_count += u64::from(trigger.rising);
        }
        write_message(writer, channel_id, scratch, sequence)?;
        let mut state = lock_shared(shared);
        state.triggers_written = state
            .triggers_written
            .checked_add(u64::from(count))
            .ok_or_else(|| "written trigger count exceeds uint64".to_string())?;
        state.rising_triggers_written = state
            .rising_triggers_written
            .checked_add(rising_count)
            .ok_or_else(|| "written rising trigger count exceeds uint64".to_string())?;
        start = end;
    }
    Ok(())
}

fn write_message(
    writer: &mut McapWriter<File>,
    channel_id: u16,
    data: &[u8],
    sequence: &mut u32,
) -> Result<(), String> {
    let next_sequence = sequence
        .checked_add(1)
        .ok_or_else(|| "MCAP message sequence exceeds uint32".to_string())?;
    let log_time = wallclock_ns()?;
    writer
        .write_to_known_channel(
            &MessageHeader {
                channel_id,
                sequence: *sequence,
                log_time,
                publish_time: log_time,
            },
            data,
        )
        .map_err(|error| error.to_string())?;
    *sequence = next_sequence;
    Ok(())
}

fn write_final_records(
    writer: &mut McapWriter<File>,
    shared: &Arc<SharedRecording>,
    started: Instant,
    sensor_width: u32,
    sensor_height: u32,
    completion_error: Option<&str>,
) -> Result<(), String> {
    let stats = run_statistics(shared, sensor_width, sensor_height);
    writer
        .write_metadata(&Metadata {
            name: "run_stats".into(),
            metadata: stats,
        })
        .map_err(|error| error.to_string())?;
    let completed_at = wallclock_ns()?;
    writer
        .attach(&Attachment {
            log_time: completed_at,
            create_time: completed_at,
            name: "completion.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(encode_session_finished(
                lock_shared(shared).events_written,
                started.elapsed().as_secs_f64(),
                completion_error,
            )),
        })
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn run_statistics(
    shared: &Arc<SharedRecording>,
    sensor_width: u32,
    sensor_height: u32,
) -> BTreeMap<String, String> {
    let state = lock_shared(shared);
    let events_total = state.events_written;
    let triggers_total = state.triggers_written;
    let mut metadata = BTreeMap::new();
    metadata.insert("events_total".into(), events_total.to_string());
    metadata.insert("triggers_total".into(), triggers_total.to_string());
    metadata.insert("sensor_width".into(), sensor_width.to_string());
    metadata.insert("sensor_height".into(), sensor_height.to_string());
    metadata.insert("rate_window_us".into(), "10000".into());
    metadata.insert("empty_rate_windows_omitted".into(), "0".into());
    metadata.insert(
        "derived_rate_error".into(),
        "not_computed_by_native_recorder".into(),
    );
    metadata.insert(
        "derived_rate_skipped_events".into(),
        events_total.to_string(),
    );
    metadata.insert(
        "derived_rate_skipped_on_events".into(),
        state.events_on_written.to_string(),
    );
    metadata.insert(
        "derived_rate_skipped_off_events".into(),
        state.events_off_written.to_string(),
    );
    metadata.insert(
        "derived_rate_skipped_rising_triggers".into(),
        state.rising_triggers_written.to_string(),
    );
    metadata.insert("derived_rate_stranded_events".into(), "0".into());
    metadata.insert("derived_rate_stranded_on_events".into(), "0".into());
    metadata.insert("derived_rate_stranded_off_events".into(), "0".into());
    metadata.insert("derived_rate_stranded_rising_triggers".into(), "0".into());
    metadata.insert("derived_rate_seen_events".into(), "0".into());
    metadata.insert("derived_rate_seen_on_events".into(), "0".into());
    metadata.insert("derived_rate_seen_off_events".into(), "0".into());
    metadata.insert("derived_rate_seen_rising_triggers".into(), "0".into());
    metadata.insert("derived_rate_published_events".into(), "0".into());
    metadata.insert("derived_rate_published_on_events".into(), "0".into());
    metadata.insert("derived_rate_published_off_events".into(), "0".into());
    metadata.insert("derived_rate_published_rising_triggers".into(), "0".into());
    metadata
}

fn bench_metadata(
    device: &NativeDeviceInfo,
    source: RecordingSource,
    started_at_ns: u64,
    started_at_utc: &str,
) -> BTreeMap<String, String> {
    let source_kind = match source {
        RecordingSource::Camera => "camera",
        RecordingSource::Synthetic => "synthetic",
    };
    let mut metadata = BTreeMap::new();
    metadata.insert("schema_version".into(), "1".into());
    metadata.insert("capture_id".into(), format!("bench-{started_at_ns}"));
    metadata.insert("started_at_utc".into(), started_at_utc.into());
    metadata.insert("source_kind".into(), source_kind.into());
    metadata.insert("sensor_width".into(), device.width.to_string());
    metadata.insert("sensor_height".into(), device.height.to_string());
    metadata.insert("sensor_time_unit".into(), "microseconds".into());
    metadata.insert("sensor_time_domain".into(), "sensor_clock".into());
    metadata.insert("research_trial".into(), "false".into());
    metadata.insert("calibration".into(), "unknown".into());
    metadata.insert("skin_sample".into(), "unknown".into());
    metadata.insert("loading_mode".into(), "unknown".into());
    metadata.insert("drift_rate_setting".into(), "unknown".into());
    metadata.insert("contact_force_setting".into(), "unknown".into());
    metadata.insert("contact_timing_setting".into(), "unknown".into());
    metadata.insert("contrast_threshold_setting".into(), "unknown".into());
    metadata.insert("biases".into(), "unknown".into());
    metadata
}

fn encode_session_ready(device: &NativeDeviceInfo, source: RecordingSource) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let name = builder.create_string(&device.name);
    let serial = builder.create_string(&device.serial);
    let device = wire::Device::create(
        &mut builder,
        &wire::DeviceArgs {
            name: Some(name),
            serial: Some(serial),
            width: device.width,
            height: device.height,
            error: None,
        },
    );
    let source = match source {
        RecordingSource::Camera => wire::Source::Camera,
        RecordingSource::Synthetic => wire::Source::Synthetic,
    };
    let ready = wire::SessionReady::create(
        &mut builder,
        &wire::SessionReadyArgs {
            source,
            device: Some(device),
            sensor_clock_us: 0,
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::SessionReady,
            payload: Some(ready.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn encode_session_finished(
    total_events: u64,
    elapsed_seconds: f64,
    error: Option<&str>,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let error = error.map(|message| builder.create_string(&bounded_text(message, MAX_TEXT_BYTES)));
    let finished = wire::SessionFinished::create(
        &mut builder,
        &wire::SessionFinishedArgs {
            total_events,
            elapsed_seconds,
            error,
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::SessionFinished,
            payload: Some(finished.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn validate_device(device: &NativeDeviceInfo) -> Result<(), String> {
    if device.name.is_empty() {
        return Err("device name cannot be empty".into());
    }
    if device.name.len() > MAX_TEXT_BYTES || device.serial.len() > MAX_TEXT_BYTES {
        return Err("device identity exceeds the 1024-byte FlatBuffers text limit".into());
    }
    if device.width == 0
        || device.height == 0
        || device.width > u32::from(u16::MAX)
        || device.height > u32::from(u16::MAX)
    {
        return Err("device geometry must fit the speckle-bin-v1 uint16 range".into());
    }
    Ok(())
}

fn validate_configuration(
    configuration: Option<&NativeRecordingConfiguration>,
) -> Result<(), String> {
    let Some(configuration) = configuration else {
        return Ok(());
    };
    if configuration.metadata.len() > MAX_METADATA_FIELDS {
        return Err("recording configuration has too many metadata fields".into());
    }
    if configuration.attachments.len() + 2 > MAX_ATTACHMENT_COUNT {
        return Err("recording configuration has too many attachments".into());
    }
    let mut metadata_bytes = 0usize;
    for (index, (key, value)) in configuration.metadata.iter().enumerate() {
        if key.is_empty() {
            return Err("recording configuration metadata keys cannot be empty".into());
        }
        if key.len() > MAX_METADATA_TEXT_BYTES || value.len() > MAX_METADATA_TEXT_BYTES {
            return Err("recording configuration metadata text exceeds 4096 bytes".into());
        }
        if configuration.metadata[..index]
            .iter()
            .any(|(previous, _)| previous == key)
        {
            return Err(format!("duplicate recording configuration key {key:?}"));
        }
        metadata_bytes = metadata_bytes
            .saturating_add(key.len())
            .saturating_add(value.len());
    }
    if metadata_bytes.saturating_add(BUILTIN_METADATA_RESERVE_BYTES) > MAX_METADATA_TOTAL_BYTES {
        return Err("recording metadata exceeds the Python reader's 256 KiB limit".into());
    }
    let mut attachment_bytes = 0usize;
    for (index, (name, media_type, payload)) in configuration.attachments.iter().enumerate() {
        if name.is_empty()
            || name.len() > MAX_TEXT_BYTES
            || media_type.len() > MAX_TEXT_BYTES
            || name == "device.pcapmsg"
            || name == "completion.pcapmsg"
        {
            return Err("recording attachment name or media type is invalid".into());
        }
        if configuration.attachments[..index]
            .iter()
            .any(|(previous, _, _)| previous == name)
        {
            return Err(format!("duplicate recording attachment {name:?}"));
        }
        if payload.len() > MAX_ATTACHMENT_BYTES {
            return Err(format!("recording attachment {name:?} exceeds 4 MiB"));
        }
        attachment_bytes = attachment_bytes.saturating_add(payload.len());
    }
    if attachment_bytes.saturating_add(BUILTIN_ATTACHMENT_RESERVE_BYTES)
        > MAX_TOTAL_ATTACHMENT_BYTES
    {
        return Err("recording attachments exceed the Python reader's 8 MiB limit".into());
    }
    Ok(())
}

fn source_from_configuration(
    configuration: Option<&NativeRecordingConfiguration>,
) -> Result<RecordingSource, String> {
    let source_kind = configuration
        .and_then(|configuration| {
            configuration
                .metadata
                .iter()
                .find(|(key, _)| key == SOURCE_KIND_METADATA_KEY)
                .map(|(_, value)| value.as_str())
        })
        .unwrap_or("camera");
    match source_kind {
        "camera" => Ok(RecordingSource::Camera),
        "synthetic" => Ok(RecordingSource::Synthetic),
        _ => Err(format!(
            "{SOURCE_KIND_METADATA_KEY} must be either camera or synthetic"
        )),
    }
}

fn configuration_retained_bytes(
    device: &NativeDeviceInfo,
    configuration: &NativeRecordingConfiguration,
    path: &Path,
) -> usize {
    let mut bytes = size_of::<NativeDeviceInfo>()
        .saturating_add(device.name.capacity())
        .saturating_add(device.serial.capacity())
        .saturating_add(size_of::<NativeRecordingConfiguration>())
        .saturating_add(
            configuration
                .attachments
                .capacity()
                .saturating_mul(size_of::<(String, String, Vec<u8>)>()),
        )
        .saturating_add(
            configuration
                .metadata
                .capacity()
                .saturating_mul(size_of::<(String, String)>()),
        )
        .saturating_add(path.as_os_str().len())
        .saturating_add(8192);
    for (name, media_type, payload) in &configuration.attachments {
        bytes = bytes
            .saturating_add(name.capacity())
            .saturating_add(media_type.capacity())
            .saturating_add(payload.capacity());
    }
    for (key, value) in &configuration.metadata {
        bytes = bytes
            .saturating_add(key.capacity())
            .saturating_add(value.capacity());
    }
    bytes
}

fn batch_retained_bytes(batch: &NativeBatch) -> usize {
    batch
        .retained_bytes()
        .saturating_add(2 * size_of::<usize>())
}

fn update_bytes_written(shared: &Arc<SharedRecording>, file: &File) -> Result<(), String> {
    let bytes = file.metadata().map_err(|error| error.to_string())?.len();
    lock_shared(shared).bytes_written = bytes;
    Ok(())
}

fn release_batch(shared: &Arc<SharedRecording>, retained_bytes: usize) {
    let mut state = lock_shared(shared);
    state.queue_bytes = state.queue_bytes.saturating_sub(retained_bytes);
    state.queue_batches = state.queue_batches.saturating_sub(1);
}

fn next_batch(shared: &Arc<SharedRecording>) -> Option<Arc<NativeBatch>> {
    let mut state = lock_shared(shared);
    loop {
        if let Some(batch) = state.pending.pop_front() {
            return Some(batch);
        }
        if state.finish_requested || state.error.is_some() {
            return None;
        }
        state = shared
            .changed
            .wait(state)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
}

fn discard_queued_batches(shared: &Arc<SharedRecording>) {
    let mut state = lock_shared(shared);
    while let Some(batch) = state.pending.pop_front() {
        state.queue_bytes = state
            .queue_bytes
            .saturating_sub(batch_retained_bytes(&batch));
        state.queue_batches = state.queue_batches.saturating_sub(1);
    }
}

fn set_failure(shared: &Arc<SharedRecording>, error: String) -> String {
    let mut state = lock_shared(shared);
    if state.error.is_none() {
        state.error = Some(error);
    }
    state.phase = NativeRecordingPhase::Failed;
    shared.changed.notify_all();
    state
        .error
        .clone()
        .unwrap_or_else(|| "native recorder failed".into())
}

fn lock_shared(shared: &Arc<SharedRecording>) -> MutexGuard<'_, SharedState> {
    shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn wallclock_ns() -> Result<u64, String> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("system clock predates Unix epoch: {error}"))?;
    u64::try_from(elapsed.as_nanos()).map_err(|error| format!("wall clock exceeds uint64: {error}"))
}

fn output_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn bounded_text(value: &str, limit: usize) -> String {
    if value.len() <= limit {
        return value.to_string();
    }
    let mut end = limit;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else {
        "unknown panic payload".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

    struct RecordingFixture(PathBuf);

    impl RecordingFixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "native-recorder-byte-queue-{}-{}-{}",
                std::process::id(),
                wallclock_ns().unwrap(),
                NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn start(&self) -> NativeRecorder {
            NativeRecorder::start(
                &self.0.join("synthetic-burst.mcap"),
                &NativeDeviceInfo {
                    name: "synthetic-byte-queue-fixture".into(),
                    serial: "native-recorder-regression".into(),
                    width: 640,
                    height: 480,
                },
                Some(&NativeRecordingConfiguration {
                    attachments: Vec::new(),
                    metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
                }),
            )
            .unwrap()
        }
    }

    impl Drop for RecordingFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn event(index: u64) -> NativeEvent {
        NativeEvent {
            t_us: 1_000_000 + index * 2,
            x: (index % 640) as u16,
            y: (index / 640 % 480) as u16,
            on: index % 2 == 0,
        }
    }

    fn burst_batch(start: u64, count: usize, trigger_id: u8) -> Arc<NativeBatch> {
        let end = start + count as u64;
        let trigger = NativeTrigger {
            t_us: event(end - 1).t_us + 1,
            id: trigger_id,
            rising: trigger_id % 2 == 0,
        };
        Arc::new(NativeBatch {
            events: (start..end).map(event).collect(),
            triggers: vec![trigger],
            sensor_clock_us: trigger.t_us,
            received_at: Instant::now(),
            health: None,
        })
    }

    fn assert_readback(path: &Path, expected_events: u64, expected_triggers: &[NativeTrigger]) {
        let data = fs::read(path).unwrap();
        mcap::read::Summary::read(&data)
            .unwrap()
            .expect("real MCAP summary");
        let mut event_count = 0;
        let mut trigger_count = 0;
        for message in mcap::MessageStream::new(&data).unwrap() {
            let message = message.expect("MCAP chunk CRC and message validation");
            let payload = message.data.as_ref();
            match message.channel.topic.as_str() {
                "/events" => {
                    assert_eq!(&payload[..4], b"EVB1");
                    let count = u32::from_le_bytes(payload[4..8].try_into().unwrap()) as usize;
                    let base = u64::from_le_bytes(payload[8..16].try_into().unwrap());
                    assert_eq!(payload.len(), 16 + count * 10);
                    for record in payload[16..].chunks_exact(10) {
                        let actual = NativeEvent {
                            t_us: base
                                + u64::from(u32::from_le_bytes(record[..4].try_into().unwrap())),
                            x: u16::from_le_bytes(record[4..6].try_into().unwrap()),
                            y: u16::from_le_bytes(record[6..8].try_into().unwrap()),
                            on: record[8] == 1,
                        };
                        assert_eq!(record[9], 0);
                        assert_eq!(actual, event(event_count));
                        event_count += 1;
                    }
                }
                "/triggers" => {
                    assert_eq!(&payload[..4], b"TRG1");
                    let count = u32::from_le_bytes(payload[4..8].try_into().unwrap()) as usize;
                    assert_eq!(payload.len(), 8 + count * 10);
                    for record in payload[8..].chunks_exact(10) {
                        let actual = NativeTrigger {
                            t_us: u64::from_le_bytes(record[..8].try_into().unwrap()),
                            id: record[8],
                            rising: record[9] == 1,
                        };
                        assert_eq!(actual, expected_triggers[trigger_count]);
                        trigger_count += 1;
                    }
                }
                other => panic!("unexpected native recording channel {other}"),
            }
        }
        assert_eq!(event_count, expected_events);
        assert_eq!(trigger_count, expected_triggers.len());
    }

    #[test]
    fn directory_sync_failure_preserves_final_file_bytes_and_written_counts() {
        let fixture = RecordingFixture::new();
        let original_directory = fixture.0.join("active");
        let relocated_directory = fixture.0.join("relocated");
        fs::create_dir(&original_directory).unwrap();
        let path = original_directory.join("synthetic.mcap");
        let mut recorder = NativeRecorder::start(
            &path,
            &NativeDeviceInfo {
                name: "synthetic-directory-sync-fixture".into(),
                serial: "directory-sync-regression".into(),
                width: 640,
                height: 480,
            },
            Some(&NativeRecordingConfiguration {
                attachments: Vec::new(),
                metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
            }),
        )
        .unwrap();
        let batch = burst_batch(0, 1000, 5);
        let triggers = batch.triggers.clone();
        recorder.submit(batch).unwrap();
        fs::rename(&original_directory, &relocated_directory).unwrap();

        let finalization = recorder.finalize();
        let failure = finalization.result.unwrap_err();
        assert!(failure.contains("cannot open recording directory"));
        let relocated_path = relocated_directory.join("synthetic.mcap");
        let actual_bytes = fs::metadata(&relocated_path).unwrap().len();
        assert!(actual_bytes > 0);
        assert_eq!(finalization.stats.phase, NativeRecordingPhase::Failed);
        assert_eq!(finalization.stats.bytes_written, actual_bytes);
        assert_eq!(finalization.stats.events_written, 1000);
        assert_eq!(finalization.stats.triggers_written, 1);
        assert_eq!(finalization.stats.queue_bytes, 0);
        assert_eq!(finalization.stats.error.as_deref(), Some(failure.as_str()));
        assert_readback(&relocated_path, 1000, &triggers);
    }

    #[test]
    fn byte_bounded_queue_accepts_a_256_batch_burst_and_writes_every_field() {
        let fixture = RecordingFixture::new();
        let recorder = fixture.start();
        let shared = Arc::clone(&recorder.shared);
        let mut state = lock_shared(&shared);
        let mut triggers = Vec::new();
        let capacity = state.pending.capacity();
        for index in 0..256 {
            let batch = burst_batch(index, 1, (index % 128) as u8);
            triggers.push(batch.triggers[0]);
            state.admit_batch(batch).unwrap();
        }
        let peak = state.snapshot();
        assert_eq!(peak.queue_high_water_batches, 256);
        assert_eq!(state.pending.capacity(), capacity);
        assert!(peak.retained_bytes <= peak.retained_limit_bytes);
        drop(state);
        let receipt = recorder.finish().unwrap();
        assert_eq!(receipt.events_written, 256);
        assert_eq!(receipt.triggers_written, 256);
        assert_eq!(lock_shared(&shared).queue_bytes, 0);
        assert_readback(&fixture.0.join("synthetic-burst.mcap"), 256, &triggers);
        println!(
            "NATIVE_TINY_BURST batches=256 high_water_bytes={} retained_bytes={} limit_bytes={} output_bytes={}",
            peak.queue_high_water_bytes,
            peak.retained_bytes,
            peak.retained_limit_bytes,
            receipt.bytes_written
        );
    }

    #[test]
    fn mixed_tiny_and_large_batches_round_trip_a_million_events_with_bounded_memory() {
        let fixture = RecordingFixture::new();
        let mut recorder = fixture.start();
        let shared = Arc::clone(&recorder.shared);
        let started = Instant::now();
        let mut event_count = 0;
        let mut triggers = Vec::new();
        for (index, count) in std::iter::repeat_n(1, 256)
            .chain(std::iter::repeat_n(MAX_NATIVE_BATCH_EVENTS, 5))
            .enumerate()
        {
            let batch = burst_batch(event_count, count, (index % 128) as u8);
            triggers.push(batch.triggers[0]);
            event_count += count as u64;
            recorder.submit(batch).unwrap();
            let state = recorder.stats();
            assert!(state.retained_bytes <= state.retained_limit_bytes);
        }
        let admission_ms = started.elapsed().as_secs_f64() * 1000.0;
        let receipt = recorder.finish().unwrap();
        let elapsed = started.elapsed();
        let stats = lock_shared(&shared).snapshot();
        assert_eq!(receipt.events_written, event_count);
        assert_eq!(receipt.triggers_written, triggers.len() as u64);
        assert_eq!(stats.phase, NativeRecordingPhase::Completed);
        assert_eq!(stats.queue_bytes, 0);
        assert!(stats.error.is_none());
        assert_readback(
            &fixture.0.join("synthetic-burst.mcap"),
            event_count,
            &triggers,
        );
        println!(
            "NATIVE_MIXED_BURST events={event_count} triggers={} admission_ms={admission_ms:.3} finalize_elapsed_ms={:.3} events_per_second={:.0} high_water_bytes={} high_water_batches={} queue_storage_bytes={} output_bytes={}",
            triggers.len(),
            elapsed.as_secs_f64() * 1000.0,
            event_count as f64 / elapsed.as_secs_f64(),
            stats.queue_high_water_bytes,
            stats.queue_high_water_batches,
            stats.queue_storage_bytes,
            receipt.bytes_written
        );
    }

    #[test]
    fn exhausted_byte_budget_is_sticky_drains_admitted_data_and_never_completes_successfully() {
        let fixture = RecordingFixture::new();
        let recorder = fixture.start();
        let shared = Arc::clone(&recorder.shared);
        let mut state = lock_shared(&shared);
        let capacity = state.pending.capacity();
        let mut event_count = 0;
        let mut triggers = Vec::new();
        let failure = loop {
            let batch = burst_batch(event_count, 4096, (triggers.len() % 128) as u8);
            let trigger = batch.triggers[0];
            match state.admit_batch(batch) {
                Ok(()) => {
                    event_count += 4096;
                    triggers.push(trigger);
                }
                Err(error) => break error,
            }
        };
        assert!(failure.contains("overflow"));
        assert!(state.queue_batches > 64);
        assert_eq!(state.pending.capacity(), capacity);
        assert_eq!(state.phase, NativeRecordingPhase::Failed);
        assert!(state.snapshot().retained_bytes <= MAX_NATIVE_RECORDING_BYTES);
        assert_eq!(
            state
                .admit_batch(burst_batch(event_count, 1, 0))
                .unwrap_err(),
            failure
        );
        drop(state);
        assert_eq!(recorder.finish().unwrap_err(), failure);
        let state = lock_shared(&shared);
        assert_eq!(state.phase, NativeRecordingPhase::Failed);
        assert_eq!(state.events_written, event_count);
        assert_eq!(state.queue_batches, 0);
        assert_eq!(state.queue_bytes, 0);
        assert_eq!(state.error.as_deref(), Some(failure.as_str()));
        assert_readback(
            &fixture.0.join("synthetic-burst.mcap"),
            event_count,
            &triggers,
        );
    }
}
