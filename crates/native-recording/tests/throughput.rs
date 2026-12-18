use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    mem::size_of,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use mcap::{
    records::Record,
    sans_io::{LinearReadEvent, LinearReader, LinearReaderOptions},
};
use native_recording::{NativeRecorder, NativeRecordingPhase, NativeRecordingStats};
use native_stream_types::{
    MAX_NATIVE_BATCH_EVENTS, MAX_NATIVE_RECORDING_BYTES, NativeBatch, NativeDeviceInfo,
    NativeEvent, NativeRecordingConfiguration, NativeTrigger,
};

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const REPEATS: usize = 3;

fn invalid_data(message: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message.into())
}

fn read_array<const N: usize>(
    data: &[u8],
    offset: usize,
) -> Result<[u8; N], Box<dyn std::error::Error>> {
    let end = offset
        .checked_add(N)
        .ok_or_else(|| invalid_data("payload offset arithmetic overflow"))?;
    let bytes = data
        .get(offset..end)
        .ok_or_else(|| invalid_data(format!("payload is truncated at byte offset {offset}")))?;
    let array = <[u8; N]>::try_from(bytes)?;
    Ok(array)
}

fn read_le_u32(data: &[u8], offset: usize) -> Result<u32, Box<dyn std::error::Error>> {
    Ok(u32::from_le_bytes(read_array::<4>(data, offset)?))
}

fn payload_header<'a>(
    data: &'a [u8],
    magic: &[u8; 4],
) -> Result<(usize, &'a [u8]), Box<dyn std::error::Error>> {
    let Some(rest) = data.strip_prefix(magic.as_slice()) else {
        return Err(invalid_data(format!("payload does not begin with {magic:?}")).into());
    };
    let count = usize::try_from(read_le_u32(rest, 0)?)?;
    let body = rest
        .get(4..)
        .ok_or_else(|| invalid_data("payload is missing its four-byte record count"))?;
    Ok((count, body))
}

struct Fingerprint(u64);

impl Fingerprint {
    fn new() -> Self {
        Self(0xcbf29ce484222325)
    }

    fn update(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
        }
    }

    fn event(&mut self, event: &NativeEvent) {
        self.update(&event.t_us.to_le_bytes());
        self.update(&event.x.to_le_bytes());
        self.update(&event.y.to_le_bytes());
        self.update(&[u8::from(event.on)]);
    }

    fn trigger(&mut self, trigger: &NativeTrigger) {
        self.update(&trigger.t_us.to_le_bytes());
        self.update(&[trigger.id, u8::from(trigger.rising)]);
    }

    fn hex(&self) -> String {
        format!("{:016x}", self.0)
    }
}

fn event(index: u64) -> NativeEvent {
    let mut mixed = index.wrapping_add(0x9e3779b97f4a7c15);
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d049bb133111eb);
    mixed ^= mixed >> 31;
    NativeEvent {
        t_us: 1_000_000 + index * 2,
        x: (mixed % u64::from(WIDTH)) as u16,
        y: ((mixed >> 16) % u64::from(HEIGHT)) as u16,
        on: mixed >> 63 != 0,
    }
}

struct Fixture {
    batches: Vec<Arc<NativeBatch>>,
    triggers: Vec<NativeTrigger>,
    event_count: u64,
    event_fingerprint: String,
    trigger_fingerprint: String,
    batch_retained_bytes: usize,
    batch_vector_capacity_bytes: usize,
}

fn fixture(counts: &[usize]) -> Result<Fixture, Box<dyn std::error::Error>> {
    let mut event_count = 0;
    let mut batches = Vec::with_capacity(counts.len());
    let mut triggers = Vec::with_capacity(counts.len() * 2);
    let mut event_fingerprint = Fingerprint::new();
    let mut trigger_fingerprint = Fingerprint::new();
    let mut batch_retained_bytes = 0;
    for (index, count) in counts.iter().copied().enumerate() {
        assert!((1..=MAX_NATIVE_BATCH_EVENTS).contains(&count));
        let events: Vec<_> = (event_count..event_count + count as u64)
            .map(event)
            .collect();
        let Some(first_event) = events.first() else {
            return Err(invalid_data("fixture batch has no first event").into());
        };
        let Some(last_event) = events.last() else {
            return Err(invalid_data("fixture batch has no last event").into());
        };
        let edges = vec![
            NativeTrigger {
                t_us: first_event.t_us,
                id: (index % 256) as u8,
                rising: true,
            },
            NativeTrigger {
                t_us: last_event.t_us + 1,
                id: (index % 256) as u8,
                rising: false,
            },
        ];
        for event in &events {
            event_fingerprint.event(event);
        }
        for edge in &edges {
            trigger_fingerprint.trigger(edge);
        }
        triggers.extend_from_slice(&edges);
        event_count += count as u64;
        let sensor_clock_us = edges
            .last()
            .ok_or_else(|| invalid_data("fixture batch is missing its trailing trigger edge"))?
            .t_us;
        let batch = Arc::new(NativeBatch {
            sensor_clock_us,
            events,
            triggers: edges,
            received_at: Instant::now(),
            health: None,
        });
        batch_retained_bytes += batch.retained_bytes() + 2 * size_of::<usize>();
        batches.push(batch);
    }
    Ok(Fixture {
        event_count,
        event_fingerprint: event_fingerprint.hex(),
        trigger_fingerprint: trigger_fingerprint.hex(),
        batch_retained_bytes,
        batch_vector_capacity_bytes: batches.capacity() * size_of::<Arc<NativeBatch>>(),
        batches,
        triggers,
    })
}

struct Readback {
    events: u64,
    triggers: usize,
    raw_file_bytes: u64,
    event_fingerprint: String,
    trigger_fingerprint: String,
    file_fingerprint: String,
    validated_attachment_count: usize,
    rate_rows: usize,
}

fn readback(
    path: &Path,
    expected_triggers: &[NativeTrigger],
) -> Result<Readback, Box<dyn std::error::Error>> {
    let mut file = File::open(path)?;
    let mut reader = LinearReader::new_with_options(
        LinearReaderOptions::default()
            .with_record_length_limit(8 * 1024 * 1024)
            .with_validate_chunk_crcs(true)
            .with_validate_data_section_crc(true)
            .with_validate_summary_section_crc(true),
    );
    let mut channels = BTreeMap::new();
    let mut event_count = 0;
    let mut trigger_count = 0;
    let mut raw_file_bytes = 0;
    let mut event_fingerprint = Fingerprint::new();
    let mut trigger_fingerprint = Fingerprint::new();
    let mut file_fingerprint = Fingerprint::new();
    let mut validated_attachment_count = 0;
    let mut data_crc_present = false;
    let mut summary_crc_present = false;
    let mut expected_rates: BTreeMap<u64, [u64; 3]> = BTreeMap::new();
    let mut actual_rates = Vec::new();
    let mut rate_metadata_verified = false;
    while let Some(next) = reader.next_event() {
        match next? {
            LinearReadEvent::ReadRequest(length) => {
                let buffer = reader.insert(length);
                let count = file.read(buffer)?;
                let read_bytes = buffer
                    .get(..count)
                    .ok_or_else(|| invalid_data("read count exceeds MCAP reader buffer"))?;
                file_fingerprint.update(read_bytes);
                raw_file_bytes += count as u64;
                reader.notify_read(count);
            }
            LinearReadEvent::Record { opcode, data } => {
                match mcap::parse_record(opcode, data)? {
                    Record::Channel(channel) => {
                        channels.insert(channel.id, channel.topic);
                    }
                    Record::Message { header, data } => {
                        let data: &[u8] = data.as_ref();
                        let topic = channels.get(&header.channel_id).ok_or_else(|| {
                            invalid_data(format!(
                                "missing channel topic for channel {}",
                                header.channel_id
                            ))
                        })?;
                        match topic.as_str() {
                            "/events" => {
                                let (count, body) = payload_header(data, b"EVB1")?;
                                let Some((base_bytes, records_data)) =
                                    body.split_first_chunk::<8>()
                                else {
                                    return Err(invalid_data(
                                        "event payload is missing its eight-byte base timestamp",
                                    )
                                    .into());
                                };
                                let base = u64::from_le_bytes(*base_bytes);
                                let (records, remainder) = records_data.as_chunks::<10>();
                                if !remainder.is_empty() || records.len() != count {
                                    return Err(invalid_data(format!(
                                        "event payload expected {count} ten-byte records, found {} records and {} trailing bytes",
                                        records.len(),
                                        remainder.len()
                                    ))
                                    .into());
                                }
                                for record in records {
                                    let [
                                        delta0,
                                        delta1,
                                        delta2,
                                        delta3,
                                        x0,
                                        x1,
                                        y0,
                                        y1,
                                        on,
                                        reserved,
                                    ] = *record;
                                    assert!(on <= 1);
                                    assert_eq!(reserved, 0);
                                    let actual = NativeEvent {
                                        t_us: base
                                            + u64::from(u32::from_le_bytes([
                                                delta0, delta1, delta2, delta3,
                                            ])),
                                        x: u16::from_le_bytes([x0, x1]),
                                        y: u16::from_le_bytes([y0, y1]),
                                        on: on == 1,
                                    };
                                    assert_eq!(actual, event(event_count));
                                    let [on_count, off_count, _rising_count] = expected_rates
                                        .entry(actual.t_us / 10_000)
                                        .or_default();
                                    if actual.on {
                                        *on_count += 1;
                                    } else {
                                        *off_count += 1;
                                    }
                                    event_fingerprint.event(&actual);
                                    event_count += 1;
                                }
                            }
                            "/triggers" => {
                                let (count, body) = payload_header(data, b"TRG1")?;
                                let (records, remainder) = body.as_chunks::<10>();
                                if !remainder.is_empty() || records.len() != count {
                                    return Err(invalid_data(format!(
                                        "trigger payload expected {count} ten-byte records, found {} records and {} trailing bytes",
                                        records.len(),
                                        remainder.len()
                                    ))
                                    .into());
                                }
                                for record in records {
                                    let [t0, t1, t2, t3, t4, t5, t6, t7, id, rising] = *record;
                                    assert!(rising <= 1);
                                    let actual = NativeTrigger {
                                        t_us: u64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]),
                                        id,
                                        rising: rising == 1,
                                    };
                                    let expected = expected_triggers.get(trigger_count).ok_or_else(|| {
                                        invalid_data(format!(
                                            "recorded trigger {trigger_count} exceeds expected trigger count {}",
                                            expected_triggers.len()
                                        ))
                                    })?;
                                    assert_eq!(&actual, expected);
                                    let [_on_count, _off_count, rising_count] = expected_rates
                                        .entry(actual.t_us / 10_000)
                                        .or_default();
                                    *rising_count += u64::from(actual.rising);
                                    trigger_fingerprint.trigger(&actual);
                                    trigger_count += 1;
                                }
                            }
                            "/dsp/rates" => {
                                let (count, body) = payload_header(data, b"RTE1")?;
                                assert!((1..=4096).contains(&count));
                                let expected_bytes = count.checked_mul(24).ok_or_else(|| {
                                    invalid_data("rate payload byte length overflows")
                                })?;
                                if body.len() != expected_bytes {
                                    return Err(invalid_data(format!(
                                        "rate payload expected {expected_bytes} row bytes, found {}",
                                        body.len()
                                    ))
                                    .into());
                                }
                                let (rows, remainder) = body.as_chunks::<24>();
                                if !remainder.is_empty() || rows.len() != count {
                                    return Err(invalid_data(format!(
                                        "rate payload expected {count} 24-byte rows, found {} rows and {} trailing bytes",
                                        rows.len(),
                                        remainder.len()
                                    ))
                                    .into());
                                }
                                for row in rows {
                                    let row = row.as_slice();
                                    let center = u64::from_le_bytes(read_array::<8>(row, 0)?);
                                    let values = vec![
                                        f32::from_le_bytes(read_array::<4>(row, 8)?),
                                        f32::from_le_bytes(read_array::<4>(row, 12)?),
                                        f32::from_le_bytes(read_array::<4>(row, 16)?),
                                        f32::from_le_bytes(read_array::<4>(row, 20)?),
                                    ];
                                    actual_rates.push((center, values));
                                }
                            }
                            topic => {
                                return Err(invalid_data(format!(
                                    "unexpected native sensor topic {topic}"
                                ))
                                .into());
                            }
                        }
                    }
                    Record::Attachment { crc, .. } => {
                        assert_ne!(crc, 0);
                        validated_attachment_count += 1;
                    }
                    Record::DataEnd(end) => data_crc_present = end.data_section_crc != 0,
                    Record::Metadata(metadata) if metadata.name == "run_stats" => {
                        let derived_rate_error = metadata
                            .metadata
                            .get("derived_rate_error")
                            .ok_or_else(|| {
                                invalid_data("run_stats metadata is missing derived_rate_error")
                            })?;
                        assert_eq!(derived_rate_error, "");
                        let published = metadata
                            .metadata
                            .get("derived_rate_published_events")
                            .ok_or_else(|| {
                                invalid_data(
                                    "run_stats metadata is missing derived_rate_published_events",
                                )
                            })?;
                        assert_eq!(published, &event_count.to_string());
                        let skipped = metadata
                            .metadata
                            .get("derived_rate_skipped_events")
                            .ok_or_else(|| {
                                invalid_data(
                                    "run_stats metadata is missing derived_rate_skipped_events",
                                )
                            })?;
                        assert_eq!(skipped, "0");
                        let stranded = metadata
                            .metadata
                            .get("derived_rate_stranded_events")
                            .ok_or_else(|| {
                                invalid_data(
                                    "run_stats metadata is missing derived_rate_stranded_events",
                                )
                            })?;
                        assert_eq!(stranded, "0");
                        rate_metadata_verified = true;
                    }
                    Record::Footer(footer) => summary_crc_present = footer.summary_crc != 0,
                    _ => {}
                }
            }
        }
    }
    assert!(data_crc_present && summary_crc_present);
    assert!(rate_metadata_verified);
    assert_eq!(actual_rates.len(), expected_rates.len());
    for ((center, values), (bin, [on, off, rising])) in actual_rates.iter().zip(&expected_rates) {
        assert_eq!(*center, bin * 10_000 + 5_000);
        assert_eq!(
            values,
            &vec![
                (on + off) as f32 * 100.0,
                *on as f32 * 100.0,
                *off as f32 * 100.0,
                *rising as f32 * 100.0
            ]
        );
    }
    assert_eq!(validated_attachment_count, 2);
    assert_eq!(raw_file_bytes, fs::metadata(path)?.len());
    Ok(Readback {
        events: event_count,
        triggers: trigger_count,
        raw_file_bytes,
        event_fingerprint: event_fingerprint.hex(),
        trigger_fingerprint: trigger_fingerprint.hex(),
        file_fingerprint: file_fingerprint.hex(),
        validated_attachment_count,
        rate_rows: actual_rates.len(),
    })
}

fn json_text(value: &str) -> String {
    let mut output = String::from("\"");
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            value if value < '\u{20}' => output.push_str(&format!("\\u{:04x}", value as u32)),
            value => output.push(value),
        }
    }
    output.push('"');
    output
}

fn json_object(fields: Vec<(&str, String)>) -> String {
    format!(
        "{{{}}}",
        fields
            .into_iter()
            .map(|(key, value)| format!("{}:{value}", json_text(key)))
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn write_artifact(path: &Path, contents: &str) -> Result<(), Box<dyn std::error::Error>> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    writeln!(file, "{contents}")?;
    file.sync_all()?;
    Ok(())
}

fn command_evidence(program: &str, arguments: &[&str]) -> String {
    match Command::new(program).args(arguments).output() {
        Ok(output) => json_object(vec![
            (
                "exit_code",
                output
                    .status
                    .code()
                    .map_or("null".into(), |code| code.to_string()),
            ),
            (
                "stdout",
                json_text(&String::from_utf8_lossy(&output.stdout)),
            ),
            (
                "stderr",
                json_text(&String::from_utf8_lossy(&output.stderr)),
            ),
        ]),
        Err(error) => json_object(vec![("unavailable_reason", json_text(&error.to_string()))]),
    }
}

fn assert_budget(stats: &NativeRecordingStats) {
    assert!(stats.writer_indexes_accounted);
    assert_eq!(stats.retained_limit_bytes, MAX_NATIVE_RECORDING_BYTES);
    assert!(stats.retained_bytes <= stats.retained_limit_bytes);
    assert!(stats.queue_bytes <= stats.queue_capacity_bytes);
    assert!(stats.error.is_none());
}

fn measure(
    directory: &Path,
    workload: &str,
    counts: &[usize],
    repetition: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let fixture_started = Instant::now();
    let fixture = fixture(counts)?;
    let fixture_generation_ns = fixture_started.elapsed().as_nanos();
    let name = format!("{workload}-{repetition}");
    let path = directory.join(format!("{name}.mcap"));
    let output_path = path
        .to_str()
        .ok_or_else(|| invalid_data("recording output path is not valid UTF-8"))?;
    let device = NativeDeviceInfo {
        name: "synthetic-recorder-throughput-fixture".into(),
        serial: "no-camera-generated-event-stream".into(),
        width: WIDTH,
        height: HEIGHT,
    };
    let configuration = NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![
            ("source_kind".into(), "synthetic".into()),
            ("fixture_label".into(), workload.into()),
        ],
    };
    let mut submit_ns = Vec::with_capacity(counts.len());
    let startup_started = Instant::now();
    let mut recorder = NativeRecorder::start(&path, &device, Some(&configuration))?;
    let startup_ns = startup_started.elapsed().as_nanos();
    let initial = recorder.stats();
    assert_budget(&initial);
    let mut sampled_max_retained_bytes = initial.retained_bytes;
    let mut stats_sampling_ns = 0;
    let admission_started = Instant::now();
    for batch in fixture.batches {
        let started = Instant::now();
        recorder.submit(batch)?;
        submit_ns.push(started.elapsed().as_nanos());
        let started = Instant::now();
        let stats = recorder.stats();
        stats_sampling_ns += started.elapsed().as_nanos();
        assert_budget(&stats);
        sampled_max_retained_bytes = sampled_max_retained_bytes.max(stats.retained_bytes);
    }
    let admission_ns = admission_started.elapsed().as_nanos();
    let before_finalize = recorder.stats();
    let finalize_started = Instant::now();
    let finalization = recorder.finalize();
    let finalize_ns = finalize_started.elapsed().as_nanos();
    let admission_to_finalized_ns = admission_started.elapsed().as_nanos();
    let startup_to_finalized_ns = startup_started.elapsed().as_nanos();
    let receipt = finalization.result?;
    let stats = finalization.stats;
    assert_budget(&stats);
    assert_eq!(stats.phase, NativeRecordingPhase::Completed);
    assert_eq!(stats.queue_bytes, 0);
    assert_eq!(stats.queue_batches, 0);
    assert_eq!(receipt.events_written, fixture.event_count);
    assert_eq!(receipt.triggers_written, fixture.triggers.len() as u64);
    assert_eq!(receipt.bytes_written, fs::metadata(&path)?.len());
    assert!(!path.with_extension("mcap.incomplete").exists());
    assert!(!path.with_extension("mcap.incomplete.recovery").exists());
    let retained_upper_bound = stats.queue_high_water_bytes
        + stats.queue_storage_bytes
        + stats.configuration_bytes
        + stats.writer_reserve_bytes
        + stats.external_reserve_bytes;
    assert!(retained_upper_bound <= MAX_NATIVE_RECORDING_BYTES);
    let readback_started = Instant::now();
    let readback = readback(&path, &fixture.triggers)?;
    let readback_ns = readback_started.elapsed().as_nanos();
    assert_eq!(readback.events, fixture.event_count);
    assert_eq!(readback.triggers, fixture.triggers.len());
    assert_eq!(readback.event_fingerprint, fixture.event_fingerprint);
    assert_eq!(readback.trigger_fingerprint, fixture.trigger_fingerprint);
    assert_eq!(readback.raw_file_bytes, receipt.bytes_written);
    let submit_total_ns: u128 = submit_ns.iter().sum();
    let submit_samples = format!(
        "[{}]",
        submit_ns
            .iter()
            .map(u128::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );
    submit_ns.sort_unstable();
    let percentile = |percent: usize| -> Result<usize, Box<dyn std::error::Error>> {
        let index = (submit_ns.len() * percent)
            .div_ceil(100)
            .saturating_sub(1);
        let Some(value) = submit_ns.get(index).copied() else {
            return Err(invalid_data("submit latency samples are empty").into());
        };
        Ok(value)
    };
    let submit_max_ns = submit_ns
        .last()
        .copied()
        .ok_or_else(|| invalid_data("submit latency samples are empty"))?;
    let minimum_batch_events = counts
        .iter()
        .copied()
        .min()
        .ok_or_else(|| invalid_data("workload batch counts are empty"))?;
    let maximum_batch_events = counts
        .iter()
        .copied()
        .max()
        .ok_or_else(|| invalid_data("workload batch counts are empty"))?;
    let per_second =
        |amount: u64, elapsed: u128| (amount as f64 * 1e9 / elapsed as f64).to_string();
    let receipt_json = json_object(vec![
        (
            "schema",
            json_text("native-recorder-software-throughput-v1"),
        ),
        ("workload", json_text(workload)),
        ("repetition", repetition.to_string()),
        ("derived_rate_rows_verified", readback.rate_rows.to_string()),
        ("output_path", json_text(output_path)),
        ("batch_count", counts.len().to_string()),
        ("minimum_batch_events", minimum_batch_events.to_string()),
        ("maximum_batch_events", maximum_batch_events.to_string()),
        ("event_count", fixture.event_count.to_string()),
        ("trigger_count", fixture.triggers.len().to_string()),
        ("fixture_generation_ns", fixture_generation_ns.to_string()),
        (
            "fixture_prebuilt_batch_retained_bytes",
            fixture.batch_retained_bytes.to_string(),
        ),
        (
            "fixture_batch_vector_capacity_bytes",
            fixture.batch_vector_capacity_bytes.to_string(),
        ),
        ("startup_ns", startup_ns.to_string()),
        ("admission_elapsed_ns", admission_ns.to_string()),
        ("submit_total_ns", submit_total_ns.to_string()),
        ("submit_p50_ns", percentile(50)?.to_string()),
        ("submit_p95_ns", percentile(95)?.to_string()),
        ("submit_max_ns", submit_max_ns.to_string()),
        ("submit_samples_ns", submit_samples),
        ("stats_sampling_ns", stats_sampling_ns.to_string()),
        ("finalization_drain_sync_close_ns", finalize_ns.to_string()),
        (
            "admission_to_finalized_ns",
            admission_to_finalized_ns.to_string(),
        ),
        (
            "startup_to_finalized_ns",
            startup_to_finalized_ns.to_string(),
        ),
        (
            "recorder_ingress_events_per_second",
            per_second(fixture.event_count, admission_ns),
        ),
        (
            "submit_call_events_per_second",
            per_second(fixture.event_count, submit_total_ns),
        ),
        (
            "writer_end_to_end_events_per_second",
            per_second(fixture.event_count, startup_to_finalized_ns),
        ),
        (
            "writer_end_to_end_file_bytes_per_second",
            per_second(receipt.bytes_written, startup_to_finalized_ns),
        ),
        (
            "events_written_before_finalization",
            before_finalize.events_written.to_string(),
        ),
        (
            "triggers_written_before_finalization",
            before_finalize.triggers_written.to_string(),
        ),
        (
            "queue_high_water_bytes",
            stats.queue_high_water_bytes.to_string(),
        ),
        (
            "queue_high_water_batches",
            stats.queue_high_water_batches.to_string(),
        ),
        (
            "initial_queue_capacity_bytes",
            initial.queue_capacity_bytes.to_string(),
        ),
        (
            "final_queue_capacity_bytes",
            stats.queue_capacity_bytes.to_string(),
        ),
        ("queue_storage_bytes", stats.queue_storage_bytes.to_string()),
        ("configuration_bytes", stats.configuration_bytes.to_string()),
        (
            "final_writer_reserve_bytes",
            stats.writer_reserve_bytes.to_string(),
        ),
        (
            "final_writer_index_reserve_bytes",
            stats.writer_index_reserve_bytes.to_string(),
        ),
        (
            "external_reserve_bytes",
            stats.external_reserve_bytes.to_string(),
        ),
        (
            "sampled_max_retained_bytes",
            sampled_max_retained_bytes.to_string(),
        ),
        (
            "conservative_retained_upper_bound_bytes",
            retained_upper_bound.to_string(),
        ),
        (
            "retained_limit_bytes",
            MAX_NATIVE_RECORDING_BYTES.to_string(),
        ),
        ("output_file_bytes", receipt.bytes_written.to_string()),
        (
            "readback_crc_field_comparison_fingerprint_ns",
            readback_ns.to_string(),
        ),
        (
            "fingerprint_algorithm",
            json_text("FNV-1a-64 noncryptographic; exact field equality independently asserted"),
        ),
        (
            "event_fingerprint_layout",
            json_text("t_us:u64le,x:u16le,y:u16le,on:u8"),
        ),
        (
            "trigger_fingerprint_layout",
            json_text("t_us:u64le,id:u8,rising:u8"),
        ),
        ("event_fingerprint", json_text(&readback.event_fingerprint)),
        (
            "trigger_fingerprint",
            json_text(&readback.trigger_fingerprint),
        ),
        ("file_fingerprint", json_text(&readback.file_fingerprint)),
        (
            "chunk_data_summary_attachment_crcs_validated",
            "true".into(),
        ),
        (
            "validated_attachment_count",
            readback.validated_attachment_count.to_string(),
        ),
        ("completed_and_marker_removed", "true".into()),
        ("bridge_stage_ns", "null".into()),
        ("camera_ingress_events_per_second", "null".into()),
        ("writer_encode_compress_io_stage_split_ns", "null".into()),
        ("process_rss_bytes", "null".into()),
    ]);
    write_artifact(&directory.join(format!("{name}.json")), &receipt_json)?;
    println!("NATIVE_RECORDER_THROUGHPUT {receipt_json}");
    Ok(())
}

#[test]
fn native_recording_software_throughput_retains_stage_costs_and_crc_readback(
) -> Result<(), Box<dyn std::error::Error>> {
    let temporary = tempfile::tempdir()?;
    let root = match std::env::var_os("NATIVE_RECORDING_THROUGHPUT_DIR") {
        Some(directory) => PathBuf::from(directory),
        None => temporary.path().to_path_buf(),
    };
    fs::create_dir_all(&root)?;
    let started_unix_ns = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let directory = root.join(format!(
        "native-recorder-throughput-{}-{started_unix_ns}",
        std::process::id()
    ));
    fs::create_dir(&directory)?;
    let directory_text = directory
        .to_str()
        .ok_or_else(|| invalid_data("throughput directory path is not valid UTF-8"))?;
    let manifest = json_object(vec![
        (
            "schema",
            json_text("native-recorder-software-throughput-environment-v1"),
        ),
        ("started_unix_ns", started_unix_ns.to_string()),
        ("os", json_text(std::env::consts::OS)),
        ("architecture", json_text(std::env::consts::ARCH)),
        (
            "debug_assertions_enabled",
            cfg!(debug_assertions).to_string(),
        ),
        (
            "logical_parallelism_available",
            std::thread::available_parallelism()?.get().to_string(),
        ),
        ("sensor_width", WIDTH.to_string()),
        ("sensor_height", HEIGHT.to_string()),
        ("repetitions_per_workload", REPEATS.to_string()),
        (
            "generator",
            json_text(
                "deterministic SplitMix64(index) coordinates/polarity; t_us=1000000+2*index; two trigger edges per batch",
            ),
        ),
        (
            "admission_policy",
            json_text(
                "unpaced burst; prebuilt batches moved into NativeRecorder without cloning; public stats sampled after each submit",
            ),
        ),
        (
            "writer_configuration",
            json_text(
                "production defaults: zstd level 1, 1 MiB chunks, indexed MCAP, default bench/unknown context, no extra attachments",
            ),
        ),
        (
            "storage_conditions",
            json_text(
                "filesystem at output directory; no cache eviction or filesystem tuning; finalization includes file and directory sync; subsequent repetitions may use warm caches",
            ),
        ),
        (
            "memory_scope",
            json_text(
                "NativeRecorder reservations and exact queue high water, not RSS; fixture and instrumentation allocations outside recorder reported separately; no outer bridge external reservation",
            ),
        ),
        (
            "missing_measurements",
            json_text(
                "private capture_native RecorderQueue handoff and diagnostic lifecycle; camera ingress/drop/cadence; installed route; separate encoder/compressor/filesystem service cost; no public timestamp counters for these stages",
            ),
        ),
        (
            "concurrency_conditions",
            json_text(
                "one test runs workloads sequentially; no test-thread/build-job overrides; other system and agent activity uncontrolled",
            ),
        ),
        (
            "rustc",
            command_evidence("rustc", &["--version", "--verbose"]),
        ),
        ("macos", command_evidence("sw_vers", &[])),
        (
            "hardware",
            command_evidence("sysctl", &["hw.model", "hw.memsize", "hw.ncpu"]),
        ),
        (
            "filesystem",
            command_evidence("df", &["-h", directory_text]),
        ),
    ]);
    write_artifact(&directory.join("environment.json"), &manifest)?;
    let workloads = [
        ("tiny-4096-single-event-batches", vec![1; 4096]),
        (
            "mixed-256-tiny-plus-five-200k",
            std::iter::repeat_n(1, 256)
                .chain(std::iter::repeat_n(MAX_NATIVE_BATCH_EVENTS, 5))
                .collect(),
        ),
        ("medium-256-by-4096", vec![4096; 256]),
        ("large-five-by-200k", vec![MAX_NATIVE_BATCH_EVENTS; 5]),
    ];
    for (workload, counts) in workloads {
        for repetition in 0..REPEATS {
            measure(&directory, workload, &counts, repetition)?;
        }
    }
    write_artifact(
        &directory.join("completed.json"),
        "{\"all_workloads_passed\":true,\"recordings_verified\":12}",
    )?;
    println!(
        "NATIVE_RECORDER_THROUGHPUT_ARTIFACTS {}",
        directory.display()
    );
    Ok(())
}
