use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

use native_replay::{
    NativeReplayReader, ReplayIndexPhase, ReplayOptions, SeekStrategy,
    fixture::{FixtureConfig, write_fixture, write_fixture_with_piezo_messages},
};
use native_stream_types::NativeBatch;

fn batch() -> NativeBatch {
    NativeBatch {
        events: Vec::new(),
        triggers: Vec::new(),
        sensor_clock_us: 0,
        received_at: std::time::Instant::now(),
        health: None,
    }
}

fn fixture(
    path: &Path,
    events: u64,
    events_per_message: usize,
    start_us: u64,
) -> native_replay::fixture::FixtureReport {
    let config = FixtureConfig {
        events,
        events_per_message,
        trigger_interval_us: 150,
        start_us,
        width: 320,
        height: 240,
        chunk_size_bytes: 16 * 1024,
        indexed: true,
        message_indexes: true,
        device_attachment: None,
    };
    write_fixture(path, &config).expect("fixture")
}

#[test]
fn fixture_configuration_preserves_uint16_sensor_geometry_bounds() {
    let mut config = FixtureConfig::DEFAULT;
    config.width = 65_535;
    config.height = 1;
    config.validate().expect("maximum uint16 edge");
    for (width, height) in [(0, 1), (1, 0), (65_536, 1), (1, 65_536)] {
        config.width = width;
        config.height = height;
        assert!(
            config.validate().is_err(),
            "{width}x{height} must stay outside the uint16 sensor bounds"
        );
    }
}

#[test]
fn reads_exact_counts_and_preserves_ordering() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("ordered.mcap");
    let report = {
        let config = FixtureConfig {
            events: 5_000,
            events_per_message: 500,
            trigger_interval_us: 700,
            start_us: 10_000,
            width: 320,
            height: 240,
            chunk_size_bytes: 16 * 1024,
            indexed: true,
            message_indexes: true,
            device_attachment: None,
        };
        write_fixture(&path, &config).expect("fixture")
    };
    let options = ReplayOptions {
        max_events_per_batch: 512,
        max_triggers_per_batch: 64,
        max_batch_span_us: 10_000,
        background_index: false,
        ..ReplayOptions::default()
    };
    let mut reader = NativeReplayReader::open_with_options(&path, options).expect("open");
    let info = reader.info();
    assert_eq!(info.declared_event_count, Some(report.events));
    assert_eq!(info.declared_trigger_count, Some(report.triggers));
    assert_eq!(info.geometry.width(), 320);
    assert_eq!(info.geometry.height(), 240);
    assert_eq!(info.sensor_start_us, 10_000);
    assert_eq!(info.sensor_end_us, 10_000 + report.events - 1);
    assert_eq!(info.seek_strategy, SeekStrategy::ChunkMessageIndex);
    assert!(!info.index_state.is_complete());
    assert!(info.activity_on.is_empty());
    reader.index_now().expect("index");
    let info = reader.info();
    assert_eq!(info.indexed_event_count, report.events);
    assert_eq!(info.indexed_trigger_count, report.triggers);
    assert_eq!(info.index_state.phase(), ReplayIndexPhase::Complete);
    assert!(info.activity_complete);
    assert_eq!(info.activity_on.len(), 256);
    let mut buffer = batch();
    let mut events = 0_u64;
    let mut triggers = 0_u64;
    let mut batches = 0_u64;
    let mut previous_batch_us = 0_u64;
    while reader.read_batch_into(&mut buffer).expect("batch") {
        assert!(!buffer.events.is_empty() || !buffer.triggers.is_empty());
        assert!(buffer.events.len() <= options.max_events_per_batch);
        assert!(buffer.triggers.len() <= options.max_triggers_per_batch);
        assert!(buffer.sensor_clock_us >= previous_batch_us);
        previous_batch_us = buffer.sensor_clock_us;
        assert!(
            buffer
                .events
                .windows(2)
                .all(|pair| pair[0].t_us <= pair[1].t_us)
        );
        assert!(
            buffer
                .triggers
                .windows(2)
                .all(|pair| pair[0].t_us <= pair[1].t_us)
        );
        assert!(buffer.triggers.iter().all(|trigger| trigger.rising));
        assert!(
            buffer
                .events
                .iter()
                .all(|event| u32::from(event.x) < 320 && u32::from(event.y) < 240)
        );
        events += buffer.events.len() as u64;
        triggers += buffer.triggers.len() as u64;
        batches += 1;
    }
    assert_eq!(events, report.events);
    assert_eq!(triggers, report.triggers);
    assert!(batches > 1);
    let counters = reader.counters();
    assert_eq!(counters.events, report.events);
    assert_eq!(counters.triggers, report.triggers);
    assert_eq!(counters.batches, batches);
    assert_eq!(reader.info().sensor_start_us, 10_000);
    assert_eq!(reader.info().sensor_end_us, 10_000 + report.events - 1);
}

#[test]
fn activity_bins_follow_exact_event_timestamps() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("activity.mcap");
    fixture(&path, 20_000, 1_000, 0);
    let mut reader = NativeReplayReader::open_with_options(
        &path,
        ReplayOptions {
            background_index: false,
            ..ReplayOptions::default()
        },
    )
    .expect("open");
    assert!(reader.info().activity_on.is_empty());
    reader.index_now().expect("index");
    let info = reader.info();
    assert_eq!(info.activity_on.len(), 256);
    assert_eq!(info.activity_off.len(), 256);
    assert_eq!(info.activity_on[0], 5_000);
    assert_eq!(info.activity_on[128], 5_000);
    assert_eq!(info.activity_off[0], 5_000);
    assert_eq!(info.activity_off[128], 5_000);
    assert_eq!(
        info.activity_on
            .iter()
            .map(|value| u64::from(*value))
            .sum::<u64>(),
        10_000
    );
    assert_eq!(
        info.activity_off
            .iter()
            .map(|value| u64::from(*value))
            .sum::<u64>(),
        10_000
    );
}

#[test]
fn seek_boundaries_cover_start_middle_and_end() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("seek.mcap");
    fixture(&path, 1_000, 100, 0);
    let mut reader = NativeReplayReader::open(&path).expect("open");
    reader.index_now().expect("index");
    let mut buffer = batch();
    let start = reader.seek(0).expect("seek start");
    assert_eq!(start.position_us, 0);
    assert_eq!(start.message_start_us, 0);
    assert!(reader.read_batch_into(&mut buffer).expect("start batch"));
    assert_eq!(buffer.events.first().map(|event| event.t_us), Some(0));
    let targets = reader.step_targets(250);
    assert_eq!(targets.previous_us, Some(199));
    assert_eq!(targets.next_us, Some(299));
    let middle = reader.seek(250).expect("seek middle");
    assert_eq!(middle.position_us, 250);
    assert!(middle.message_start_us <= 250 && 250 <= middle.message_end_us);
    assert!(reader.read_batch_into(&mut buffer).expect("middle batch"));
    assert!(buffer.events.first().map(|event| event.t_us) <= Some(250));
    assert!(buffer.events.iter().any(|event| event.t_us == 250));
    let nested = reader.seek(120).expect("seek inside overlapping trigger");
    assert!(
        nested.message_start_us <= 120 && 120 <= nested.message_end_us,
        "{nested:?}"
    );
    let end = reader.seek(u64::MAX).expect("seek end");
    assert!(end.clamped);
    assert_eq!(end.position_us, 999);
    assert!(end.message_start_us <= 999 && 999 <= end.message_end_us);
    assert!(reader.read_batch_into(&mut buffer).expect("end batch"));
    assert_eq!(buffer.events.last().map(|event| event.t_us), Some(999));
}

#[test]
fn seek_clamps_below_a_shifted_sensor_range() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("shifted.mcap");
    fixture(&path, 500, 50, 20_000);
    let mut reader = NativeReplayReader::open(&path).expect("open");
    let result = reader.seek(0).expect("seek");
    assert!(result.clamped);
    assert_eq!(result.position_us, 20_000);
    assert_eq!(result.message_start_us, 20_000);
    assert_eq!(reader.info().sensor_start_us, 20_000);
}

#[test]
fn malformed_and_truncated_sources_are_rejected() {
    let directory = tempfile::tempdir().expect("tempdir");
    let valid = directory.path().join("valid.mcap");
    fixture(&valid, 1_000, 100, 0);
    let bytes = fs::read(&valid).expect("read fixture");
    let empty = directory.path().join("empty.mcap");
    fs::write(&empty, b"").expect("write empty");
    assert!(NativeReplayReader::open(&empty).is_err());
    let truncated = directory.path().join("truncated.mcap");
    fs::write(&truncated, &bytes[..bytes.len() / 2]).expect("write truncated");
    assert!(NativeReplayReader::open(&truncated).is_err());
    let bad_magic = directory.path().join("bad-magic.mcap");
    let mut corrupted = bytes.clone();
    corrupted[0] = 0;
    fs::write(&bad_magic, &corrupted).expect("write bad magic");
    assert!(NativeReplayReader::open(&bad_magic).is_err());
    let bad_payload = directory.path().join("bad-payload.mcap");
    let mut corrupted = bytes.clone();
    let (_, chunk_end) = first_chunk_bounds(&corrupted);
    corrupted[chunk_end - 1] ^= 0xff;
    fs::write(&bad_payload, &corrupted).expect("write bad payload");
    assert!(NativeReplayReader::open(&bad_payload).is_err());
    let bad_schema = directory.path().join("bad-schema.mcap");
    let mut corrupted = bytes;
    let schema = find_first(&corrupted, b"EVB1:dt_us").expect("event schema");
    corrupted[schema] = b'X';
    fs::write(&bad_schema, &corrupted).expect("write bad schema");
    assert!(NativeReplayReader::open(&bad_schema).is_err());
}

#[test]
fn source_identity_is_checked_after_open() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("identity.mcap");
    fixture(&path, 1_000, 100, 0);
    let reader = NativeReplayReader::open(&path).expect("open");
    let identity = reader.source_identity();
    assert_eq!(identity.size, fs::metadata(&path).expect("metadata").len());
    let mut file = OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open append");
    file.write_all(b"mutation").expect("append");
    assert!(reader.verify_source_unchanged().is_err());
}

#[test]
fn batch_limits_bound_every_batch() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("bounded.mcap");
    let report = fixture(&path, 1_000, 100, 0);
    let options = ReplayOptions {
        max_events_per_batch: 17,
        max_triggers_per_batch: 1,
        max_batch_span_us: u64::MAX,
        ..ReplayOptions::default()
    };
    let mut reader = NativeReplayReader::open_with_options(&path, options).expect("open");
    let mut buffer = batch();
    let mut events = 0_u64;
    let mut triggers = 0_u64;
    while reader.read_batch_into(&mut buffer).expect("batch") {
        assert!(buffer.events.len() <= options.max_events_per_batch);
        assert!(buffer.triggers.len() <= options.max_triggers_per_batch);
        events += buffer.events.len() as u64;
        triggers += buffer.triggers.len() as u64;
    }
    assert_eq!(events, 1_000);
    assert_eq!(triggers, report.triggers);
    for invalid in [0, native_stream_types::MAX_NATIVE_BATCH_EVENTS + 1] {
        let options = ReplayOptions {
            max_events_per_batch: invalid,
            ..ReplayOptions::default()
        };
        assert!(NativeReplayReader::open_with_options(&path, options).is_err());
    }
}

#[test]
fn unindexed_sources_use_the_sequential_fallback() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("unindexed.mcap");
    let config = FixtureConfig {
        events: 2_000,
        events_per_message: 200,
        trigger_interval_us: 150,
        start_us: 0,
        width: 320,
        height: 240,
        chunk_size_bytes: 16 * 1024,
        indexed: false,
        message_indexes: false,
        device_attachment: None,
    };
    let report = write_fixture(&path, &config).expect("fixture");
    let mut reader = NativeReplayReader::open(&path).expect("open");
    assert_eq!(reader.info().seek_strategy, SeekStrategy::SequentialScan);
    let mut buffer = batch();
    let mut events = 0_u64;
    let mut triggers = 0_u64;
    while reader.read_batch_into(&mut buffer).expect("batch") {
        events += buffer.events.len() as u64;
        triggers += buffer.triggers.len() as u64;
    }
    assert_eq!(events, report.events);
    assert_eq!(triggers, report.triggers);
    let seek = reader.seek(1_234).expect("seek");
    assert!(seek.message_start_us <= 1_234 && 1_234 <= seek.message_end_us);
    assert!(reader.read_batch_into(&mut buffer).expect("seek batch"));
    assert!(buffer.events.iter().any(|event| event.t_us == 1_234));
}

#[test]
fn chunk_index_without_message_indexes_still_seeks() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("chunk-index.mcap");
    let config = FixtureConfig {
        events: 1_000,
        events_per_message: 100,
        trigger_interval_us: 150,
        start_us: 0,
        width: 320,
        height: 240,
        chunk_size_bytes: 16 * 1024,
        indexed: true,
        message_indexes: false,
        device_attachment: None,
    };
    let report = write_fixture(&path, &config).expect("fixture");
    let mut reader = NativeReplayReader::open(&path).expect("open");
    assert_eq!(reader.info().seek_strategy, SeekStrategy::ChunkIndex);
    let mut buffer = batch();
    let mut count = 0_u64;
    while reader.read_batch_into(&mut buffer).expect("batch") {
        count += buffer.events.len() as u64;
    }
    assert_eq!(count, report.events);
    let seek = reader.seek(777).expect("seek");
    assert!(seek.message_start_us <= 777 && 777 <= seek.message_end_us);
    assert!(reader.read_batch_into(&mut buffer).expect("seek batch"));
}

#[test]
fn open_does_not_decode_the_data_section_body() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("middle-corrupt.mcap");
    fixture(&path, 200_000, 1_000, 0);
    let mut bytes = fs::read(&path).expect("read fixture");
    let chunks = chunk_bounds(&bytes);
    assert!(chunks.len() > 4);
    let (_, end) = chunks[chunks.len() / 2];
    bytes[end - 1] ^= 0xff;
    fs::write(&path, &bytes).expect("write corrupt");
    let options = ReplayOptions {
        background_index: false,
        max_chunk_bytes: 8 * 1024 * 1024,
        ..ReplayOptions::default()
    };
    let mut reader = NativeReplayReader::open_with_options(&path, options).expect("open");
    assert!(!reader.info().index_state.is_complete());
    let error = reader
        .index_now()
        .expect_err("corrupt chunk must fail indexing");
    assert!(format!("{error}").contains("replay"));
    assert!(reader.info().index_state.is_failed());
}

fn chunk_bounds(bytes: &[u8]) -> Vec<(usize, usize)> {
    let mut chunks = Vec::new();
    let mut offset = 8_usize;
    while offset + 9 <= bytes.len() {
        let opcode = bytes[offset];
        let length = u64::from_le_bytes(
            bytes[offset + 1..offset + 9]
                .try_into()
                .expect("record length"),
        ) as usize;
        let end = offset + 9 + length;
        if end > bytes.len() {
            break;
        }
        if opcode == 0x06 {
            chunks.push((offset, end));
        }
        offset = end;
    }
    chunks
}

#[test]
fn open_work_is_bounded_independently_of_data_section_size() {
    let directory = tempfile::tempdir().expect("tempdir");
    let small_path = directory.path().join("small-open.mcap");
    let large_path = directory.path().join("large-open.mcap");
    let small = write_fixture(
        &small_path,
        &FixtureConfig {
            events: 50_000,
            events_per_message: 1_000,
            trigger_interval_us: 150,
            start_us: 0,
            width: 320,
            height: 240,
            chunk_size_bytes: 16 * 1024,
            indexed: true,
            message_indexes: true,
            device_attachment: None,
        },
    )
    .expect("small fixture");
    let large = write_fixture(
        &large_path,
        &FixtureConfig {
            events: 500_000,
            events_per_message: 1_000,
            trigger_interval_us: 150,
            start_us: 0,
            width: 320,
            height: 240,
            chunk_size_bytes: 16 * 1024,
            indexed: true,
            message_indexes: true,
            device_attachment: None,
        },
    )
    .expect("large fixture");
    let options = ReplayOptions {
        background_index: false,
        ..ReplayOptions::default()
    };
    let small_reader =
        NativeReplayReader::open_with_options(&small_path, options).expect("small open");
    let large_reader = NativeReplayReader::open_with_options(&large_path, options).expect("open");
    assert!(large.bytes > small.bytes.saturating_mul(4));
    let small_info = small_reader.info();
    let large_info = large_reader.info();
    assert_eq!(
        small_info.open_chunks_decoded,
        large_info.open_chunks_decoded
    );
    assert!(large_info.open_chunks_decoded <= 4);
    assert!(large_info.open_bytes_decompressed > 0);
    assert!(
        large_info.open_bytes_decompressed <= 4 * 128 * 1024,
        "open decompressed {} bytes",
        large_info.open_bytes_decompressed
    );
    assert_eq!(large_info.index_state.phase(), ReplayIndexPhase::Pending);
    assert!(large_info.activity_on.is_empty());
    assert!(!large_info.index_state.counts_complete());
    assert_eq!(large_info.declared_event_count, Some(large.events));
}

#[test]
fn lazy_open_plays_and_seeks_exactly_before_and_after_indexing() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("lazy.mcap");
    let report = fixture(&path, 100_000, 1_000, 0);
    let options = ReplayOptions {
        background_index: false,
        ..ReplayOptions::default()
    };
    let mut reader = NativeReplayReader::open_with_options(&path, options).expect("open");
    assert_eq!(reader.info().index_state.phase(), ReplayIndexPhase::Pending);
    assert!(reader.info().activity_on.is_empty());
    let lazy_targets = reader.step_targets(50_000);
    assert!(lazy_targets.previous_us.is_some_and(|value| value < 50_000));
    assert!(lazy_targets.next_us.is_some_and(|value| value > 50_000));
    let mut buffer = batch();
    let mut events = 0_u64;
    while reader.read_batch_into(&mut buffer).expect("batch") {
        events += buffer.events.len() as u64;
    }
    assert_eq!(events, report.events);
    let target = 43_210_u64;
    let lazy_seek = reader.seek(target).expect("lazy seek");
    assert!(lazy_seek.message_start_us <= target && target <= lazy_seek.message_end_us);
    assert!(reader.read_batch_into(&mut buffer).expect("lazy batch"));
    let lazy_first = buffer.events.first().map(|event| event.t_us);
    assert!(lazy_first.is_some_and(|event| event <= target));
    assert!(buffer.events.iter().any(|event| event.t_us == target));
    reader.index_now().expect("index");
    let info = reader.info();
    assert!(info.index_state.is_complete());
    assert!(info.activity_complete);
    assert_eq!(info.activity_on.len(), 256);
    assert_eq!(info.indexed_event_count, report.events);
    assert_eq!(info.indexed_trigger_count, report.triggers);
    let targets = reader.step_targets(target);
    assert!(targets.previous_us.is_some_and(|value| value < target));
    assert!(targets.next_us.is_some_and(|value| value > target));
    assert_eq!(reader.step_targets(50_000), lazy_targets);
    let indexed_seek = reader.seek(target).expect("indexed seek");
    assert!(indexed_seek.message_start_us <= target && target <= indexed_seek.message_end_us);
    assert!(reader.read_batch_into(&mut buffer).expect("indexed batch"));
    assert_eq!(buffer.events.first().map(|event| event.t_us), lazy_first);
    assert!(buffer.events.iter().any(|event| event.t_us == target));
}

#[test]
fn background_index_reaches_complete_without_blocking_open() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("background.mcap");
    let report = fixture(&path, 100_000, 1_000, 0);
    let mut reader = NativeReplayReader::open(&path).expect("open");
    assert!(!reader.info().index_state.is_complete());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !reader.info().index_state.is_complete() {
        assert!(
            std::time::Instant::now() < deadline,
            "background index did not complete"
        );
        assert!(!reader.info().index_state.is_failed());
        std::thread::sleep(std::time::Duration::from_millis(5));
        reader.poll_index();
    }
    let info = reader.info();
    assert!(info.activity_complete);
    assert_eq!(info.indexed_event_count, report.events);
    assert_eq!(info.indexed_trigger_count, report.triggers);
    assert_eq!(info.activity_on.len(), 256);
}

#[test]
fn unindexed_seek_does_not_start_before_the_target_message() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("unindexed-seek.mcap");
    let report = write_fixture(
        &path,
        &FixtureConfig {
            events: 4_000,
            events_per_message: 1_000,
            trigger_interval_us: 5_000,
            start_us: 0,
            width: 320,
            height: 240,
            chunk_size_bytes: 64 * 1024,
            indexed: false,
            message_indexes: false,
            device_attachment: None,
        },
    )
    .expect("fixture");
    assert_eq!(report.events, 4_000);
    let mut reader = NativeReplayReader::open(&path).expect("open");
    let seek = reader.seek(3_000).expect("seek");
    let mut buffer = batch();
    assert!(reader.read_batch_into(&mut buffer).expect("batch"));
    assert!(
        buffer.sensor_clock_us >= 3_000,
        "seek={seek:?} first_event={:?} first_trigger={:?} clock={}",
        buffer.events.first().map(|event| event.t_us),
        buffer.triggers.first().map(|trigger| trigger.t_us),
        buffer.sensor_clock_us
    );
}

#[test]
fn piezo_samples_scan_returns_only_piezo_channel_samples() {
    use std::collections::BTreeMap;

    use mcap::{
        Writer,
        records::{MessageHeader, Metadata},
    };
    use native_replay::{PIEZO_SCHEMA, PIEZO_SCHEMA_NAME, PIEZO_TOPIC, read_piezo_samples};
    use native_stream_types::{PiezoBatch, PiezoSample, encode_piezo_batch};

    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("piezo-only.mcap");
    let expected = vec![
        PiezoSample {
            device_us: 1_000,
            raw: 400,
            host_mono_ns: 9_000_000_000,
        },
        PiezoSample {
            device_us: 1_120,
            raw: 18_356,
            host_mono_ns: 9_000_120_000,
        },
    ];
    {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create piezo fixture");
        let mut writer = Writer::new(std::io::BufWriter::new(file)).expect("mcap writer");
        let schema = writer
            .add_schema(PIEZO_SCHEMA_NAME, "speckle-bin-v1", PIEZO_SCHEMA)
            .expect("piezo schema");
        let channel = writer
            .add_channel(schema, PIEZO_TOPIC, "speckle-bin-v1", &BTreeMap::new())
            .expect("piezo channel");
        writer
            .write_metadata(&Metadata {
                name: "bench".to_owned(),
                metadata: BTreeMap::from([("schema_version".to_owned(), "1".to_owned())]),
            })
            .expect("metadata");
        let payload = encode_piezo_batch(&PiezoBatch {
            samples: expected.clone(),
        })
        .expect("encode piezo payload");
        writer
            .write_to_known_channel(
                &MessageHeader {
                    channel_id: channel,
                    sequence: 0,
                    log_time: 9_000_000_000,
                    publish_time: 9_000_000_000,
                },
                &payload,
            )
            .expect("write piezo message");
        writer.finish().expect("finish piezo fixture");
    }
    assert_eq!(
        read_piezo_samples(&path).expect("scan piezo samples"),
        expected
    );
}

#[test]
fn reads_recording_with_piezo_channel() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("with-piezo.mcap");
    let report = write_fixture_with_piezo_messages(
        &path,
        &FixtureConfig {
            events: 5_000,
            events_per_message: 500,
            trigger_interval_us: 700,
            start_us: 10_000,
            width: 320,
            height: 240,
            chunk_size_bytes: 16 * 1024,
            indexed: true,
            message_indexes: true,
            device_attachment: None,
        },
        8,
    )
    .expect("fixture");
    assert_eq!(report.piezo_messages, 8);
    let mut reader = NativeReplayReader::open(&path).expect("open");
    let counters =
        native_replay::read_all_batches(&mut reader, |_| Ok(())).expect("read all batches");
    assert_eq!(counters.events, report.events);
    assert_eq!(
        native_replay::read_piezo_samples(&path)
            .expect("scan piezo samples")
            .len(),
        8
    );
}

fn write_custom_recording(
    path: &Path,
    indexed: bool,
    separate_chunks: bool,
    event_payloads: &[Vec<u8>],
    trigger_payloads: &[Vec<u8>],
    events_total: u64,
    triggers_total: u64,
) {
    use mcap::{
        WriteOptions, Writer,
        records::{MessageHeader, Metadata},
    };
    use native_replay::{
        EVENT_SCHEMA, EVENT_SCHEMA_NAME, EVENT_TOPIC, TRIGGER_SCHEMA, TRIGGER_SCHEMA_NAME,
        TRIGGER_TOPIC,
    };
    use native_stream_types::mcap_contract::MESSAGE_ENCODING;

    let options = WriteOptions::new()
        .profile("")
        .library("native-replay test fixture")
        .compression(None)
        .chunk_size(Some(64 * 1024))
        .emit_summary_records(indexed)
        .emit_summary_offsets(indexed)
        .emit_message_indexes(indexed)
        .emit_chunk_indexes(indexed)
        .emit_statistics(indexed)
        .emit_metadata_indexes(indexed)
        .emit_attachment_indexes(indexed)
        .repeat_channels(indexed)
        .repeat_schemas(indexed)
        .calculate_chunk_crcs(true)
        .calculate_data_section_crc(true)
        .calculate_summary_section_crc(indexed);
    let file = std::fs::File::create(path).expect("create custom recording");
    let mut writer =
        Writer::with_options(std::io::BufWriter::new(file), options).expect("custom writer");
    let event_schema = writer
        .add_schema(EVENT_SCHEMA_NAME, MESSAGE_ENCODING, EVENT_SCHEMA)
        .expect("event schema");
    let trigger_schema = writer
        .add_schema(TRIGGER_SCHEMA_NAME, MESSAGE_ENCODING, TRIGGER_SCHEMA)
        .expect("trigger schema");
    let event_channel = writer
        .add_channel(
            event_schema,
            EVENT_TOPIC,
            MESSAGE_ENCODING,
            &std::collections::BTreeMap::new(),
        )
        .expect("event channel");
    let trigger_channel = writer
        .add_channel(
            trigger_schema,
            TRIGGER_TOPIC,
            MESSAGE_ENCODING,
            &std::collections::BTreeMap::new(),
        )
        .expect("trigger channel");
    writer
        .write_metadata(&Metadata {
            name: "bench".to_owned(),
            metadata: std::collections::BTreeMap::from([
                ("schema_version".to_owned(), "1".to_owned()),
                ("source_kind".to_owned(), "synthetic".to_owned()),
                ("sensor_width".to_owned(), "320".to_owned()),
                ("sensor_height".to_owned(), "240".to_owned()),
            ]),
        })
        .expect("bench metadata");
    writer
        .write_metadata(&Metadata {
            name: "run_stats".to_owned(),
            metadata: std::collections::BTreeMap::from([
                ("events_total".to_owned(), events_total.to_string()),
                ("triggers_total".to_owned(), triggers_total.to_string()),
                ("sensor_width".to_owned(), "320".to_owned()),
                ("sensor_height".to_owned(), "240".to_owned()),
            ]),
        })
        .expect("run stats metadata");
    let mut sequence = 0_u32;
    let write_payload = |writer: &mut Writer<std::io::BufWriter<std::fs::File>>,
                         channel_id: u16,
                         payload: &[u8],
                         sequence: &mut u32,
                         flush: bool| {
        let log_time = 1_700_000_000_000_000_000_u64 + u64::from(*sequence);
        writer
            .write_to_known_channel(
                &MessageHeader {
                    channel_id,
                    sequence: *sequence,
                    log_time,
                    publish_time: log_time,
                },
                payload,
            )
            .expect("write custom message");
        *sequence = sequence.wrapping_add(1);
        if flush {
            writer.flush().expect("flush custom chunk");
        }
    };
    for payload in trigger_payloads {
        write_payload(
            &mut writer,
            trigger_channel,
            payload,
            &mut sequence,
            separate_chunks,
        );
    }
    for payload in event_payloads {
        write_payload(
            &mut writer,
            event_channel,
            payload,
            &mut sequence,
            separate_chunks,
        );
    }
    writer.finish().expect("finish custom recording");
}

fn event_payload_with_step(base_us: u64, count: usize, step_us: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(16 + count * 10);
    payload.extend_from_slice(b"EVB1");
    payload.extend_from_slice(&(count as u32).to_le_bytes());
    payload.extend_from_slice(&base_us.to_le_bytes());
    for ordinal in 0..count {
        let delta = (ordinal as u32).saturating_mul(step_us);
        payload.extend_from_slice(&delta.to_le_bytes());
        payload.extend_from_slice(&1_u16.to_le_bytes());
        payload.extend_from_slice(&1_u16.to_le_bytes());
        payload.push((ordinal % 2) as u8);
        payload.push(0);
    }
    payload
}

#[test]
fn activity_buckets_are_accounted_in_index_byte_limits() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("activity-accounting.mcap");
    let events = 2_000_usize;
    write_custom_recording(
        &path,
        true,
        false,
        &[event_payload_with_step(0, events, 10_000)],
        &[],
        events as u64,
        0,
    );
    let mut reader = NativeReplayReader::open_with_options(
        &path,
        ReplayOptions {
            background_index: false,
            max_index_bytes: 16 * 1024,
            ..ReplayOptions::default()
        },
    )
    .expect("open lazy");
    let error = reader
        .index_now()
        .expect_err("activity buckets must count toward the index byte limit");
    let message = format!("{error}");
    assert!(
        message.contains("index") && message.contains("bytes"),
        "{message}"
    );
}

fn single_event_payload(base_us: u64, x: u16, y: u16) -> Vec<u8> {
    let mut payload = Vec::with_capacity(26);
    payload.extend_from_slice(b"EVB1");
    payload.extend_from_slice(&1_u32.to_le_bytes());
    payload.extend_from_slice(&base_us.to_le_bytes());
    payload.extend_from_slice(&0_u32.to_le_bytes());
    payload.extend_from_slice(&x.to_le_bytes());
    payload.extend_from_slice(&y.to_le_bytes());
    payload.push(0);
    payload.push(0);
    payload
}

#[test]
fn schema_mismatch_beyond_magic_is_rejected() {
    let directory = tempfile::tempdir().expect("tempdir");
    let valid = directory.path().join("valid-schema.mcap");
    fixture(&valid, 1_000, 100, 0);
    let mut corrupted = fs::read(&valid).expect("read fixture");
    let schema = find_first(&corrupted, b"EVB1:dt_us").expect("event schema");
    let last = schema + b"EVB1:dt_us:u32,x:u16,y:u16,polarity:u8,pad:u8;t_start_us:u64".len() - 1;
    corrupted[last] = b'X';
    let bad = directory.path().join("bad-schema-tail.mcap");
    fs::write(&bad, &corrupted).expect("write bad schema");
    let error = match NativeReplayReader::open(&bad) {
        Ok(_) => panic!("schema mismatch must be rejected"),
        Err(error) => error,
    };
    assert!(format!("{error}").contains("binary layout"));
}

#[test]
fn sequential_read_rejects_cross_chunk_timestamp_regression() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("cross-chunk-regression.mcap");
    write_custom_recording(
        &path,
        false,
        true,
        &[
            single_event_payload(1_000, 1, 1),
            single_event_payload(500, 2, 2),
        ],
        &[],
        2,
        0,
    );
    let mut reader = NativeReplayReader::open_with_options(
        &path,
        ReplayOptions {
            background_index: false,
            ..ReplayOptions::default()
        },
    )
    .expect("open");
    let mut buffer = batch();
    let error = loop {
        match reader.read_batch_into(&mut buffer) {
            Ok(true) => continue,
            Ok(false) => break None,
            Err(error) => break Some(error),
        }
    }
    .expect("cross-chunk regression must fail");
    assert!(format!("{error}").contains("regress across chunks"));
}

#[test]
fn sequential_completion_rejects_run_stats_count_mismatch() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("stats-mismatch.mcap");
    write_custom_recording(
        &path,
        false,
        false,
        &[
            single_event_payload(100, 1, 1),
            single_event_payload(200, 2, 2),
        ],
        &[],
        3,
        0,
    );
    let mut reader = NativeReplayReader::open_with_options(
        &path,
        ReplayOptions {
            background_index: false,
            ..ReplayOptions::default()
        },
    )
    .expect("open");
    assert_eq!(reader.info().declared_event_count, Some(3));
    let mut buffer = batch();
    let error = loop {
        match reader.read_batch_into(&mut buffer) {
            Ok(true) => continue,
            Ok(false) => break None,
            Err(error) => break Some(error),
        }
    }
    .expect("run_stats mismatch must fail");
    assert!(format!("{error}").contains("disagrees with run_stats 3"));
}

#[test]
fn seek_includes_all_messages_sharing_the_target_start_timestamp() {
    let directory = tempfile::tempdir().expect("tempdir");
    let cases = [
        ("indexed-tie.mcap", true, false),
        ("unindexed-tie.mcap", false, false),
        ("unindexed-tie-chunks.mcap", false, true),
    ];
    for (name, indexed, separate_chunks) in cases {
        let path = directory.path().join(name);
        write_custom_recording(
            &path,
            indexed,
            separate_chunks,
            &[
                single_event_payload(100, 1, 1),
                single_event_payload(100, 2, 2),
                single_event_payload(100, 3, 3),
            ],
            &[],
            3,
            0,
        );
        let mut reader = NativeReplayReader::open_with_options(
            &path,
            ReplayOptions {
                background_index: false,
                ..ReplayOptions::default()
            },
        )
        .expect("open");
        if indexed {
            reader.index_now().expect("index");
        }
        let seek = reader.seek(100).expect("seek tie");
        assert_eq!(seek.position_us, 100);
        let mut buffer = batch();
        assert!(reader.read_batch_into(&mut buffer).expect("seek batch"));
        let tied = buffer
            .events
            .iter()
            .filter(|event| event.t_us == 100)
            .count();
        assert_eq!(tied, 3, "{name}: seek={seek:?} events={:?}", buffer.events);
    }
}

fn find_first(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn first_chunk_bounds(bytes: &[u8]) -> (usize, usize) {
    let mut offset = 8_usize;
    while offset + 9 <= bytes.len() {
        let opcode = bytes[offset];
        let length = u64::from_le_bytes(
            bytes[offset + 1..offset + 9]
                .try_into()
                .expect("record length"),
        ) as usize;
        let end = offset + 9 + length;
        if opcode == 0x06 {
            return (offset, end);
        }
        offset = end;
    }
    panic!("fixture has no chunk")
}
