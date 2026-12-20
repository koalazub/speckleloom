use std::{collections::BTreeMap, path::Path};

use mcap::{
    parse_record,
    records::Record,
    sans_io::{LinearReadEvent, LinearReader, LinearReaderOptions},
};
use native_stream_types::clock::{
    ClockAlignment, ClockAnchor, ClockAnchorSummary, ClockAnchorTracker,
};
use native_stream_types::{LvdtChannel, LvdtReplaySample, decode_lvdt_batch};

use crate::{
    CLOCK_ANCHOR_SCHEMA_NAME, CLOCK_ANCHOR_TOPIC, LVDT_SCHEMA_NAME, LVDT_TOPIC, MAX_CLOCK_ANCHORS,
    MAX_LVDT_REPLAY_SAMPLES, MAX_REPLAY_MESSAGES, MESSAGE_ENCODING, NativeReplayError,
    NativeReplayResult, ReplayOptions,
    source::{SchemaSignature, SourceFile, validate_schema},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LvdtReplayTimeline {
    pub channel: Option<LvdtChannel>,
    pub samples: Vec<LvdtReplaySample>,
    pub alignment: ClockAlignment,
    pub source_sample_count: u64,
    pub unanchored_sample_count: u64,
}

impl LvdtReplayTimeline {
    pub fn clock_anchors(&self) -> &ClockAnchorSummary {
        self.alignment.summary()
    }
}

pub fn read_lvdt_timeline(path: &Path) -> NativeReplayResult<LvdtReplayTimeline> {
    read_lvdt_timeline_with_options(path, ReplayOptions::default(), MAX_LVDT_REPLAY_SAMPLES)
}

pub fn read_lvdt_timeline_with_options(
    path: &Path,
    options: ReplayOptions,
    limit: usize,
) -> NativeReplayResult<LvdtReplayTimeline> {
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
    let mut last_host_mono_ns = None;
    let mut source_sample_count = 0_u64;
    let mut lvdt_channel_seen = false;
    let mut lvdt_channel = None;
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
                    NativeReplayError::InvalidSource("LVDT read cursor overflows".to_owned())
                })?;
                let chunk = bytes.get(cursor..end).ok_or_else(|| {
                    NativeReplayError::InvalidSource(
                        "LVDT read chunk is outside the source".to_owned(),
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
                        LVDT_TOPIC => Some(LVDT_SCHEMA_NAME),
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
                        if channel.topic == LVDT_TOPIC {
                            lvdt_channel_seen = true;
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
                        LVDT_TOPIC => {
                            let decoded = decode_lvdt_batch(&data).map_err(|source| {
                                NativeReplayError::LvdtPayload {
                                    location: "replay",
                                    chunk_ordinal: None,
                                    source,
                                }
                            })?;
                            if !decoded.samples.is_empty() {
                                match lvdt_channel {
                                    Some(first) if first != decoded.channel => {
                                        return Err(NativeReplayError::LvdtChannelMismatch {
                                            first,
                                            received: decoded.channel,
                                        });
                                    }
                                    Some(_) => {}
                                    None => lvdt_channel = Some(decoded.channel),
                                }
                            }
                            for sample in decoded.samples {
                                if last_host_mono_ns
                                    .is_some_and(|last| sample.host_mono_ns < last)
                                {
                                    return Err(NativeReplayError::InvalidSource(
                                        "LVDT sample timestamps regress across batches".to_owned(),
                                    ));
                                }
                                if samples.len() >= limit {
                                    return Err(NativeReplayError::LimitExceeded(format!(
                                        "LVDT replay exceeds {limit} samples"
                                    )));
                                }
                                last_host_mono_ns = Some(sample.host_mono_ns);
                                source_sample_count = source_sample_count.saturating_add(1);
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
    if !lvdt_channel_seen {
        return Ok(LvdtReplayTimeline::default());
    }
    let alignment = ClockAlignment::from_anchors(anchors)
        .map_err(|source| NativeReplayError::ClockAlignment { source })?;
    let mut aligned_samples = Vec::new();
    let mut unanchored_sample_count = 0_u64;
    for sample in samples {
        let Some(mapped) = alignment.map_host_monotonic_to_camera_sensor(sample.host_mono_ns)
        else {
            unanchored_sample_count = unanchored_sample_count.saturating_add(1);
            continue;
        };
        aligned_samples.push(LvdtReplaySample {
            sensor_time_us: round_camera_sensor_time(mapped)?,
            voltage_v: sample.voltage_v,
        });
    }
    let channel = if source_sample_count > 0 {
        lvdt_channel
    } else {
        None
    };
    Ok(LvdtReplayTimeline {
        channel,
        samples: aligned_samples,
        alignment,
        source_sample_count,
        unanchored_sample_count,
    })
}

fn round_camera_sensor_time(sensor_time_us: f64) -> NativeReplayResult<u64> {
    let rounded = sensor_time_us.round();
    if !sensor_time_us.is_finite()
        || sensor_time_us < 0.0
        || !rounded.is_finite()
        || rounded < 0.0
        || rounded >= u64::MAX as f64
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "LVDT replay sample maps to an out-of-range camera sensor time {sensor_time_us}"
        )));
    }
    Ok(rounded as u64)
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
    use native_stream_types::{LvdtBatch, LvdtChannel, LvdtCodecError, LvdtSample, encode_lvdt_batch};

    use crate::{
        CLOCK_ANCHOR_SCHEMA, CLOCK_ANCHOR_SCHEMA_NAME, CLOCK_ANCHOR_TOPIC, LVDT_SCHEMA,
        LVDT_SCHEMA_NAME, LVDT_TOPIC, MESSAGE_ENCODING, ReplayOptions,
        fixture::{FixtureConfig, write_fixture},
    };

    use super::*;

    fn camera_anchor(source_us: u64, host_monotonic_ns: u64) -> ClockAnchor {
        ClockAnchor {
            source_domain: ClockDomain::CameraSensorUs,
            method: ClockAnchorMethod::CameraBatchReceipt,
            source_us,
            host_monotonic_ns,
            host_wall_unix_ns: None,
        }
    }

    fn lvdt_batch_on(
        channel: LvdtChannel,
        samples: &[(u64, f64)],
    ) -> Result<Vec<u8>, LvdtCodecError> {
        encode_lvdt_batch(&LvdtBatch {
            channel,
            samples: samples
                .iter()
                .map(|&(host_mono_ns, voltage_v)| LvdtSample {
                    host_mono_ns,
                    voltage_v,
                })
                .collect(),
        })
    }

    fn lvdt_batch(samples: &[(u64, f64)]) -> Result<Vec<u8>, LvdtCodecError> {
        lvdt_batch_on(LvdtChannel::Three, samples)
    }

    fn write_lvdt_recording(
        path: &Path,
        anchors: &[ClockAnchor],
        schema_name: &str,
        schema_data: &[u8],
        payloads: &[Vec<u8>],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        let mut writer = Writer::new(std::io::BufWriter::new(file))?;
        let lvdt_schema = writer.add_schema(schema_name, MESSAGE_ENCODING, schema_data)?;
        let lvdt_channel = writer.add_channel(
            lvdt_schema,
            LVDT_TOPIC,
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
        for (sequence, payload) in payloads.iter().enumerate() {
            let log_time = 2_000 + sequence as u64;
            writer.write_to_known_channel(
                &MessageHeader {
                    channel_id: lvdt_channel,
                    sequence: u32::try_from(sequence)?,
                    log_time,
                    publish_time: log_time,
                },
                payload,
            )?;
        }
        writer.finish()?;
        Ok(())
    }

    fn write_valid_lvdt_recording(
        path: &Path,
        anchors: &[ClockAnchor],
        payloads: &[Vec<u8>],
    ) -> Result<(), Box<dyn std::error::Error>> {
        write_lvdt_recording(path, anchors, LVDT_SCHEMA_NAME, LVDT_SCHEMA, payloads)
    }

    #[test]
    fn lvdt_timeline_round_trips_anchored_samples_to_camera_sensor_time()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("aligned-lvdt.mcap");
        let anchors = [
            camera_anchor(1_000_000, 100_000_000),
            camera_anchor(2_000_000, 200_000_000),
        ];
        let payloads = [
            lvdt_batch(&[(100_000_000, -0.125), (125_000_000, 0.5)])?,
            lvdt_batch(&[(150_000_000, 1.25)])?,
        ];
        write_valid_lvdt_recording(&path, &anchors, &payloads)?;
        let timeline = read_lvdt_timeline(&path)?;
        assert_eq!(timeline.channel, Some(LvdtChannel::Three));
        assert_eq!(timeline.source_sample_count, 3);
        assert_eq!(timeline.unanchored_sample_count, 0);
        assert_eq!(timeline.samples.len(), 3);
        let sensor_times = timeline
            .samples
            .iter()
            .map(|sample| sample.sensor_time_us)
            .collect::<Vec<_>>();
        assert_eq!(sensor_times, vec![1_000_000, 1_250_000, 1_500_000]);
        let voltages = timeline
            .samples
            .iter()
            .map(|sample| sample.voltage_v)
            .collect::<Vec<_>>();
        assert_eq!(voltages, vec![-0.125, 0.5, 1.25]);
        assert_eq!(timeline.clock_anchors().count, 2);
        assert_eq!(timeline.clock_anchors().camera_count, 2);
        assert_eq!(
            timeline.clock_anchors().alignment_status(),
            ClockAlignmentStatus::CameraOnly
        );
        Ok(())
    }

    #[test]
    fn lvdt_timeline_absent_channel_is_empty_with_default_alignment()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("without-lvdt.mcap");
        write_fixture(
            &path,
            &FixtureConfig {
                events: 10,
                events_per_message: 10,
                trigger_interval_us: 5,
                start_us: 0,
                width: 8,
                height: 8,
                chunk_size_bytes: 1024,
                indexed: false,
                message_indexes: false,
                device_attachment: None,
            },
        )?;
        let timeline = read_lvdt_timeline(&path)?;
        assert_eq!(timeline.channel, None);
        assert!(timeline.samples.is_empty());
        assert_eq!(timeline.source_sample_count, 0);
        assert_eq!(timeline.unanchored_sample_count, 0);
        assert_eq!(timeline.alignment, ClockAlignment::default());
        Ok(())
    }

    #[test]
    fn lvdt_timeline_empty_batches_report_no_channel() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("empty-lvdt.mcap");
        let payloads = [lvdt_batch_on(LvdtChannel::Two, &[])?];
        write_valid_lvdt_recording(&path, &[], &payloads)?;
        let timeline = read_lvdt_timeline(&path)?;
        assert_eq!(timeline.channel, None);
        assert!(timeline.samples.is_empty());
        assert_eq!(timeline.source_sample_count, 0);
        assert_eq!(timeline.unanchored_sample_count, 0);
        Ok(())
    }

    #[test]
    fn lvdt_timeline_unanchored_samples_are_counted_but_not_aligned()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("unanchored-lvdt.mcap");
        let payloads = [lvdt_batch(&[(100_000_000, 0.25), (150_000_000, 0.75)])?];
        write_valid_lvdt_recording(&path, &[], &payloads)?;
        let timeline = read_lvdt_timeline(&path)?;
        assert_eq!(timeline.channel, Some(LvdtChannel::Three));
        assert!(timeline.samples.is_empty());
        assert_eq!(timeline.source_sample_count, 2);
        assert_eq!(timeline.unanchored_sample_count, 2);
        assert_eq!(
            timeline.clock_anchors().alignment_status(),
            ClockAlignmentStatus::Unanchored
        );
        Ok(())
    }

    #[test]
    fn lvdt_timeline_rejects_malformed_nonfinite_and_regressing_payloads()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let malformed_path = directory.path().join("malformed-lvdt.mcap");
        write_valid_lvdt_recording(&malformed_path, &[], &[vec![1_u8; 5]])?;
        let error = match read_lvdt_timeline(&malformed_path) {
            Ok(_) => return Err(std::io::Error::other("malformed LVDT payload must fail").into()),
            Err(error) => error,
        };
        assert!(matches!(
            &error,
            NativeReplayError::LvdtPayload {
                location: "replay",
                chunk_ordinal: None,
                source: LvdtCodecError::TruncatedHeader,
            }
        ));
        assert!(error.to_string().contains("LVDT payload is invalid"));
        assert!(std::error::Error::source(&error).is_some());

        let nonfinite_path = directory.path().join("nonfinite-lvdt.mcap");
        let mut nonfinite = lvdt_batch(&[(100_000_000, 0.5)])?;
        let voltage_bytes = nonfinite.get_mut(20..28).ok_or("voltage bytes missing")?;
        voltage_bytes.copy_from_slice(&f64::NAN.to_le_bytes());
        write_valid_lvdt_recording(&nonfinite_path, &[], &[nonfinite])?;
        let error = match read_lvdt_timeline(&nonfinite_path) {
            Ok(_) => return Err(std::io::Error::other("nonfinite LVDT voltage must fail").into()),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            NativeReplayError::LvdtPayload {
                source: LvdtCodecError::NonFiniteVoltage { index: 0 },
                ..
            }
        ));

        let regressing_batch_path = directory.path().join("regressing-lvdt-batch.mcap");
        let mut regressing = Vec::with_capacity(44);
        regressing.extend_from_slice(b"LVD1");
        regressing.push(LvdtChannel::Three.code());
        regressing.extend_from_slice(&[0_u8; 3]);
        regressing.extend_from_slice(&2_u32.to_le_bytes());
        regressing.extend_from_slice(&200_000_000_u64.to_le_bytes());
        regressing.extend_from_slice(&0.75_f64.to_le_bytes());
        regressing.extend_from_slice(&100_000_000_u64.to_le_bytes());
        regressing.extend_from_slice(&1.0_f64.to_le_bytes());
        write_valid_lvdt_recording(&regressing_batch_path, &[], &[regressing])?;
        let error = match read_lvdt_timeline(&regressing_batch_path) {
            Ok(_) => {
                return Err(std::io::Error::other("regressing LVDT batch must fail").into());
            }
            Err(error) => error,
        };
        assert!(matches!(
            error,
            NativeReplayError::LvdtPayload {
                source: LvdtCodecError::TimestampsRegress,
                ..
            }
        ));

        let regressing_batches_path = directory.path().join("regressing-lvdt-batches.mcap");
        let payloads = [
            lvdt_batch(&[(200_000_000, 0.5)])?,
            lvdt_batch(&[(100_000_000, 0.75)])?,
        ];
        write_valid_lvdt_recording(&regressing_batches_path, &[], &payloads)?;
        let error = match read_lvdt_timeline(&regressing_batches_path) {
            Ok(_) => {
                return Err(std::io::Error::other("regressing LVDT batches must fail").into());
            }
            Err(error) => error,
        };
        assert!(matches!(
            &error,
            NativeReplayError::InvalidSource(message) if message.contains("regress across batches")
        ));
        Ok(())
    }

    #[test]
    fn lvdt_timeline_rejects_mixed_channels() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("mixed-lvdt-channels.mcap");
        let payloads = [
            lvdt_batch_on(LvdtChannel::One, &[(100_000_000, 0.5)])?,
            lvdt_batch_on(LvdtChannel::Three, &[(200_000_000, 0.75)])?,
        ];
        write_valid_lvdt_recording(&path, &[], &payloads)?;
        let error = match read_lvdt_timeline(&path) {
            Ok(_) => return Err(std::io::Error::other("mixed LVDT channels must fail").into()),
            Err(error) => error,
        };
        assert!(matches!(
            &error,
            NativeReplayError::LvdtChannelMismatch {
                first: LvdtChannel::One,
                received: LvdtChannel::Three,
            }
        ));
        assert!(error.to_string().contains("CH3"));
        assert!(error.to_string().contains("CH1"));
        assert!(std::error::Error::source(&error).is_none());
        Ok(())
    }

    #[test]
    fn lvdt_timeline_rejects_invalid_schema_and_enforces_sample_limit()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let schema_path = directory.path().join("bad-lvdt-schema.mcap");
        let payload = lvdt_batch(&[(100_000_000, 0.5)])?;
        write_lvdt_recording(
            &schema_path,
            &[],
            LVDT_SCHEMA_NAME,
            b"LVD1:wrong",
            std::slice::from_ref(&payload),
        )?;
        let error = match read_lvdt_timeline(&schema_path) {
            Ok(_) => return Err(std::io::Error::other("invalid LVDT schema must fail").into()),
            Err(error) => error,
        };
        assert!(matches!(
            &error,
            NativeReplayError::InvalidSource(message) if message.contains("binary layout")
        ));

        let named_schema_path = directory.path().join("wrong-lvdt-schema-name.mcap");
        write_lvdt_recording(
            &named_schema_path,
            &[],
            "speckle.lvdt.wrong",
            LVDT_SCHEMA,
            std::slice::from_ref(&payload),
        )?;
        let error = match read_lvdt_timeline(&named_schema_path) {
            Ok(_) => return Err(std::io::Error::other("wrong LVDT schema name must fail").into()),
            Err(error) => error,
        };
        assert!(matches!(
            &error,
            NativeReplayError::InvalidSource(message) if message.contains("references schema")
        ));

        let limit_path = directory.path().join("lvdt-limit.mcap");
        let payloads = [lvdt_batch(&[(100_000_000, 0.5), (200_000_000, 0.75)])?];
        write_valid_lvdt_recording(&limit_path, &[], &payloads)?;
        let timeline = read_lvdt_timeline_with_options(&limit_path, ReplayOptions::default(), 2)?;
        assert_eq!(timeline.source_sample_count, 2);
        let error = match read_lvdt_timeline_with_options(&limit_path, ReplayOptions::default(), 1)
        {
            Ok(_) => return Err(std::io::Error::other("LVDT limit plus one must fail").into()),
            Err(error) => error,
        };
        assert!(matches!(
            &error,
            NativeReplayError::LimitExceeded(message)
                if message.contains("LVDT replay exceeds 1 samples")
        ));
        Ok(())
    }
}
