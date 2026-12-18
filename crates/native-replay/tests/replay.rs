use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

use native_replay::{
    NativeReplayError, NativeReplayReader, ReplayIndexPhase, ReplayOptions, SeekStrategy,
    fixture::{FixtureConfig, write_fixture, write_fixture_with_piezo_messages},
};
use native_stream_types::NativeBatch;

fn require_error<T>(
    result: Result<T, NativeReplayError>,
    context: &str,
) -> Result<NativeReplayError, Box<dyn std::error::Error>> {
    match result {
        Ok(_) => Err(format!("{context}: expected an error").into()),
        Err(error) => Ok(error),
    }
}

fn expect_invalid_source(
    error: NativeReplayError,
    context: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    match error {
        NativeReplayError::InvalidSource(message) => Ok(message),
        other => Err(format!("{context}: expected invalid replay source, got {other}").into()),
    }
}

fn set_byte(
    bytes: &mut [u8],
    offset: usize,
    value: u8,
) -> Result<(), Box<dyn std::error::Error>> {
    let byte = bytes
        .get_mut(offset)
        .ok_or_else(|| format!("byte offset {offset} is outside the file"))?;
    *byte = value;
    Ok(())
}

fn flip_byte(bytes: &mut [u8], offset: usize) -> Result<(), Box<dyn std::error::Error>> {
    let byte = bytes
        .get_mut(offset)
        .ok_or_else(|| format!("byte offset {offset} is outside the file"))?;
    *byte ^= 0xff;
    Ok(())
}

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
) -> Result<native_replay::fixture::FixtureReport, NativeReplayError> {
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
    write_fixture(path, &config)
}

#[test]
fn fixture_configuration_preserves_uint16_sensor_geometry_bounds()
-> Result<(), Box<dyn std::error::Error>> {
    let mut config = FixtureConfig::DEFAULT;
    config.width = 65_535;
    config.height = 1;
    config.validate()?;
    for (width, height) in [(0, 1), (1, 0), (65_536, 1), (1, 65_536)] {
        config.width = width;
        config.height = height;
        match config.validate() {
            Ok(()) => {
                return Err(format!(
                    "{width}x{height} must stay outside the uint16 sensor bounds"
                )
                .into());
            }
            Err(NativeReplayError::Geometry { context, source }) => {
                assert_eq!(context, "fixture");
                if width == 0 || height == 0 {
                    assert!(matches!(
                        source,
                        native_stream_types::SensorGeometryError::ZeroDimension {
                            width: source_width,
                            height: source_height,
                        } if source_width == width && source_height == height
                    ));
                } else {
                    assert!(matches!(
                        source,
                        native_stream_types::SensorGeometryError::EdgeExceeded {
                            width: source_width,
                            height: source_height,
                            ..
                        } if source_width == width && source_height == height
                    ));
                }
            }
            Err(error) => {
                return Err(format!(
                    "{width}x{height} produced an unexpected replay error: {error}"
                )
                .into());
            }
        }
    }
    Ok(())
}

#[test]
fn reads_exact_counts_and_preserves_ordering() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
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
        write_fixture(&path, &config)?
    };
    let options = ReplayOptions {
        max_events_per_batch: 512,
        max_triggers_per_batch: 64,
        max_batch_span_us: 10_000,
        background_index: false,
        ..ReplayOptions::default()
    };
    let mut reader = NativeReplayReader::open_with_options(&path, options)?;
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
    reader.index_now()?;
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
    while reader.read_batch_into(&mut buffer)? {
        assert!(!buffer.events.is_empty() || !buffer.triggers.is_empty());
        assert!(buffer.events.len() <= options.max_events_per_batch);
        assert!(buffer.triggers.len() <= options.max_triggers_per_batch);
        assert!(buffer.sensor_clock_us >= previous_batch_us);
        previous_batch_us = buffer.sensor_clock_us;
        assert!(
            buffer
                .events
                .windows(2)
                .all(|pair| match pair {
                    [first, second] => first.t_us <= second.t_us,
                    _ => false,
                })
        );
        assert!(
            buffer
                .triggers
                .windows(2)
                .all(|pair| match pair {
                    [first, second] => first.t_us <= second.t_us,
                    _ => false,
                })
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
    Ok(())
}

#[test]
fn activity_bins_follow_exact_event_timestamps() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("activity.mcap");
    fixture(&path, 20_000, 1_000, 0)?;
    let mut reader = NativeReplayReader::open_with_options(
        &path,
        ReplayOptions {
            background_index: false,
            ..ReplayOptions::default()
        },
    )?;
    assert!(reader.info().activity_on.is_empty());
    reader.index_now()?;
    let info = reader.info();
    assert_eq!(info.activity_on.len(), 256);
    assert_eq!(info.activity_off.len(), 256);
    assert_eq!(info.activity_on.first().copied(), Some(5_000));
    assert_eq!(info.activity_on.get(128).copied(), Some(5_000));
    assert_eq!(info.activity_off.first().copied(), Some(5_000));
    assert_eq!(info.activity_off.get(128).copied(), Some(5_000));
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
    Ok(())
}

#[test]
fn seek_boundaries_cover_start_middle_and_end() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("seek.mcap");
    fixture(&path, 1_000, 100, 0)?;
    let mut reader = NativeReplayReader::open(&path)?;
    reader.index_now()?;
    let mut buffer = batch();
    let start = reader.seek(0)?;
    assert_eq!(start.position_us, 0);
    assert_eq!(start.message_start_us, 0);
    assert!(reader.read_batch_into(&mut buffer)?);
    assert_eq!(buffer.events.first().map(|event| event.t_us), Some(0));
    let targets = reader.step_targets(250);
    assert_eq!(targets.previous_us, Some(199));
    assert_eq!(targets.next_us, Some(299));
    let middle = reader.seek(250)?;
    assert_eq!(middle.position_us, 250);
    assert!(middle.message_start_us <= 250 && 250 <= middle.message_end_us);
    assert!(reader.read_batch_into(&mut buffer)?);
    assert!(buffer.events.first().map(|event| event.t_us) <= Some(250));
    assert!(buffer.events.iter().any(|event| event.t_us == 250));
    let nested = reader.seek(120)?;
    assert!(
        nested.message_start_us <= 120 && 120 <= nested.message_end_us,
        "{nested:?}"
    );
    let end = reader.seek(u64::MAX)?;
    assert!(end.clamped);
    assert_eq!(end.position_us, 999);
    assert!(end.message_start_us <= 999 && 999 <= end.message_end_us);
    assert!(reader.read_batch_into(&mut buffer)?);
    assert_eq!(buffer.events.last().map(|event| event.t_us), Some(999));
    Ok(())
}

#[test]
fn seek_clamps_below_a_shifted_sensor_range() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("shifted.mcap");
    fixture(&path, 500, 50, 20_000)?;
    let mut reader = NativeReplayReader::open(&path)?;
    let result = reader.seek(0)?;
    assert!(result.clamped);
    assert_eq!(result.position_us, 20_000);
    assert_eq!(result.message_start_us, 20_000);
    assert_eq!(reader.info().sensor_start_us, 20_000);
    Ok(())
}

#[test]
fn malformed_and_truncated_sources_are_rejected() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let valid = directory.path().join("valid.mcap");
    fixture(&valid, 1_000, 100, 0)?;
    let bytes = fs::read(&valid)?;
    let empty = directory.path().join("empty.mcap");
    fs::write(&empty, b"")?;
    let error = require_error(NativeReplayReader::open(&empty), "empty MCAP")?;
    assert!(matches!(&error, NativeReplayError::Mcap(_)), "{error}");
    let truncated = directory.path().join("truncated.mcap");
    fs::write(
        &truncated,
        bytes.get(..bytes.len() / 2).ok_or("fixture is too short")?,
    )?;
    let error = require_error(NativeReplayReader::open(&truncated), "truncated MCAP")?;
    assert!(matches!(&error, NativeReplayError::Mcap(_)), "{error}");
    let bad_magic = directory.path().join("bad-magic.mcap");
    let mut corrupted = bytes.clone();
    set_byte(&mut corrupted, 0, 0)?;
    fs::write(&bad_magic, &corrupted)?;
    let error = require_error(NativeReplayReader::open(&bad_magic), "bad MCAP magic")?;
    assert!(matches!(&error, NativeReplayError::Mcap(_)), "{error}");
    let bad_payload = directory.path().join("bad-payload.mcap");
    let mut corrupted = bytes.clone();
    let (_, chunk_end) = first_chunk_bounds(&corrupted)?;
    flip_byte(
        &mut corrupted,
        chunk_end.checked_sub(1).ok_or("chunk end is empty")?,
    )?;
    fs::write(&bad_payload, &corrupted)?;
    let error = require_error(NativeReplayReader::open(&bad_payload), "corrupt chunk")?;
    assert!(matches!(&error, NativeReplayError::Mcap(_)), "{error}");
    let bad_schema = directory.path().join("bad-schema.mcap");
    let mut corrupted = bytes;
    let schema = find_first(&corrupted, b"EVB1:dt_us").ok_or("event schema is missing")?;
    set_byte(&mut corrupted, schema, b'X')?;
    fs::write(&bad_schema, &corrupted)?;
    let error = require_error(NativeReplayReader::open(&bad_schema), "bad schema")?;
    let message = expect_invalid_source(error, "bad schema")?;
    assert!(message.contains("binary layout"), "{message}");
    Ok(())
}

#[test]
fn source_identity_is_checked_after_open() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("identity.mcap");
    fixture(&path, 1_000, 100, 0)?;
    let reader = NativeReplayReader::open(&path)?;
    let identity = reader.source_identity();
    assert_eq!(identity.size, fs::metadata(&path)?.len());
    let mut file = OpenOptions::new().append(true).open(&path)?;
    file.write_all(b"mutation")?;
    let error = require_error(reader.verify_source_unchanged(), "source mutation")?;
    assert!(matches!(&error, NativeReplayError::SourceChanged), "{error}");
    Ok(())
}

#[test]
fn batch_limits_bound_every_batch() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("bounded.mcap");
    let report = fixture(&path, 1_000, 100, 0)?;
    let options = ReplayOptions {
        max_events_per_batch: 17,
        max_triggers_per_batch: 1,
        max_batch_span_us: u64::MAX,
        ..ReplayOptions::default()
    };
    let mut reader = NativeReplayReader::open_with_options(&path, options)?;
    let mut buffer = batch();
    let mut events = 0_u64;
    let mut triggers = 0_u64;
    while reader.read_batch_into(&mut buffer)? {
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
        let error = require_error(
            NativeReplayReader::open_with_options(&path, options),
            "invalid batch limit",
        )?;
        assert!(
            matches!(&error, NativeReplayError::InvalidOption(_)),
            "{invalid}: {error}"
        );
    }
    Ok(())
}

#[test]
fn unindexed_sources_use_the_sequential_fallback() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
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
    let report = write_fixture(&path, &config)?;
    let mut reader = NativeReplayReader::open(&path)?;
    assert_eq!(reader.info().seek_strategy, SeekStrategy::SequentialScan);
    let mut buffer = batch();
    let mut events = 0_u64;
    let mut triggers = 0_u64;
    while reader.read_batch_into(&mut buffer)? {
        events += buffer.events.len() as u64;
        triggers += buffer.triggers.len() as u64;
    }
    assert_eq!(events, report.events);
    assert_eq!(triggers, report.triggers);
    let seek = reader.seek(1_234)?;
    assert!(seek.message_start_us <= 1_234 && 1_234 <= seek.message_end_us);
    assert!(reader.read_batch_into(&mut buffer)?);
    assert!(buffer.events.iter().any(|event| event.t_us == 1_234));
    Ok(())
}

#[test]
fn chunk_index_without_message_indexes_still_seeks() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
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
    let report = write_fixture(&path, &config)?;
    let mut reader = NativeReplayReader::open(&path)?;
    assert_eq!(reader.info().seek_strategy, SeekStrategy::ChunkIndex);
    let mut buffer = batch();
    let mut count = 0_u64;
    while reader.read_batch_into(&mut buffer)? {
        count += buffer.events.len() as u64;
    }
    assert_eq!(count, report.events);
    let seek = reader.seek(777)?;
    assert!(seek.message_start_us <= 777 && 777 <= seek.message_end_us);
    assert!(reader.read_batch_into(&mut buffer)?);
    Ok(())
}

#[test]
fn open_does_not_decode_the_data_section_body() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("middle-corrupt.mcap");
    fixture(&path, 200_000, 1_000, 0)?;
    let mut bytes = fs::read(&path)?;
    let chunks = chunk_bounds(&bytes)?;
    assert!(chunks.len() > 4);
    let (_, end) = chunks
        .get(chunks.len() / 2)
        .copied()
        .ok_or("fixture has no middle chunk")?;
    flip_byte(
        &mut bytes,
        end.checked_sub(1).ok_or("chunk end is empty")?,
    )?;
    fs::write(&path, &bytes)?;
    let options = ReplayOptions {
        background_index: false,
        max_chunk_bytes: 8 * 1024 * 1024,
        ..ReplayOptions::default()
    };
    let mut reader = NativeReplayReader::open_with_options(&path, options)?;
    assert!(!reader.info().index_state.is_complete());
    let error = require_error(
        reader.index_now(),
        "corrupt chunk must fail indexing",
    )?;
    assert!(matches!(&error, NativeReplayError::InvalidSource(_)), "{error}");
    assert!(error.to_string().contains("replay"));
    assert!(reader.info().index_state.is_failed());
    Ok(())
}

fn chunk_bounds(bytes: &[u8]) -> Result<Vec<(usize, usize)>, Box<dyn std::error::Error>> {
    let mut chunks = Vec::new();
    let mut offset = 8_usize;
    while let Some(remaining) = bytes.get(offset..) {
        let Some(&[opcode, b1, b2, b3, b4, b5, b6, b7, b8]) = remaining.get(..9) else {
            break;
        };
        let length = usize::try_from(u64::from_le_bytes([b1, b2, b3, b4, b5, b6, b7, b8]))?;
        let Some(end) = offset
            .checked_add(9)
            .and_then(|value| value.checked_add(length))
        else {
            break;
        };
        if end > bytes.len() {
            break;
        }
        if opcode == 0x06 {
            chunks.push((offset, end));
        }
        offset = end;
    }
    Ok(chunks)
}

#[test]
fn open_work_is_bounded_independently_of_data_section_size()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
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
    )?;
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
    )?;
    let options = ReplayOptions {
        background_index: false,
        ..ReplayOptions::default()
    };
    let small_reader = NativeReplayReader::open_with_options(&small_path, options)?;
    let large_reader = NativeReplayReader::open_with_options(&large_path, options)?;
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
    Ok(())
}

#[test]
fn lazy_open_plays_and_seeks_exactly_before_and_after_indexing()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("lazy.mcap");
    let report = fixture(&path, 100_000, 1_000, 0)?;
    let options = ReplayOptions {
        background_index: false,
        ..ReplayOptions::default()
    };
    let mut reader = NativeReplayReader::open_with_options(&path, options)?;
    assert_eq!(reader.info().index_state.phase(), ReplayIndexPhase::Pending);
    assert!(reader.info().activity_on.is_empty());
    let lazy_targets = reader.step_targets(50_000);
    assert!(lazy_targets.previous_us.is_some_and(|value| value < 50_000));
    assert!(lazy_targets.next_us.is_some_and(|value| value > 50_000));
    let mut buffer = batch();
    let mut events = 0_u64;
    while reader.read_batch_into(&mut buffer)? {
        events += buffer.events.len() as u64;
    }
    assert_eq!(events, report.events);
    let target = 43_210_u64;
    let lazy_seek = reader.seek(target)?;
    assert!(lazy_seek.message_start_us <= target && target <= lazy_seek.message_end_us);
    assert!(reader.read_batch_into(&mut buffer)?);
    let lazy_first = buffer.events.first().map(|event| event.t_us);
    assert!(lazy_first.is_some_and(|event| event <= target));
    assert!(buffer.events.iter().any(|event| event.t_us == target));
    reader.index_now()?;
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
    let indexed_seek = reader.seek(target)?;
    assert!(indexed_seek.message_start_us <= target && target <= indexed_seek.message_end_us);
    assert!(reader.read_batch_into(&mut buffer)?);
    assert_eq!(buffer.events.first().map(|event| event.t_us), lazy_first);
    assert!(buffer.events.iter().any(|event| event.t_us == target));
    Ok(())
}

#[test]
fn background_index_reaches_complete_without_blocking_open()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("background.mcap");
    let report = fixture(&path, 100_000, 1_000, 0)?;
    let mut reader = NativeReplayReader::open(&path)?;
    assert!(!reader.info().index_state.is_complete());
    reader.index_now()?;
    let info = reader.info();
    assert!(info.index_state.is_complete());
    assert!(info.activity_complete);
    assert_eq!(info.indexed_event_count, report.events);
    assert_eq!(info.indexed_trigger_count, report.triggers);
    assert_eq!(info.activity_on.len(), 256);
    Ok(())
}

#[test]
fn unindexed_seek_does_not_start_before_the_target_message()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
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
    )?;
    assert_eq!(report.events, 4_000);
    let mut reader = NativeReplayReader::open(&path)?;
    let seek = reader.seek(3_000)?;
    let mut buffer = batch();
    assert!(reader.read_batch_into(&mut buffer)?);
    assert!(
        buffer.sensor_clock_us >= 3_000,
        "seek={seek:?} first_event={:?} first_trigger={:?} clock={}",
        buffer.events.first().map(|event| event.t_us),
        buffer.triggers.first().map(|trigger| trigger.t_us),
        buffer.sensor_clock_us
    );
    Ok(())
}

#[test]
fn piezo_samples_scan_returns_only_piezo_channel_samples()
-> Result<(), Box<dyn std::error::Error>> {
    use std::collections::BTreeMap;

    use mcap::{
        Writer,
        records::{MessageHeader, Metadata},
    };
    use native_replay::{PIEZO_SCHEMA, PIEZO_SCHEMA_NAME, PIEZO_TOPIC, read_piezo_samples};
    use native_stream_types::{PiezoBatch, PiezoSample, encode_piezo_batch};

    let directory = tempfile::tempdir()?;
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
            .open(&path)?;
        let mut writer = Writer::new(std::io::BufWriter::new(file))?;
        let schema = writer.add_schema(PIEZO_SCHEMA_NAME, "speckle-bin-v1", PIEZO_SCHEMA)?;
        let channel = writer.add_channel(schema, PIEZO_TOPIC, "speckle-bin-v1", &BTreeMap::new())?;
        writer.write_metadata(&Metadata {
            name: "bench".to_owned(),
            metadata: BTreeMap::from([("schema_version".to_owned(), "1".to_owned())]),
        })?;
        let payload = encode_piezo_batch(&PiezoBatch {
            samples: expected.clone(),
        })?;
        writer.write_to_known_channel(
            &MessageHeader {
                channel_id: channel,
                sequence: 0,
                log_time: 9_000_000_000,
                publish_time: 9_000_000_000,
            },
            &payload,
        )?;
        writer.finish()?;
    }
    assert_eq!(read_piezo_samples(&path)?, expected);
    Ok(())
}

#[test]
fn reads_recording_with_piezo_channel() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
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
    )?;
    assert_eq!(report.piezo_messages, 8);
    let mut reader = NativeReplayReader::open(&path)?;
    let counters = native_replay::read_all_batches(&mut reader, |_| Ok(()))?;
    assert_eq!(counters.events, report.events);
    assert_eq!(native_replay::read_piezo_samples(&path)?.len(), 8);
    Ok(())
}

fn write_custom_recording(
    path: &Path,
    indexed: bool,
    separate_chunks: bool,
    event_payloads: &[Vec<u8>],
    trigger_payloads: &[Vec<u8>],
    events_total: u64,
    triggers_total: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    use mcap::{WriteOptions, Writer, records::Metadata};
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
    let file = std::fs::File::create(path)?;
    let mut writer = Writer::with_options(std::io::BufWriter::new(file), options)?;
    let event_schema = writer.add_schema(EVENT_SCHEMA_NAME, MESSAGE_ENCODING, EVENT_SCHEMA)?;
    let trigger_schema =
        writer.add_schema(TRIGGER_SCHEMA_NAME, MESSAGE_ENCODING, TRIGGER_SCHEMA)?;
    let event_channel = writer.add_channel(
        event_schema,
        EVENT_TOPIC,
        MESSAGE_ENCODING,
        &std::collections::BTreeMap::new(),
    )?;
    let trigger_channel = writer.add_channel(
        trigger_schema,
        TRIGGER_TOPIC,
        MESSAGE_ENCODING,
        &std::collections::BTreeMap::new(),
    )?;
    writer.write_metadata(&Metadata {
        name: "bench".to_owned(),
        metadata: std::collections::BTreeMap::from([
            ("schema_version".to_owned(), "1".to_owned()),
            ("source_kind".to_owned(), "synthetic".to_owned()),
            ("sensor_width".to_owned(), "320".to_owned()),
            ("sensor_height".to_owned(), "240".to_owned()),
        ]),
    })?;
    writer.write_metadata(&Metadata {
        name: "run_stats".to_owned(),
        metadata: std::collections::BTreeMap::from([
            ("events_total".to_owned(), events_total.to_string()),
            ("triggers_total".to_owned(), triggers_total.to_string()),
            ("sensor_width".to_owned(), "320".to_owned()),
            ("sensor_height".to_owned(), "240".to_owned()),
        ]),
    })?;
    let mut sequence = 0_u32;
    for payload in trigger_payloads {
        write_custom_payload(
            &mut writer,
            trigger_channel,
            payload,
            &mut sequence,
            separate_chunks,
        )?;
    }
    for payload in event_payloads {
        write_custom_payload(
            &mut writer,
            event_channel,
            payload,
            &mut sequence,
            separate_chunks,
        )?;
    }
    writer.finish()?;
    Ok(())
}

fn write_custom_payload(
    writer: &mut mcap::Writer<std::io::BufWriter<std::fs::File>>,
    channel_id: u16,
    payload: &[u8],
    sequence: &mut u32,
    flush: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let log_time = 1_700_000_000_000_000_000_u64 + u64::from(*sequence);
    writer.write_to_known_channel(
        &mcap::records::MessageHeader {
            channel_id,
            sequence: *sequence,
            log_time,
            publish_time: log_time,
        },
        payload,
    )?;
    *sequence = sequence.wrapping_add(1);
    if flush {
        writer.flush()?;
    }
    Ok(())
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
fn activity_buckets_are_accounted_in_index_byte_limits()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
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
    )?;
    let mut reader = NativeReplayReader::open_with_options(
        &path,
        ReplayOptions {
            background_index: false,
            max_index_bytes: 16 * 1024,
            ..ReplayOptions::default()
        },
    )?;
    let error = require_error(
        reader.index_now(),
        "activity buckets must count toward the index byte limit",
    )?;
    let message = expect_invalid_source(error, "index byte limit")?;
    assert!(
        message.contains("index") && message.contains("bytes"),
        "{message}"
    );
    Ok(())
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
fn schema_mismatch_beyond_magic_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let valid = directory.path().join("valid-schema.mcap");
    fixture(&valid, 1_000, 100, 0)?;
    let mut corrupted = fs::read(&valid)?;
    let schema = find_first(&corrupted, b"EVB1:dt_us").ok_or("event schema is missing")?;
    let schema_end = schema
        .checked_add(b"EVB1:dt_us:u32,x:u16,y:u16,polarity:u8,pad:u8;t_start_us:u64".len())
        .ok_or("schema end overflows")?;
    let last = schema_end.checked_sub(1).ok_or("schema is empty")?;
    set_byte(&mut corrupted, last, b'X')?;
    let bad = directory.path().join("bad-schema-tail.mcap");
    fs::write(&bad, &corrupted)?;
    let error = require_error(
        NativeReplayReader::open(&bad),
        "schema mismatch must be rejected",
    )?;
    let message = expect_invalid_source(error, "schema mismatch")?;
    assert!(message.contains("binary layout"), "{message}");
    Ok(())
}

#[test]
fn sequential_read_rejects_cross_chunk_timestamp_regression()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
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
    )?;
    let mut reader = NativeReplayReader::open_with_options(
        &path,
        ReplayOptions {
            background_index: false,
            ..ReplayOptions::default()
        },
    )?;
    let mut buffer = batch();
    let error = loop {
        match reader.read_batch_into(&mut buffer) {
            Ok(true) => continue,
            Ok(false) => return Err("cross-chunk regression must fail".into()),
            Err(error) => break error,
        }
    };
    let message = expect_invalid_source(error, "cross-chunk regression")?;
    assert!(message.contains("regress across chunks"), "{message}");
    Ok(())
}

#[test]
fn sequential_completion_rejects_run_stats_count_mismatch()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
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
    )?;
    let mut reader = NativeReplayReader::open_with_options(
        &path,
        ReplayOptions {
            background_index: false,
            ..ReplayOptions::default()
        },
    )?;
    assert_eq!(reader.info().declared_event_count, Some(3));
    let mut buffer = batch();
    let error = loop {
        match reader.read_batch_into(&mut buffer) {
            Ok(true) => continue,
            Ok(false) => return Err("run_stats mismatch must fail".into()),
            Err(error) => break error,
        }
    };
    let message = expect_invalid_source(error, "run_stats mismatch")?;
    assert!(message.contains("disagrees with run_stats 3"), "{message}");
    Ok(())
}

#[test]
fn seek_includes_all_messages_sharing_the_target_start_timestamp()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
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
        )?;
        let mut reader = NativeReplayReader::open_with_options(
            &path,
            ReplayOptions {
                background_index: false,
                ..ReplayOptions::default()
            },
        )?;
        if indexed {
            reader.index_now()?;
        }
        let seek = reader.seek(100)?;
        assert_eq!(seek.position_us, 100);
        let mut buffer = batch();
        assert!(reader.read_batch_into(&mut buffer)?);
        let tied = buffer
            .events
            .iter()
            .filter(|event| event.t_us == 100)
            .count();
        assert_eq!(tied, 3, "{name}: seek={seek:?} events={:?}", buffer.events);
    }
    Ok(())
}

fn find_first(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn first_chunk_bounds(bytes: &[u8]) -> Result<(usize, usize), Box<dyn std::error::Error>> {
    let (offset, end) = chunk_bounds(bytes)?
        .into_iter()
        .next()
        .ok_or("fixture has no chunk")?;
    Ok((offset, end))
}
