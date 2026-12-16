use sha2::{Digest, Sha256};

use crate::hex_digest;
use crate::wire;

use super::attachment::attachment_envelope;
use super::model::ChecksumStatus;
use super::{MAX_COMPLETION_ERROR_BYTES, MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompletionAttachment {
    pub(crate) total_events: u64,
    pub(crate) elapsed_seconds_bits: u64,
    pub(crate) error: String,
    pub(crate) sha256: String,
    pub(crate) crc: ChecksumStatus,
}

impl CompletionAttachment {
    pub(crate) fn decode(media_type: &str, data: &[u8], crc: u32) -> Result<Self, String> {
        if media_type != "application/x-flatbuffers" {
            return Err("MCAP completion.pcapmsg attachment has an unsupported media type".into());
        }
        let envelope = attachment_envelope(data, "completion.pcapmsg")?;
        if envelope.payload_type() != wire::Payload::SessionFinished {
            return Err("MCAP completion.pcapmsg payload is not SessionFinished".into());
        }
        let finished = envelope.payload_as_session_finished().ok_or_else(|| {
            "MCAP completion.pcapmsg SessionFinished payload is missing".to_owned()
        })?;
        let error = finished.error().unwrap_or("");
        if error.len() > MAX_COMPLETION_ERROR_BYTES {
            return Err("MCAP completion.pcapmsg error exceeds the 32 KiB text limit".into());
        }
        let elapsed = finished.elapsed_seconds();
        if !elapsed.is_finite() || elapsed < 0.0 {
            return Err(format!(
                "MCAP completion.pcapmsg elapsed_seconds must be finite and nonnegative; declared_events={}; acquisition_error={error:?}",
                finished.total_events()
            ));
        }
        Ok(Self {
            total_events: finished.total_events(),
            elapsed_seconds_bits: elapsed.to_bits(),
            error: error.to_owned(),
            sha256: hex_digest(&Sha256::digest(data).into()),
            crc: if crc == 0 {
                ChecksumStatus::Absent
            } else {
                ChecksumStatus::Verified
            },
        })
    }

    pub(crate) fn description(&self) -> String {
        format!(
            "declared_events={}; elapsed_seconds={}; acquisition_error={:?}; sha256={}; attachment_crc={}",
            self.total_events,
            f64::from_bits(self.elapsed_seconds_bits),
            self.error,
            self.sha256,
            self.crc.label()
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum RecordingCompletion {
    #[default]
    LegacyUnknown,
    Verified(CompletionAttachment),
}

impl RecordingCompletion {
    pub(crate) fn status(&self) -> &'static str {
        match self {
            Self::LegacyUnknown => "legacy_unknown",
            Self::Verified(_) => "verified",
        }
    }

    pub(crate) fn validate(
        attachment: Option<CompletionAttachment>,
        events: u64,
        triggers: u64,
    ) -> Result<Self, String> {
        let Some(attachment) = attachment else {
            return Ok(Self::LegacyUnknown);
        };
        if !attachment.error.is_empty() || attachment.total_events != events {
            return Err(format!(
                "MCAP completion.pcapmsg reports an incomplete recording: {}; observed_events={events}; observed_triggers={triggers}; event_count_match={}",
                attachment.description(),
                attachment.total_events == events
            ));
        }
        Ok(Self::Verified(attachment))
    }

    pub(crate) fn description(&self) -> String {
        match self {
            Self::LegacyUnknown => "recording_completion.status=legacy_unknown; completion.pcapmsg is missing; acquisition completion and declared event count are unknown".into(),
            Self::Verified(attachment) => format!(
                "recording_completion.status=verified; {}; event count matches decoded records; completion does not declare a trigger count",
                attachment.description()
            ),
        }
    }

    pub(crate) fn json(&self) -> String {
        match self {
            Self::LegacyUnknown => concat!(
                "{\"status\":\"legacy_unknown\",\"missing_reason\":\"missing_completion_attachment\",",
                "\"declared_events\":null,\"elapsed_seconds\":null,\"error\":null,\"sha256\":null,\"attachment_crc\":null,",
                "\"trigger_count_status\":\"not_declared_by_completion\"}"
            ).into(),
            Self::Verified(attachment) => format!(
                concat!(
                    "{{\"status\":\"verified\",\"missing_reason\":null,\"declared_events\":\"{}\",",
                    "\"elapsed_seconds\":{},\"error\":null,\"sha256\":\"{}\",\"attachment_crc\":\"{}\",",
                    "\"trigger_count_status\":\"not_declared_by_completion\"}}"
                ),
                attachment.total_events,
                f64::from_bits(attachment.elapsed_seconds_bits),
                attachment.sha256,
                attachment.crc.label()
            ),
        }
    }
}

pub(crate) fn completion_attachment_media_valid(media_type: &str, size: usize) -> bool {
    media_type == "application/x-flatbuffers"
        && size <= MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES
}
