use std::{collections::BTreeMap, path::Path};

use mcap::{
    parse_record,
    records::Record,
    sans_io::{LinearReadEvent, LinearReader, LinearReaderOptions},
};
use native_stream_types::clock::{
    ClockAlignment, ClockAnchor, ClockAnchorSummary, ClockAnchorTracker,
};
use native_stream_types::{PiezoSample, decode_piezo_batch};

use crate::{
    CLOCK_ANCHOR_SCHEMA_NAME, CLOCK_ANCHOR_TOPIC, MAX_CLOCK_ANCHORS, MAX_PIEZO_REPLAY_SAMPLES,
    MAX_REPLAY_MESSAGES, MESSAGE_ENCODING, NativeReplayError, NativeReplayResult,
    PIEZO_SCHEMA_NAME, PIEZO_TOPIC, ReplayOptions,
    source::{SchemaSignature, SourceFile, validate_schema},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiezoReplayTimeline {
    pub samples: Vec<PiezoSample>,
    pub alignment: ClockAlignment,
}

impl PiezoReplayTimeline {
    pub fn clock_anchors(&self) -> &ClockAnchorSummary {
        self.alignment.summary()
    }
}

pub fn read_piezo_samples(path: &Path) -> NativeReplayResult<Vec<PiezoSample>> {
    read_piezo_samples_with_options(path, ReplayOptions::default(), MAX_PIEZO_REPLAY_SAMPLES)
}

pub fn read_piezo_samples_with_options(
    path: &Path,
    options: ReplayOptions,
    limit: usize,
) -> NativeReplayResult<Vec<PiezoSample>> {
    Ok(read_piezo_timeline_with_options(path, options, limit)?.samples)
}

pub fn read_piezo_timeline(path: &Path) -> NativeReplayResult<PiezoReplayTimeline> {
    read_piezo_timeline_with_options(path, ReplayOptions::default(), MAX_PIEZO_REPLAY_SAMPLES)
}

pub fn read_piezo_timeline_with_options(
    path: &Path,
    options: ReplayOptions,
    limit: usize,
) -> NativeReplayResult<PiezoReplayTimeline> {
    options.validate()?;
    let source = SourceFile::open(path)?;
    let bytes = source.bytes();
    let record_limit = options
        .max_chunk_bytes
        .max(crate::MAX_DEVICE_ATTACHMENT_BYTES)
        .max(1024);
    let reader_options = LinearReaderOptions::default()
        .with_emit_chunks(false)
        .with_prevalidate_chunk_crcs(true)
        .with_validate_data_section_crc(true)
        .with_validate_summary_section_crc(true)
        .with_record_length_limit(record_limit);
    let mut reader = LinearReader::new_with_options(reader_options);
    let mut cursor = 0_usize;
    let mut schemas = BTreeMap::<u16, (String, String, Vec<u8>)>::new();
    let mut channels = BTreeMap::<u16, String>::new();
    let mut samples = Vec::new();
    let mut anchors = Vec::new();
    let mut anchor_tracker = ClockAnchorTracker::default();
    let mut message_count = 0_u64;
    let mut last_device_us = None;
    let mut last_host_mono_ns = None;
    while let Some(event) = reader.next_event() {
        match event? {
            LinearReadEvent::ReadRequest(hint) => {
                let available = bytes.len().saturating_sub(cursor);
                let take = hint.min(available);
                if take == 0 {
                    reader.notify_read(0);
                    break;
                }
                let end = cursor.checked_add(take).ok_or_else(|| {
                    NativeReplayError::InvalidSource("piezo read cursor overflows".to_owned())
                })?;
                let chunk = bytes.get(cursor..end).ok_or_else(|| {
                    NativeReplayError::InvalidSource(
                        "piezo read chunk is outside the source".to_owned(),
                    )
                })?;
                reader.insert(take).copy_from_slice(chunk);
                cursor = end;
                reader.notify_read(take);
            }
            LinearReadEvent::Record { data, opcode } => match parse_record(opcode, data)? {
                Record::Schema { header, data } => {
                    schemas.insert(header.id, (header.name, header.encoding, data.into_owned()));
                }
                Record::Channel(channel) => {
                    let expected_schema = match channel.topic.as_str() {
                        PIEZO_TOPIC => Some(PIEZO_SCHEMA_NAME),
                        CLOCK_ANCHOR_TOPIC => Some(CLOCK_ANCHOR_SCHEMA_NAME),
                        _ => None,
                    };
                    if let Some(expected_name) = expected_schema {
                        let schema = schemas.get(&channel.schema_id).ok_or_else(|| {
                            NativeReplayError::InvalidSource(format!(
                                "channel {} references an unknown schema",
                                channel.topic
                            ))
                        })?;
                        if schema.0 != expected_name {
                            return Err(NativeReplayError::InvalidSource(format!(
                                "channel {} references schema {} instead of {expected_name}",
                                channel.topic, schema.0
                            )));
                        }
                        validate_schema(&SchemaSignature {
                            name: schema.0.clone(),
                            encoding: schema.1.clone(),
                            data: schema.2.clone(),
                        })?;
                        if channel.message_encoding != MESSAGE_ENCODING {
                            return Err(NativeReplayError::InvalidSource(format!(
                                "channel {} uses an unsupported message encoding",
                                channel.topic
                            )));
                        }
                    }
                    channels.insert(channel.id, channel.topic);
                }
                Record::Message { header, data } => {
                    message_count = message_count.saturating_add(1);
                    if message_count > MAX_REPLAY_MESSAGES as u64 {
                        return Err(NativeReplayError::LimitExceeded(format!(
                            "replay message count exceeds {MAX_REPLAY_MESSAGES}"
                        )));
                    }
                    let Some(topic) = channels.get(&header.channel_id) else {
                        return Err(NativeReplayError::InvalidSource(format!(
                            "message references unknown channel {}",
                            header.channel_id
                        )));
                    };
                    match topic.as_str() {
                        PIEZO_TOPIC => {
                            let decoded = decode_piezo_batch(&data).map_err(|source| {
                                NativeReplayError::PiezoPayload {
                                    location: "replay",
                                    chunk_ordinal: None,
                                    source,
                                }
                            })?;
                            for sample in decoded.samples {
                                if last_device_us.is_some_and(|last| sample.device_us < last)
                                    || last_host_mono_ns
                                        .is_some_and(|last| sample.host_mono_ns < last)
                                {
                                    return Err(NativeReplayError::InvalidSource(
                                        "piezo sample timestamps regress across batches".to_owned(),
                                    ));
                                }
                                if samples.len() >= limit {
                                    return Err(NativeReplayError::LimitExceeded(format!(
                                        "piezo replay exceeds {limit} samples"
                                    )));
                                }
                                last_device_us = Some(sample.device_us);
                                last_host_mono_ns = Some(sample.host_mono_ns);
                                samples.push(sample);
                            }
                        }
                        CLOCK_ANCHOR_TOPIC => {
                            let anchor = ClockAnchor::decode(&data).map_err(|source| {
                                NativeReplayError::ClockAnchorPayload {
                                    location: "replay",
                                    chunk_ordinal: None,
                                    source,
                                }
                            })?;
                            anchor_tracker.observe(anchor).map_err(|source| {
                                NativeReplayError::ClockAnchorSequence {
                                    location: "replay",
                                    chunk_ordinal: None,
                                    source,
                                }
                            })?;
                            if anchors.len() >= MAX_CLOCK_ANCHORS {
                                return Err(NativeReplayError::LimitExceeded(format!(
                                    "replay clock anchors exceed {MAX_CLOCK_ANCHORS}"
                                )));
                            }
                            anchors.push(anchor);
                        }
                        _ => {}
                    }
                }
                _ => {}
            },
        }
    }
    source.verify_unchanged()?;
    let alignment = ClockAlignment::from_anchors(anchors)
        .map_err(|source| NativeReplayError::ClockAlignment { source })?;
    Ok(PiezoReplayTimeline { samples, alignment })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use mcap::{
        Writer,
        records::{MessageHeader, Metadata},
    };
    use native_stream_types::clock::{
        ClockAlignmentStatus, ClockAnchor, ClockAnchorMethod, ClockDomain,
    };
    use native_stream_types::mcap_contract::PIEZO_LEGACY_SCHEMA;
    use native_stream_types::{PiezoBatch, encode_piezo_batch};

    use crate::{
        CLOCK_ANCHOR_SCHEMA, CLOCK_ANCHOR_SCHEMA_NAME, CLOCK_ANCHOR_TOPIC, PIEZO_SCHEMA,
        PIEZO_SCHEMA_NAME,
    };

    use super::*;

    fn camera_anchor(source_us: u64, host_monotonic_ns: u64) -> ClockAnchor {
        ClockAnchor {
            source_domain: ClockDomain::CameraSensorUs,
            method: ClockAnchorMethod::CameraBatchReceipt,
            source_us,
            host_monotonic_ns,
            host_wall_unix_ns: Some(1_700_000_000_000_000_000 + host_monotonic_ns),
        }
    }

    fn piezo_anchor(device_us: u64, host_monotonic_ns: u64) -> ClockAnchor {
        ClockAnchor {
            source_domain: ClockDomain::PiezoDeviceUs,
            method: ClockAnchorMethod::PiezoSamplePair,
            source_us: device_us,
            host_monotonic_ns,
            host_wall_unix_ns: None,
        }
    }

    fn write_clock_anchor_fixture(
        path: &Path,
        anchors: &[ClockAnchor],
        samples: Vec<PiezoSample>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        let mut writer = Writer::new(std::io::BufWriter::new(file))?;
        let piezo_schema = writer.add_schema(PIEZO_SCHEMA_NAME, MESSAGE_ENCODING, PIEZO_SCHEMA)?;
        let piezo_channel = writer.add_channel(
            piezo_schema,
            PIEZO_TOPIC,
            MESSAGE_ENCODING,
            &BTreeMap::new(),
        )?;
        let clock_schema = writer.add_schema(
            CLOCK_ANCHOR_SCHEMA_NAME,
            MESSAGE_ENCODING,
            CLOCK_ANCHOR_SCHEMA,
        )?;
        let clock_channel = writer.add_channel(
            clock_schema,
            CLOCK_ANCHOR_TOPIC,
            MESSAGE_ENCODING,
            &BTreeMap::new(),
        )?;
        writer.write_metadata(&Metadata {
            name: "bench".to_owned(),
            metadata: BTreeMap::from([("schema_version".to_owned(), "1".to_owned())]),
        })?;
        for (sequence, anchor) in anchors.iter().enumerate() {
            let payload = anchor.encode()?;
            writer.write_to_known_channel(
                &MessageHeader {
                    channel_id: clock_channel,
                    sequence: u32::try_from(sequence)?,
                    log_time: 1_000 + sequence as u64,
                    publish_time: 1_000 + sequence as u64,
                },
                &payload,
            )?;
        }
        if !samples.is_empty() {
            let payload = encode_piezo_batch(&PiezoBatch { samples })?;
            writer.write_to_known_channel(
                &MessageHeader {
                    channel_id: piezo_channel,
                    sequence: 0,
                    log_time: 2_000,
                    publish_time: 2_000,
                },
                &payload,
            )?;
        }
        writer.finish()?;
        Ok(())
    }

    fn write_piezo_fixture(
        path: &Path,
        samples: Vec<PiezoSample>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        write_piezo_fixture_with_schema(path, samples, PIEZO_SCHEMA)
    }

    fn write_piezo_fixture_with_schema(
        path: &Path,
        samples: Vec<PiezoSample>,
        schema_data: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        let mut writer = Writer::new(std::io::BufWriter::new(file))?;
        let schema = writer.add_schema(PIEZO_SCHEMA_NAME, "speckle-bin-v1", schema_data)?;
        let channel =
            writer.add_channel(schema, PIEZO_TOPIC, "speckle-bin-v1", &BTreeMap::new())?;
        writer.write_metadata(&Metadata {
            name: "bench".to_owned(),
            metadata: BTreeMap::from([("schema_version".to_owned(), "1".to_owned())]),
        })?;
        let payload = encode_piezo_batch(&PiezoBatch { samples })?;
        writer.write_to_known_channel(
            &MessageHeader {
                channel_id: channel,
                sequence: 0,
                log_time: 1_000,
                publish_time: 1_000,
            },
            &payload,
        )?;
        writer.finish()?;
        Ok(())
    }

    #[test]
    fn piezo_scan_rejects_limit_plus_one_and_accepts_exact_limit()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("piezo-limit.mcap");
        write_piezo_fixture(
            &path,
            vec![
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
            ],
        )?;
        let samples = read_piezo_samples_with_limit(&path, 2)?;
        assert_eq!(samples.len(), 2);
        let error = match read_piezo_samples_with_limit(&path, 1) {
            Ok(_) => return Err(std::io::Error::other("limit plus one must be rejected").into()),
            Err(error) => error,
        };
        match error {
            NativeReplayError::LimitExceeded(message) => {
                assert!(message.contains("piezo replay exceeds 1 samples"));
            }
            other => {
                return Err(std::io::Error::other(format!(
                    "unexpected piezo replay error: {other}"
                ))
                .into());
            }
        }
        Ok(())
    }

    #[test]
    fn piezo_timeline_accepts_legacy_piezo_schema_description()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("legacy-piezo.mcap");
        write_piezo_fixture_with_schema(
            &path,
            vec![PiezoSample {
                device_us: 1_000,
                raw: 400,
                host_mono_ns: 9_000_000_000,
            }],
            PIEZO_LEGACY_SCHEMA,
        )?;
        let timeline = read_piezo_timeline(&path)?;
        assert_eq!(timeline.samples.len(), 1);
        assert_eq!(timeline.samples.first().map(|sample| sample.raw), Some(400));
        assert_eq!(
            timeline.clock_anchors().alignment_status(),
            ClockAlignmentStatus::Unanchored
        );
        Ok(())
    }

    #[test]
    fn piezo_timeline_reports_explicit_alignment_only_from_shared_anchors()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let unanchored_path = directory.path().join("unanchored.mcap");
        write_piezo_fixture(
            &unanchored_path,
            vec![PiezoSample {
                device_us: 1_000,
                raw: 400,
                host_mono_ns: 9_000_000_000,
            }],
        )?;
        let unanchored = read_piezo_timeline(&unanchored_path)?;
        assert_eq!(unanchored.samples.len(), 1);
        assert_eq!(
            unanchored.clock_anchors().alignment_status(),
            ClockAlignmentStatus::Unanchored
        );
        assert_eq!(unanchored.clock_anchors().count, 0);
        assert!(
            unanchored
                .alignment
                .map_piezo_device_to_camera_sensor(1_000)
                .is_none()
        );

        let aligned_path = directory.path().join("aligned.mcap");
        let anchors = [
            camera_anchor(1_000_000, 100_000_000),
            camera_anchor(2_000_000, 200_000_000),
            piezo_anchor(0, 100_000_000),
            piezo_anchor(500_000, 200_000_000),
        ];
        let samples = vec![
            PiezoSample {
                device_us: 250_000,
                raw: 400,
                host_mono_ns: 150_000_000,
            },
            PiezoSample {
                device_us: 500_000,
                raw: 401,
                host_mono_ns: 200_000_000,
            },
        ];
        write_clock_anchor_fixture(&aligned_path, &anchors, samples)?;
        let timeline = read_piezo_timeline(&aligned_path)?;
        assert_eq!(timeline.samples.len(), 2);
        assert_eq!(timeline.clock_anchors().count, 4);
        assert_eq!(timeline.clock_anchors().camera_count, 2);
        assert_eq!(timeline.clock_anchors().piezo_count, 2);
        assert_eq!(
            timeline.clock_anchors().alignment_status(),
            ClockAlignmentStatus::CrossModal
        );
        let mapped = timeline
            .alignment
            .map_piezo_device_to_camera_sensor(250_000)
            .ok_or_else(|| std::io::Error::other("expected aligned piezo sample"))?;
        assert!((mapped.host_monotonic_ns - 150_000_000.0).abs() < 1e-6);
        assert!((mapped.camera_sensor_us - 1_500_000.0).abs() < 1e-6);
        assert!(
            timeline
                .alignment
                .map_piezo_device_to_camera_sensor(500_001)
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn piezo_timeline_rejects_invalid_anchor_payload_and_regressing_order()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let malformed_path = directory.path().join("malformed-anchor.mcap");
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&malformed_path)?;
        let mut writer = Writer::new(std::io::BufWriter::new(file))?;
        let schema = writer.add_schema(
            CLOCK_ANCHOR_SCHEMA_NAME,
            MESSAGE_ENCODING,
            CLOCK_ANCHOR_SCHEMA,
        )?;
        let channel = writer.add_channel(
            schema,
            CLOCK_ANCHOR_TOPIC,
            MESSAGE_ENCODING,
            &BTreeMap::new(),
        )?;
        writer.write_to_known_channel(
            &MessageHeader {
                channel_id: channel,
                sequence: 0,
                log_time: 1,
                publish_time: 1,
            },
            &[1_u8; 31],
        )?;
        writer.finish()?;
        let error = match read_piezo_timeline(&malformed_path) {
            Ok(_) => return Err(std::io::Error::other("malformed anchor must fail").into()),
            Err(error) => error,
        };
        match error {
            NativeReplayError::ClockAnchorPayload { source, .. } => {
                assert!(matches!(
                    source,
                    native_stream_types::clock::ClockAnchorError::InvalidLength { .. }
                ));
            }
            other => {
                return Err(std::io::Error::other(format!(
                    "unexpected malformed anchor error: {other}"
                ))
                .into());
            }
        }

        let regressing_path = directory.path().join("regressing-anchor.mcap");
        write_clock_anchor_fixture(
            &regressing_path,
            &[
                camera_anchor(2_000, 200_000_000),
                camera_anchor(1_000, 100_000_000),
            ],
            Vec::new(),
        )?;
        let error = match read_piezo_timeline(&regressing_path) {
            Ok(_) => return Err(std::io::Error::other("regressing anchor must fail").into()),
            Err(error) => error,
        };
        match error {
            NativeReplayError::ClockAnchorSequence { source, .. } => {
                assert!(matches!(
                    source,
                    native_stream_types::clock::ClockAnchorSequenceError::SourceRegression { .. }
                ));
            }
            other => {
                return Err(std::io::Error::other(format!(
                    "unexpected regressing anchor error: {other}"
                ))
                .into());
            }
        }
        Ok(())
    }

    fn read_piezo_samples_with_limit(
        path: &Path,
        limit: usize,
    ) -> NativeReplayResult<Vec<PiezoSample>> {
        read_piezo_samples_with_options(path, ReplayOptions::default(), limit)
    }
}
