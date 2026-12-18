use std::{borrow::Cow, collections::BTreeMap, mem::size_of, sync::Arc};

use mcap::{
    read::ChunkReader,
    records::{ChunkHeader, ChunkIndex, Record, op},
};

use crate::{
    MAX_DEVICE_ATTACHMENT_BYTES, MAX_REPLAY_CHUNKS, NativeReplayError, NativeReplayResult,
    ReplayOptions, SensorGeometry,
    source::{channel_signature, schema_signature, visit_records},
};

use super::{DATA_END_RECORD_BYTES, RECORD_HEADER_BYTES, ReplayChunk, Signatures, insert_metadata};

#[derive(Clone, Copy, Debug)]
struct RawChunk {
    offset: u64,
    length: u64,
}

pub(super) struct ScannedSource {
    pub(super) chunks: Vec<ReplayChunk>,
    pub(super) signatures: Signatures,
    pub(super) metadata: BTreeMap<String, BTreeMap<String, String>>,
    pub(super) attachment: Option<Vec<u8>>,
}

pub(super) fn scan_data_section(
    bytes: &[u8],
    data_end: usize,
    options: &ReplayOptions,
) -> NativeReplayResult<ScannedSource> {
    let raw_chunks = scan_raw_chunks(bytes, data_end)?;
    let mut chunks = Vec::with_capacity(raw_chunks.len());
    for (ordinal, raw) in raw_chunks.iter().enumerate() {
        let chunk = chunk_from_raw(bytes, *raw, ordinal, options, false)?;
        chunks.push(chunk);
    }
    let mut signatures = Signatures::default();
    let mut metadata = BTreeMap::new();
    let mut attachment = None;
    let data = bytes.get(8..data_end).ok_or_else(|| {
        NativeReplayError::InvalidSource("MCAP data section is out of bounds".to_owned())
    })?;
    visit_records(data, |record| {
        match record {
            Record::Header(_) | Record::Chunk { .. } | Record::DataEnd(_) => {}
            Record::Schema { header, data } => {
                signatures.insert_schema(
                    header.id,
                    schema_signature(&header.name, &header.encoding, &data),
                )?;
            }
            Record::Channel(channel) => {
                signatures.insert_channel(
                    channel.id,
                    channel_signature(
                        &channel.topic,
                        &channel.message_encoding,
                        channel.schema_id,
                        &channel.metadata,
                    ),
                )?;
            }
            Record::Metadata(record) => {
                insert_metadata(&mut metadata, record)?;
            }
            Record::Attachment { header, data, .. } => {
                if header.name == "device.pcapmsg" {
                    if data.len() > MAX_DEVICE_ATTACHMENT_BYTES {
                        return Err(NativeReplayError::LimitExceeded(format!(
                            "device attachment exceeds {MAX_DEVICE_ATTACHMENT_BYTES} bytes"
                        )));
                    }
                    if attachment.replace(data.into_owned()).is_some() {
                        return Err(NativeReplayError::InvalidSource(
                            "MCAP contains more than one device attachment".to_owned(),
                        ));
                    }
                }
            }
            Record::Message { .. } => {
                return Err(NativeReplayError::UnsupportedLayout(
                    "messages outside MCAP chunks are not supported".to_owned(),
                ));
            }
            _ => {}
        }
        Ok(())
    })?;
    for (ordinal, chunk) in chunks.iter().enumerate() {
        if signatures.event_channel_id.is_some() && signatures.trigger_channel_id.is_some() {
            break;
        }
        let (header, data) = read_chunk_payload(bytes, chunk, ordinal)?;
        let mut reader = ChunkReader::new(header, data)?;
        for record in &mut reader {
            match record? {
                Record::Schema { header, data } => {
                    signatures.insert_schema(
                        header.id,
                        schema_signature(&header.name, &header.encoding, &data),
                    )?;
                }
                Record::Channel(channel) => {
                    signatures.insert_channel(
                        channel.id,
                        channel_signature(
                            &channel.topic,
                            &channel.message_encoding,
                            channel.schema_id,
                            &channel.metadata,
                        ),
                    )?;
                }
                Record::Message { .. } => {}
                _ => {}
            }
        }
    }
    Ok(ScannedSource {
        chunks,
        signatures,
        metadata,
        attachment,
    })
}

pub(super) fn signatures_from_summary(
    summary: &mcap::Summary,
    geometry: SensorGeometry,
) -> NativeReplayResult<Signatures> {
    let mut signatures = Signatures::default();
    for (schema_id, schema) in &summary.schemas {
        signatures.insert_schema(
            *schema_id,
            schema_signature(&schema.name, &schema.encoding, schema.data.as_ref()),
        )?;
    }
    for (channel_id, channel) in &summary.channels {
        let schema = channel.schema.as_ref().ok_or_else(|| {
            NativeReplayError::InvalidSource(format!("channel {} has no schema", channel.topic))
        })?;
        signatures.insert_channel(
            *channel_id,
            channel_signature(
                &channel.topic,
                &channel.message_encoding,
                schema.id,
                &channel.metadata,
            ),
        )?;
    }
    signatures.validate(geometry)?;
    Ok(signatures)
}

pub(super) fn build_indexed_chunks(
    indexes: &[ChunkIndex],
    options: &ReplayOptions,
) -> NativeReplayResult<Vec<ReplayChunk>> {
    let mut chunks = Vec::with_capacity(indexes.len());
    for (ordinal, index) in indexes.iter().enumerate() {
        if index.uncompressed_size > options.max_chunk_bytes as u64 {
            return Err(NativeReplayError::LimitExceeded(format!(
                "chunk {ordinal} is {} bytes; limit is {}",
                index.uncompressed_size, options.max_chunk_bytes
            )));
        }
        chunks.push(ReplayChunk {
            file_offset: index.chunk_start_offset,
            length: index.chunk_length,
            compressed_size: Some(index.compressed_size),
            compression: Some(index.compression.clone()),
            uncompressed_size: index.uncompressed_size,
            has_message_indexes: !index.message_index_offsets.is_empty(),
            message_start_time: index.message_start_time,
            message_end_time: index.message_end_time,
            counts: None,
        });
    }
    Ok(chunks)
}

fn chunk_from_raw(
    bytes: &[u8],
    raw: RawChunk,
    ordinal: usize,
    options: &ReplayOptions,
    has_message_indexes: bool,
) -> NativeReplayResult<ReplayChunk> {
    chunk_from_record(bytes, raw, ordinal, options, has_message_indexes)
}

fn chunk_from_record(
    bytes: &[u8],
    raw: RawChunk,
    ordinal: usize,
    options: &ReplayOptions,
    has_message_indexes: bool,
) -> NativeReplayResult<ReplayChunk> {
    let start = usize::try_from(raw.offset).map_err(|source| {
        NativeReplayError::IntegerConversion {
            context: "chunk offset",
            source,
        }
    })?;
    let length = usize::try_from(raw.length).map_err(|source| {
        NativeReplayError::IntegerConversion {
            context: "chunk length",
            source,
        }
    })?;
    let end = start
        .checked_add(length)
        .ok_or_else(|| NativeReplayError::InvalidSource("chunk length overflows".to_owned()))?;
    if end > bytes.len() || end.saturating_sub(start) < RECORD_HEADER_BYTES as usize {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} points outside the source"
        )));
    }
    if bytes.get(start).copied() != Some(op::CHUNK) {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} is not an MCAP chunk"
        )));
    }
    let payload_start = start.checked_add(9).ok_or_else(|| {
        NativeReplayError::InvalidSource(format!("chunk {ordinal} payload offset overflows"))
    })?;
    let payload = bytes.get(payload_start..end).ok_or_else(|| {
        NativeReplayError::InvalidSource(format!("chunk {ordinal} points outside the source"))
    })?;
    let record = mcap::parse_record(op::CHUNK, payload)?;
    let Record::Chunk { header, data } = record else {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} is not an MCAP chunk"
        )));
    };
    if header.compressed_size != data.len() as u64 {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} compressed size disagrees with its record"
        )));
    }
    if header.uncompressed_size > options.max_chunk_bytes as u64 {
        return Err(NativeReplayError::LimitExceeded(format!(
            "chunk {ordinal} is {} bytes; limit is {}",
            header.uncompressed_size, options.max_chunk_bytes
        )));
    }
    Ok(ReplayChunk {
        file_offset: raw.offset,
        length: raw.length,
        compressed_size: Some(header.compressed_size),
        compression: Some(header.compression),
        uncompressed_size: header.uncompressed_size,
        has_message_indexes,
        message_start_time: header.message_start_time,
        message_end_time: header.message_end_time,
        counts: None,
    })
}

pub(super) fn chunk_times_monotonic(chunks: &[ReplayChunk]) -> bool {
    chunks.windows(2).all(|pair| match pair {
        [first, second] => {
            first.message_start_time <= second.message_start_time
                && first.message_end_time <= second.message_end_time
        }
        _ => false,
    })
}

pub(super) fn projected_entry_bytes(
    summary: &Option<Arc<mcap::Summary>>,
    signatures: &Signatures,
    chunks: &[ReplayChunk],
) -> usize {
    let entry_bytes = size_of::<super::ReplayEntry>() + 2 * size_of::<u32>() + size_of::<u64>();
    let entries = match summary.as_deref().and_then(|summary| summary.stats.as_ref()) {
        Some(stats) => {
            let events = match signatures
                .event_channel_id
                .and_then(|id| stats.channel_message_counts.get(&id).copied())
            {
                Some(count) => count,
                None => 0,
            };
            let triggers = match signatures
                .trigger_channel_id
                .and_then(|id| stats.channel_message_counts.get(&id).copied())
            {
                Some(count) => count,
                None => 0,
            };
            events.saturating_add(triggers)
        }
        None => 0,
    };
    let entries = match usize::try_from(entries) {
        Ok(entries) => entries,
        Err(_) => usize::MAX,
    };
    entries
        .saturating_mul(entry_bytes)
        .saturating_add(chunks.len().saturating_mul(size_of::<ReplayChunk>()))
        .saturating_add(chunks.len().saturating_mul(2 * size_of::<(u32, u64)>()))
}

pub(crate) fn read_chunk_payload<'a>(
    bytes: &'a [u8],
    chunk: &ReplayChunk,
    ordinal: usize,
) -> NativeReplayResult<(ChunkHeader, &'a [u8])> {
    let start = usize::try_from(chunk.file_offset).map_err(|source| {
        NativeReplayError::IntegerConversion {
            context: "chunk offset",
            source,
        }
    })?;
    let length = usize::try_from(chunk.length).map_err(|source| {
        NativeReplayError::IntegerConversion {
            context: "chunk length",
            source,
        }
    })?;
    let end = start
        .checked_add(length)
        .ok_or_else(|| NativeReplayError::InvalidSource("chunk length overflows".to_owned()))?;
    if end > bytes.len() || end.saturating_sub(start) < RECORD_HEADER_BYTES as usize {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} points outside the source"
        )));
    }
    if bytes.get(start).copied() != Some(op::CHUNK) {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} is not an MCAP chunk"
        )));
    }
    let payload_start = start.checked_add(9).ok_or_else(|| {
        NativeReplayError::InvalidSource(format!("chunk {ordinal} payload offset overflows"))
    })?;
    let payload = bytes.get(payload_start..end).ok_or_else(|| {
        NativeReplayError::InvalidSource(format!("chunk {ordinal} points outside the source"))
    })?;
    let record = mcap::parse_record(op::CHUNK, payload)?;
    let Record::Chunk { header, data } = record else {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} is not an MCAP chunk"
        )));
    };
    if header.compressed_size != data.len() as u64 {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} compressed size disagrees with its record"
        )));
    }
    if chunk
        .compressed_size
        .is_some_and(|size| size != header.compressed_size)
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} compressed size changed"
        )));
    }
    if chunk
        .compression
        .as_deref()
        .is_some_and(|compression| compression != header.compression.as_str())
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} compression changed"
        )));
    }
    if header.uncompressed_size != chunk.uncompressed_size {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} uncompressed size changed"
        )));
    }
    if header.message_start_time != chunk.message_start_time
        || header.message_end_time != chunk.message_end_time
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} time bounds changed"
        )));
    }
    let data = match data {
        Cow::Borrowed(data) => data,
        Cow::Owned(_) => {
            return Err(NativeReplayError::InvalidSource(format!(
                "chunk {ordinal} payload is not borrowed from the source"
            )));
        }
    };
    Ok((header, data))
}

fn scan_raw_chunks(bytes: &[u8], data_end: usize) -> NativeReplayResult<Vec<RawChunk>> {
    let mut chunks = Vec::new();
    let mut offset = 8_usize;
    let mut header_seen = false;
    let mut data_end_seen = false;
    while offset < data_end {
        let header_end = offset
            .checked_add(RECORD_HEADER_BYTES as usize)
            .ok_or_else(|| {
                NativeReplayError::InvalidSource("record header overflows".to_owned())
            })?;
        if header_end > data_end {
            return Err(NativeReplayError::InvalidSource(
                "MCAP record header is truncated".to_owned(),
            ));
        }
        let Some(&[opcode, b1, b2, b3, b4, b5, b6, b7, b8]) =
            bytes.get(offset..header_end)
        else {
            return Err(NativeReplayError::InvalidSource(
                "MCAP record header is truncated".to_owned(),
            ));
        };
        let length = u64::from_le_bytes([b1, b2, b3, b4, b5, b6, b7, b8]);
        let length = usize::try_from(length).map_err(|source| {
            NativeReplayError::IntegerConversion {
                context: "MCAP record length",
                source,
            }
        })?;
        let record_end = header_end.checked_add(length).ok_or_else(|| {
            NativeReplayError::InvalidSource("MCAP record length overflows".to_owned())
        })?;
        if record_end > data_end {
            return Err(NativeReplayError::InvalidSource(
                "MCAP record extends past the data section".to_owned(),
            ));
        }
        match opcode {
            op::HEADER => {
                if offset != 8 || header_seen {
                    return Err(NativeReplayError::InvalidSource(
                        "MCAP header record is not the first record".to_owned(),
                    ));
                }
                header_seen = true;
            }
            op::CHUNK => {
                if !header_seen || data_end_seen {
                    return Err(NativeReplayError::InvalidSource(
                        "MCAP chunk record is outside the data section".to_owned(),
                    ));
                }
                if chunks.len() >= MAX_REPLAY_CHUNKS {
                    return Err(NativeReplayError::LimitExceeded(format!(
                        "replay chunk count exceeds {MAX_REPLAY_CHUNKS}"
                    )));
                }
                chunks.push(RawChunk {
                    offset: offset as u64,
                    length: (record_end - offset) as u64,
                });
            }
            op::DATA_END => {
                if data_end_seen {
                    return Err(NativeReplayError::InvalidSource(
                        "MCAP has more than one DataEnd record".to_owned(),
                    ));
                }
                if length != DATA_END_RECORD_BYTES - RECORD_HEADER_BYTES {
                    return Err(NativeReplayError::InvalidSource(
                        "MCAP DataEnd record has an invalid length".to_owned(),
                    ));
                }
                data_end_seen = true;
                if record_end != data_end {
                    return Err(NativeReplayError::InvalidSource(
                        "MCAP records follow the DataEnd record".to_owned(),
                    ));
                }
            }
            _ => {}
        }
        offset = record_end;
    }
    if offset != data_end || !header_seen || !data_end_seen {
        return Err(NativeReplayError::InvalidSource(
            "MCAP data section is incomplete".to_owned(),
        ));
    }
    Ok(chunks)
}

pub(crate) fn summary_chunk_indexes(
    summary: Option<&mcap::Summary>,
    data_end: usize,
) -> NativeReplayResult<Vec<ChunkIndex>> {
    let Some(summary) = summary else {
        return Ok(Vec::new());
    };
    let mut indexes = summary.chunk_indexes.clone();
    indexes.sort_by_key(|index| index.chunk_start_offset);
    let data_end = data_end as u64;
    let mut previous_end = 8_u64;
    for index in &indexes {
        if index.chunk_start_offset < previous_end || index.chunk_start_offset < 8 {
            return Err(NativeReplayError::InvalidSource(
                "MCAP chunk indexes overlap or regress".to_owned(),
            ));
        }
        let end = index
            .chunk_start_offset
            .checked_add(index.chunk_length)
            .ok_or_else(|| {
                NativeReplayError::InvalidSource("MCAP chunk length overflows".to_owned())
            })?;
        if end > data_end {
            return Err(NativeReplayError::InvalidSource(
                "MCAP chunk index points outside the data section".to_owned(),
            ));
        }
        previous_end = end;
    }
    Ok(indexes)
}
