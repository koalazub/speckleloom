use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use native_stream_types::NativeRecordingConfiguration;
use native_stream_types::recording_context::{CONTEXT_METADATA_PREFIX, RecordingContext};

use crate::{
    BUILTIN_ATTACHMENT_RESERVE_BYTES, BUILTIN_METADATA_RESERVE_BYTES, MAX_ATTACHMENT_BYTES,
    MAX_ATTACHMENT_COUNT, MAX_METADATA_FIELDS, MAX_METADATA_TEXT_BYTES, MAX_METADATA_TOTAL_BYTES,
    MAX_TEXT_BYTES, MAX_TOTAL_ATTACHMENT_BYTES, RecordingSource, SOURCE_KIND_METADATA_KEY,
};

pub(crate) struct RecordingAttachment {
    pub(crate) name: String,
    pub(crate) media_type: String,
    pub(crate) payload: Vec<u8>,
}

pub(crate) struct ValidatedRecordingConfiguration {
    pub(crate) source: RecordingSource,
    pub(crate) context: RecordingContext,
    pub(crate) context_metadata: BTreeMap<String, String>,
    pub(crate) metadata: BTreeMap<String, String>,
    pub(crate) attachments: Vec<RecordingAttachment>,
}

impl ValidatedRecordingConfiguration {
    pub(crate) fn from_public(
        configuration: Option<&NativeRecordingConfiguration>,
    ) -> Result<Self, String> {
        let empty = NativeRecordingConfiguration::default();
        let configuration = configuration.unwrap_or(&empty);
        let source = parse_source(&configuration.metadata)?;
        if configuration.metadata.len()
            > MAX_METADATA_FIELDS + native_stream_types::recording_context::MAX_CONTEXT_FIELDS
            || configuration
                .metadata
                .iter()
                .filter(|(key, _)| !key.starts_with(CONTEXT_METADATA_PREFIX))
                .count()
                > MAX_METADATA_FIELDS
        {
            return Err("recording configuration has too many metadata fields".into());
        }
        let context = configuration.recording_context()?;
        context.validate()?;
        let context_metadata = context.metadata()?;
        if configuration.attachments.len() + 2 > MAX_ATTACHMENT_COUNT {
            return Err("recording configuration has too many attachments".into());
        }
        let mut metadata = BTreeMap::new();
        let mut seen_keys = BTreeSet::new();
        let mut metadata_bytes = 0usize;
        for (key, value) in &configuration.metadata {
            if key.is_empty() {
                return Err("recording configuration metadata keys cannot be empty".into());
            }
            if key.len() > MAX_METADATA_TEXT_BYTES || value.len() > MAX_METADATA_TEXT_BYTES {
                return Err("recording configuration metadata text exceeds 4096 bytes".into());
            }
            if !seen_keys.insert(key.as_str()) {
                return Err(format!("duplicate recording configuration key {key:?}"));
            }
            metadata_bytes = metadata_bytes
                .saturating_add(key.len())
                .saturating_add(value.len());
            if !key.starts_with(CONTEXT_METADATA_PREFIX) {
                metadata.insert(key.clone(), value.clone());
            }
        }
        if metadata_bytes.saturating_add(BUILTIN_METADATA_RESERVE_BYTES) > MAX_METADATA_TOTAL_BYTES
        {
            return Err("recording metadata exceeds the 256 KiB reader limit".into());
        }
        let mut attachments = Vec::with_capacity(configuration.attachments.len());
        let mut attachment_names = BTreeSet::new();
        let mut attachment_bytes = 0usize;
        for (name, media_type, payload) in &configuration.attachments {
            if name.is_empty()
                || name.len() > MAX_TEXT_BYTES
                || media_type.len() > MAX_TEXT_BYTES
                || name == "device.pcapmsg"
                || name == "completion.pcapmsg"
            {
                return Err("recording attachment name or media type is invalid".into());
            }
            if !attachment_names.insert(name.as_str()) {
                return Err(format!("duplicate recording attachment {name:?}"));
            }
            if payload.len() > MAX_ATTACHMENT_BYTES {
                return Err(format!("recording attachment {name:?} exceeds 4 MiB"));
            }
            attachment_bytes = attachment_bytes.saturating_add(payload.len());
            attachments.push(RecordingAttachment {
                name: name.clone(),
                media_type: media_type.clone(),
                payload: payload.clone(),
            });
        }
        if attachment_bytes.saturating_add(BUILTIN_ATTACHMENT_RESERVE_BYTES)
            > MAX_TOTAL_ATTACHMENT_BYTES
        {
            return Err("recording attachments exceed the 8 MiB reader limit".into());
        }
        Ok(Self {
            source,
            context,
            context_metadata,
            metadata,
            attachments,
        })
    }
}

fn parse_source(metadata: &[(String, String)]) -> Result<RecordingSource, String> {
    let source_kind = metadata
        .iter()
        .find(|(key, _)| key == SOURCE_KIND_METADATA_KEY)
        .map(|(_, value)| value.as_str())
        .unwrap_or("camera");
    match source_kind {
        "camera" => Ok(RecordingSource::Camera),
        "synthetic" => Ok(RecordingSource::Synthetic),
        _ => Err(format!(
            "{SOURCE_KIND_METADATA_KEY} must be either camera or synthetic"
        )),
    }
}

pub(crate) fn configuration_retained_bytes(
    device: &native_stream_types::NativeDeviceInfo,
    configuration: &NativeRecordingConfiguration,
    path: &Path,
) -> usize {
    let mut bytes = std::mem::size_of::<native_stream_types::NativeDeviceInfo>()
        .saturating_add(device.name.capacity())
        .saturating_add(device.serial.capacity())
        .saturating_add(std::mem::size_of::<NativeRecordingConfiguration>())
        .saturating_add(
            configuration
                .attachments
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, String, Vec<u8>)>()),
        )
        .saturating_add(
            configuration
                .metadata
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, String)>()),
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
