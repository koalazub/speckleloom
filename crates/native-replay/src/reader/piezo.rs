use std::{collections::BTreeMap, path::Path};

use mcap::{
    parse_record,
    records::Record,
    sans_io::{LinearReadEvent, LinearReader, LinearReaderOptions},
};
use native_stream_types::{PiezoSample, decode_piezo_batch};

use crate::{
    MAX_PIEZO_REPLAY_SAMPLES, MAX_REPLAY_MESSAGES, MESSAGE_ENCODING, NativeReplayError,
    NativeReplayResult, PIEZO_TOPIC, ReplayOptions,
    source::{SchemaSignature, SourceFile, validate_schema},
};

pub fn read_piezo_samples(path: &Path) -> NativeReplayResult<Vec<PiezoSample>> {
    read_piezo_samples_with_options(path, ReplayOptions::default(), MAX_PIEZO_REPLAY_SAMPLES)
}

pub fn read_piezo_samples_with_options(
    path: &Path,
    options: ReplayOptions,
    limit: usize,
) -> NativeReplayResult<Vec<PiezoSample>> {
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
                    if channel.topic == PIEZO_TOPIC {
                        let schema = schemas.get(&channel.schema_id).ok_or_else(|| {
                            NativeReplayError::InvalidSource(
                                "piezo channel references an unknown schema".to_owned(),
                            )
                        })?;
                        validate_schema(&SchemaSignature {
                            name: schema.0.clone(),
                            encoding: schema.1.clone(),
                            data: schema.2.clone(),
                        })?;
                        if channel.message_encoding != MESSAGE_ENCODING {
                            return Err(NativeReplayError::InvalidSource(
                                "piezo channel uses an unsupported message encoding".to_owned(),
                            ));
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
                    if topic != PIEZO_TOPIC {
                        continue;
                    }
                    let decoded = decode_piezo_batch(&data).map_err(|error| {
                        NativeReplayError::InvalidSource(format!("invalid piezo payload: {error}"))
                    })?;
                    for sample in decoded.samples {
                        if last_device_us.is_some_and(|last| sample.device_us < last)
                            || last_host_mono_ns.is_some_and(|last| sample.host_mono_ns < last)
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
                _ => {}
            },
        }
    }
    source.verify_unchanged()?;
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use mcap::{
        Writer,
        records::{MessageHeader, Metadata},
    };
    use native_stream_types::{PiezoBatch, encode_piezo_batch};

    use crate::{PIEZO_SCHEMA, PIEZO_SCHEMA_NAME};

    use super::*;

    fn write_piezo_fixture(
        path: &Path,
        samples: Vec<PiezoSample>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        let mut writer = Writer::new(std::io::BufWriter::new(file))?;
        let schema = writer.add_schema(PIEZO_SCHEMA_NAME, "speckle-bin-v1", PIEZO_SCHEMA)?;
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
    fn piezo_scan_rejects_limit_plus_one_and_accepts_exact_limit(
    ) -> Result<(), Box<dyn std::error::Error>> {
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

    fn read_piezo_samples_with_limit(
        path: &Path,
        limit: usize,
    ) -> NativeReplayResult<Vec<PiezoSample>> {
        read_piezo_samples_with_options(path, ReplayOptions::default(), limit)
    }
}
