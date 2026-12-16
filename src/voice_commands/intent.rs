use crate::agent_bridge::BridgeCommand;

const DISPLAY_TRANSCRIPT_MAX_CHARS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VoiceIntent {
    StartRecording,
    StopRecording,
    PausePreview,
    ResumePreview,
    StartRerunStream,
    StopRerunStream,
}

impl VoiceIntent {
    pub(crate) fn bridge_command(self) -> BridgeCommand {
        match self {
            Self::StartRecording => BridgeCommand::StartRecording,
            Self::StopRecording => BridgeCommand::StopRecording,
            Self::PausePreview => BridgeCommand::PausePreview,
            Self::ResumePreview => BridgeCommand::ResumePreview,
            Self::StartRerunStream => BridgeCommand::StartRerunStream,
            Self::StopRerunStream => BridgeCommand::StopRerunStream,
        }
    }

    pub(crate) fn tool_name(self) -> &'static str {
        match self {
            Self::StartRecording => "start_recording",
            Self::StopRecording => "stop_recording",
            Self::PausePreview => "pause_preview",
            Self::ResumePreview => "resume_preview",
            Self::StartRerunStream => "start_rerun_stream",
            Self::StopRerunStream => "stop_rerun_stream",
        }
    }

    pub(crate) fn from_transcript(transcript: &str) -> Option<Self> {
        match normalize_transcript(transcript).as_str() {
            "start recording" | "begin recording" | "start the recording" => {
                Some(Self::StartRecording)
            }
            "stop recording" | "end recording" | "stop the recording" => Some(Self::StopRecording),
            "pause preview" | "pause the preview" => Some(Self::PausePreview),
            "resume preview" | "resume the preview" => Some(Self::ResumePreview),
            "start rerun" | "start rerun stream" => Some(Self::StartRerunStream),
            "stop rerun" | "stop rerun stream" => Some(Self::StopRerunStream),
            _ => None,
        }
    }
}

pub(super) fn normalize_transcript(transcript: &str) -> String {
    let mut normalized = String::with_capacity(transcript.len());
    let mut pending_space = false;
    for character in transcript.chars() {
        if character.is_whitespace() {
            if !normalized.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            normalized.push(' ');
            pending_space = false;
        }
        normalized.extend(character.to_lowercase());
    }
    if let Some(rest) = normalized.strip_prefix("capture, ") {
        normalized = rest.to_string();
    } else if let Some(rest) = normalized.strip_prefix("capture ") {
        normalized = rest.to_string();
    }
    loop {
        let trimmed_len = normalized.trim_end().len();
        normalized.truncate(trimmed_len);
        if matches!(normalized.chars().last(), Some('.' | '!' | '?')) {
            normalized.pop();
            continue;
        }
        break;
    }
    normalized
}

pub(super) fn bounded_display_transcript(transcript: &str) -> String {
    transcript
        .chars()
        .take(DISPLAY_TRANSCRIPT_MAX_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_name_mapping_for_every_variant() {
        let expected = [
            (VoiceIntent::StartRecording, "start_recording"),
            (VoiceIntent::StopRecording, "stop_recording"),
            (VoiceIntent::PausePreview, "pause_preview"),
            (VoiceIntent::ResumePreview, "resume_preview"),
            (VoiceIntent::StartRerunStream, "start_rerun_stream"),
            (VoiceIntent::StopRerunStream, "stop_rerun_stream"),
        ];
        for (intent, tool_name) in expected {
            assert_eq!(intent.tool_name(), tool_name, "{intent:?}");
        }
    }

    #[test]
    fn intent_maps_to_every_bridge_command_variant() {
        let expected = [
            (
                VoiceIntent::StartRecording,
                crate::agent_bridge::BridgeCommand::StartRecording,
            ),
            (
                VoiceIntent::StopRecording,
                crate::agent_bridge::BridgeCommand::StopRecording,
            ),
            (
                VoiceIntent::PausePreview,
                crate::agent_bridge::BridgeCommand::PausePreview,
            ),
            (
                VoiceIntent::ResumePreview,
                crate::agent_bridge::BridgeCommand::ResumePreview,
            ),
            (
                VoiceIntent::StartRerunStream,
                crate::agent_bridge::BridgeCommand::StartRerunStream,
            ),
            (
                VoiceIntent::StopRerunStream,
                crate::agent_bridge::BridgeCommand::StopRerunStream,
            ),
        ];
        for (intent, command) in expected {
            assert_eq!(intent.bridge_command(), command, "{intent:?}");
        }
    }

    #[test]
    fn matcher_matches_every_phrase_in_the_table() {
        let expected = [
            (VoiceIntent::StartRecording, "start recording"),
            (VoiceIntent::StartRecording, "begin recording"),
            (VoiceIntent::StartRecording, "start the recording"),
            (VoiceIntent::StopRecording, "stop recording"),
            (VoiceIntent::StopRecording, "end recording"),
            (VoiceIntent::StopRecording, "stop the recording"),
            (VoiceIntent::PausePreview, "pause preview"),
            (VoiceIntent::PausePreview, "pause the preview"),
            (VoiceIntent::ResumePreview, "resume preview"),
            (VoiceIntent::ResumePreview, "resume the preview"),
            (VoiceIntent::StartRerunStream, "start rerun"),
            (VoiceIntent::StartRerunStream, "start rerun stream"),
            (VoiceIntent::StopRerunStream, "stop rerun"),
            (VoiceIntent::StopRerunStream, "stop rerun stream"),
        ];
        for (intent, phrase) in expected {
            assert_eq!(
                VoiceIntent::from_transcript(phrase),
                Some(intent),
                "{phrase}"
            );
        }
    }

    #[test]
    fn matcher_handles_case_punctuation_and_whitespace_variants() {
        assert_eq!(
            VoiceIntent::from_transcript("  START   RECORDING!  "),
            Some(VoiceIntent::StartRecording)
        );
        assert_eq!(
            VoiceIntent::from_transcript("Stop\trecording."),
            Some(VoiceIntent::StopRecording)
        );
        assert_eq!(
            VoiceIntent::from_transcript("PAUSE   PREVIEW?"),
            Some(VoiceIntent::PausePreview)
        );
        assert_eq!(
            VoiceIntent::from_transcript("resume\nthe preview"),
            Some(VoiceIntent::ResumePreview)
        );
        assert_eq!(
            VoiceIntent::from_transcript("Start Rerun Stream!!"),
            Some(VoiceIntent::StartRerunStream)
        );
        assert_eq!(
            VoiceIntent::from_transcript("STOP RERUN."),
            Some(VoiceIntent::StopRerunStream)
        );
    }

    #[test]
    fn matcher_handles_one_wake_prefix() {
        assert_eq!(
            VoiceIntent::from_transcript("capture start recording"),
            Some(VoiceIntent::StartRecording)
        );
        assert_eq!(
            VoiceIntent::from_transcript("Capture, stop recording"),
            Some(VoiceIntent::StopRecording)
        );
        assert_eq!(
            VoiceIntent::from_transcript("capture,  pause preview??"),
            Some(VoiceIntent::PausePreview)
        );
        assert_eq!(
            VoiceIntent::from_transcript("CAPTURE RESUME THE PREVIEW."),
            Some(VoiceIntent::ResumePreview)
        );
        assert_eq!(
            VoiceIntent::from_transcript("capture capture start recording"),
            None
        );
    }

    #[test]
    fn matcher_rejects_non_matches() {
        assert_eq!(VoiceIntent::from_transcript(""), None);
        assert_eq!(VoiceIntent::from_transcript("   "), None);
        assert_eq!(VoiceIntent::from_transcript("..."), None);
        assert_eq!(
            VoiceIntent::from_transcript("please start recording when the sensor is ready"),
            None
        );
        assert_eq!(VoiceIntent::from_transcript("start recording now"), None);
        assert_eq!(VoiceIntent::from_transcript("restart recording"), None);
        assert_eq!(VoiceIntent::from_transcript("start"), None);
        assert_eq!(VoiceIntent::from_transcript("recording"), None);
        assert_eq!(VoiceIntent::from_transcript("begin playback"), None);
    }

    #[test]
    fn normalize_handles_wake_prefix_and_trailing_punctuation() {
        assert_eq!(
            normalize_transcript("  Capture,   START\tTHE  Recording!! "),
            "start the recording"
        );
        assert_eq!(normalize_transcript(""), "");
        assert_eq!(normalize_transcript("   "), "");
        assert_eq!(normalize_transcript("Pause preview..."), "pause preview");
        assert_eq!(
            normalize_transcript("capture capture start recording"),
            "capture start recording"
        );
        assert_eq!(
            normalize_transcript("capture,stop recording"),
            "capture,stop recording"
        );
        assert_eq!(normalize_transcript("stop recording !"), "stop recording");
        assert_eq!(
            normalize_transcript("start recording !?."),
            "start recording"
        );
    }

    #[test]
    fn bounded_display_truncates_to_two_hundred_chars() {
        let long = "a".repeat(250);
        let displayed = bounded_display_transcript(&long);
        assert_eq!(displayed.chars().count(), 200);
        assert_eq!(displayed, "a".repeat(200));
        assert_eq!(
            bounded_display_transcript("start recording"),
            "start recording"
        );
    }
}
