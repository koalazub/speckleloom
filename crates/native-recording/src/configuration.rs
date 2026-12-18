use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use native_stream_types::NativeRecordingConfiguration;
use native_stream_types::recording_context::{
    CONTEXT_METADATA_PREFIX, RecordingContext, RecordingContextError,
};

use crate::{
    BUILTIN_ATTACHMENT_RESERVE_BYTES, BUILTIN_METADATA_RESERVE_BYTES, MAX_ATTACHMENT_BYTES,
    MAX_ATTACHMENT_COUNT, MAX_METADATA_FIELDS, MAX_METADATA_TEXT_BYTES, MAX_METADATA_TOTAL_BYTES,
    MAX_TEXT_BYTES, MAX_TOTAL_ATTACHMENT_BYTES, RecordingSource, SOURCE_KIND_METADATA_KEY,
};

#[derive(Debug, thiserror::Error)]
pub enum NativeRecordingConfigurationError {
    #[error("recording configuration has too many metadata fields")]
    TooManyMetadataFields,
    #[error("recording configuration has too many attachments")]
    TooManyAttachments,
    #[error("recording configuration metadata keys cannot be empty")]
    EmptyMetadataKey,
    #[error("recording configuration metadata text exceeds {maximum} bytes")]
    MetadataTextTooLong { maximum: usize },
    #[error("duplicate recording configuration key {key:?}")]
    DuplicateMetadataKey { key: String },
    #[error("recording metadata exceeds the {maximum}-byte reader limit")]
    MetadataExceedsLimit { maximum: usize },
    #[error("recording attachment {name:?} has an invalid name or media type")]
    InvalidAttachment { name: String },
    #[error("duplicate recording attachment {name:?}")]
    DuplicateAttachment { name: String },
    #[error("recording attachment {name:?} exceeds {maximum} bytes")]
    AttachmentTooLarge { name: String, maximum: usize },
    #[error("recording attachments exceed the {maximum}-byte reader limit")]
    AttachmentsExceedLimit { maximum: usize },
    #[error("{SOURCE_KIND_METADATA_KEY} must be either camera or synthetic")]
    InvalidSourceKind,
    #[error(transparent)]
    Context(#[from] RecordingContextError),
}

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
    ) -> Result<Self, NativeRecordingConfigurationError> {
        let empty = NativeRecordingConfiguration::default();
        let configuration = match configuration {
            Some(configuration) => configuration,
            None => &empty,
        };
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
            return Err(NativeRecordingConfigurationError::TooManyMetadataFields);
        }
        let context = configuration.recording_context()?;
        context.validate()?;
        let context_metadata = context.metadata()?;
        if configuration.attachments.len() + 2 > MAX_ATTACHMENT_COUNT {
            return Err(NativeRecordingConfigurationError::TooManyAttachments);
        }
        let mut metadata = BTreeMap::new();
        let mut seen_keys = BTreeSet::new();
        let mut metadata_bytes = 0usize;
        for (key, value) in &configuration.metadata {
            if key.is_empty() {
                return Err(NativeRecordingConfigurationError::EmptyMetadataKey);
            }
            if key.len() > MAX_METADATA_TEXT_BYTES || value.len() > MAX_METADATA_TEXT_BYTES {
                return Err(NativeRecordingConfigurationError::MetadataTextTooLong {
                    maximum: MAX_METADATA_TEXT_BYTES,
                });
            }
            if !seen_keys.insert(key.as_str()) {
                return Err(NativeRecordingConfigurationError::DuplicateMetadataKey {
                    key: key.clone(),
                });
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
            return Err(NativeRecordingConfigurationError::MetadataExceedsLimit {
                maximum: MAX_METADATA_TOTAL_BYTES,
            });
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
                return Err(NativeRecordingConfigurationError::InvalidAttachment {
                    name: name.clone(),
                });
            }
            if !attachment_names.insert(name.as_str()) {
                return Err(NativeRecordingConfigurationError::DuplicateAttachment {
                    name: name.clone(),
                });
            }
            if payload.len() > MAX_ATTACHMENT_BYTES {
                return Err(NativeRecordingConfigurationError::AttachmentTooLarge {
                    name: name.clone(),
                    maximum: MAX_ATTACHMENT_BYTES,
                });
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
            return Err(NativeRecordingConfigurationError::AttachmentsExceedLimit {
                maximum: MAX_TOTAL_ATTACHMENT_BYTES,
            });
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

fn parse_source(
    metadata: &[(String, String)],
) -> Result<RecordingSource, NativeRecordingConfigurationError> {
    let source_kind = match metadata
        .iter()
        .find(|(key, _)| key == SOURCE_KIND_METADATA_KEY)
    {
        Some((_, value)) => value.as_str(),
        None => "camera",
    };
    match source_kind {
        "camera" => Ok(RecordingSource::Camera),
        "synthetic" => Ok(RecordingSource::Synthetic),
        _ => Err(NativeRecordingConfigurationError::InvalidSourceKind),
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
