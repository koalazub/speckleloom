use crate::agent_bridge::BridgeCommand;

impl From<app_service_core::ServiceCommand> for BridgeCommand {
    fn from(command: app_service_core::ServiceCommand) -> Self {
        match command {
            app_service_core::ServiceCommand::PausePreview => Self::PausePreview,
            app_service_core::ServiceCommand::ResumePreview => Self::ResumePreview,
            app_service_core::ServiceCommand::StartRerunStream => Self::StartRerunStream,
            app_service_core::ServiceCommand::StopRerunStream => Self::StopRerunStream,
            app_service_core::ServiceCommand::StartRecording => Self::StartRecording,
            app_service_core::ServiceCommand::StopRecording => Self::StopRecording,
        }
    }
}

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
        BridgeCommand::from(self.to_core().bridge_command())
    }

    fn to_core(self) -> app_service_core::VoiceIntent {
        match self {
            Self::StartRecording => app_service_core::VoiceIntent::StartRecording,
            Self::StopRecording => app_service_core::VoiceIntent::StopRecording,
            Self::PausePreview => app_service_core::VoiceIntent::PausePreview,
            Self::ResumePreview => app_service_core::VoiceIntent::ResumePreview,
            Self::StartRerunStream => app_service_core::VoiceIntent::StartRerunStream,
            Self::StopRerunStream => app_service_core::VoiceIntent::StopRerunStream,
        }
    }

    fn from_core(intent: app_service_core::VoiceIntent) -> Self {
        match intent {
            app_service_core::VoiceIntent::StartRecording => Self::StartRecording,
            app_service_core::VoiceIntent::StopRecording => Self::StopRecording,
            app_service_core::VoiceIntent::PausePreview => Self::PausePreview,
            app_service_core::VoiceIntent::ResumePreview => Self::ResumePreview,
            app_service_core::VoiceIntent::StartRerunStream => Self::StartRerunStream,
            app_service_core::VoiceIntent::StopRerunStream => Self::StopRerunStream,
        }
    }

    pub(crate) fn tool_name(self) -> &'static str {
        self.to_core().tool_name()
    }

    pub(crate) fn from_transcript(transcript: &str) -> Option<Self> {
        app_service_core::VoiceIntent::from_transcript(transcript).map(Self::from_core)
    }
}

#[cfg(test)]
pub(super) fn normalize_transcript(transcript: &str) -> String {
    app_service_core::normalize_transcript(transcript)
}

pub(super) fn bounded_display_transcript(transcript: &str) -> String {
    app_service_core::bounded_display_transcript(transcript)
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
