use crate::capture_protocol::{Source, UiCommand};
use crate::settings::WindowSize;
use crate::ui_design;
use std::{fmt::Display, path::PathBuf};

pub(super) const MAX_REQUEST_BYTES: usize = 8192;
const MAX_TEST_WINDOW_WIDTH: f32 = 1600.0;
const MAX_TEST_WINDOW_HEIGHT: f32 = 1200.0;

pub(super) struct ProbeRequest {
    pub(super) id: u64,
    pub(super) command: ProbeCommand,
}

pub(super) enum ProbeCommand {
    Status,
    OpenSettings,
    ApplySettings(SettingsCommand),
    Resize {
        target: ResizeTarget,
        width: f32,
        height: f32,
    },
    Invalid(ProbeCommandError),
    CloseSettings,
    StartSynthetic,
    ReleaseSynthetic,
    StartCamera,
    StartRecording,
    StopRecording,
    StopSave,
    PausePreview,
    ResumePreview,
    Replay(PathBuf),
    Quit,
}

pub(super) enum ProbeCommandError {
    UnsupportedAction(String),
    InvalidResize(String),
}

impl Display for ProbeCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedAction(action) => {
                write!(formatter, "Unsupported software-test action: {action}")
            }
            Self::InvalidResize(message) => formatter.write_str(message),
        }
    }
}

pub(super) enum SettingsCommand {
    Accumulation(u32),
    FitToWindow(bool),
    OutputDirectory(PathBuf),
    WindowSizePreset(WindowSize),
    Invalid(SettingsCommandError),
}

pub(super) enum SettingsCommandError {
    InvalidAccumulation(String),
    InvalidBoolean(String),
    UnknownWindowSize(String),
}

impl Display for SettingsCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidAccumulation(message) | Self::InvalidBoolean(message) => {
                formatter.write_str(message)
            }
            Self::UnknownWindowSize(argument) => {
                write!(formatter, "Unknown window size: {argument}")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResizeTarget {
    Main,
    Settings,
}

pub(super) fn parse_request(bytes: &[u8], last_id: u64) -> Option<ProbeRequest> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return None;
    }
    let request = std::str::from_utf8(bytes).ok()?;
    let fields: Vec<_> = request.trim_end().splitn(3, '\t').collect();
    let id = fields
        .first()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    if id <= last_id || fields.len() < 2 {
        return None;
    }
    let argument = fields.get(2).copied().unwrap_or("");
    Some(ProbeRequest {
        id,
        command: parse_command(fields[1], argument),
    })
}

fn parse_command(action: &str, argument: &str) -> ProbeCommand {
    match action {
        "status" => ProbeCommand::Status,
        "open_settings" => ProbeCommand::OpenSettings,
        "settings_accumulation" => ProbeCommand::ApplySettings(match argument.parse::<u32>() {
            Ok(value) => SettingsCommand::Accumulation(value),
            Err(error) => SettingsCommand::Invalid(SettingsCommandError::InvalidAccumulation(
                error.to_string(),
            )),
        }),
        "settings_fit" => ProbeCommand::ApplySettings(match argument.parse::<bool>() {
            Ok(value) => SettingsCommand::FitToWindow(value),
            Err(error) => {
                SettingsCommand::Invalid(SettingsCommandError::InvalidBoolean(error.to_string()))
            }
        }),
        "settings_output" => {
            ProbeCommand::ApplySettings(SettingsCommand::OutputDirectory(PathBuf::from(argument)))
        }
        "settings_window_size" => ProbeCommand::ApplySettings(match WindowSize::parse(argument) {
            Some(window_size) => SettingsCommand::WindowSizePreset(window_size),
            None => SettingsCommand::Invalid(SettingsCommandError::UnknownWindowSize(
                argument.to_owned(),
            )),
        }),
        "resize_main" => parse_resize_command(ResizeTarget::Main, argument),
        "resize_settings" => parse_resize_command(ResizeTarget::Settings, argument),
        "close_settings" => ProbeCommand::CloseSettings,
        "start_synthetic" => ProbeCommand::StartSynthetic,
        "release_synthetic" => ProbeCommand::ReleaseSynthetic,
        "start_camera" => ProbeCommand::StartCamera,
        "start_recording" => ProbeCommand::StartRecording,
        "stop_recording" => ProbeCommand::StopRecording,
        "stop_save" => ProbeCommand::StopSave,
        "pause_preview" => ProbeCommand::PausePreview,
        "resume_preview" => ProbeCommand::ResumePreview,
        "replay" => ProbeCommand::Replay(PathBuf::from(argument)),
        "quit" => ProbeCommand::Quit,
        _ => ProbeCommand::Invalid(ProbeCommandError::UnsupportedAction(action.to_owned())),
    }
}

fn parse_resize_command(target: ResizeTarget, argument: &str) -> ProbeCommand {
    match parse_resize_dimensions(target, argument) {
        Ok((width, height)) => ProbeCommand::Resize {
            target,
            width,
            height,
        },
        Err(error) => ProbeCommand::Invalid(error),
    }
}

fn parse_resize_dimensions(
    target: ResizeTarget,
    argument: &str,
) -> Result<(f32, f32), ProbeCommandError> {
    let (width, height) = argument
        .split_once('x')
        .ok_or_else(|| ProbeCommandError::InvalidResize("Expected WIDTHxHEIGHT".into()))?;
    let width = width
        .parse::<f32>()
        .map_err(|error| ProbeCommandError::InvalidResize(error.to_string()))?;
    let height = height
        .parse::<f32>()
        .map_err(|error| ProbeCommandError::InvalidResize(error.to_string()))?;
    let (minimum_width, minimum_height) = match target {
        ResizeTarget::Main => (ui_design::MIN_WIDTH, ui_design::MIN_HEIGHT),
        ResizeTarget::Settings => (
            ui_design::SETTINGS_MIN_WIDTH,
            ui_design::SETTINGS_MIN_HEIGHT,
        ),
    };
    if !(width >= minimum_width
        && width <= MAX_TEST_WINDOW_WIDTH
        && height >= minimum_height
        && height <= MAX_TEST_WINDOW_HEIGHT)
    {
        return Err(ProbeCommandError::InvalidResize(
            "Test resize is outside bounded window dimensions".into(),
        ));
    }
    Ok((width, height))
}

pub(super) fn synthetic_release_command(source: Source, paused: bool) -> Result<UiCommand, String> {
    if source != Source::Synthetic {
        return Err("Synthetic batch release requires the synthetic source".into());
    }
    Ok(if paused {
        UiCommand::PausePreview
    } else {
        UiCommand::ResumePreview
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: u64, action: &str, argument: &str) -> Vec<u8> {
        format!("{id}\t{action}\t{argument}\n").into_bytes()
    }

    #[test]
    fn parsing_extracts_id_and_action_once() {
        let parsed = parse_request(&request(7, "status", ""), 0).expect("status request");
        assert_eq!(parsed.id, 7);
        assert!(matches!(parsed.command, ProbeCommand::Status));
        assert!(parse_request(&request(7, "status", ""), 7).is_none());
        assert!(parse_request(b"not-a-request\n", 0).is_none());
        assert!(parse_request(&[0xff, 0xfe], 0).is_none());
        assert!(parse_request(&vec![b'1'; MAX_REQUEST_BYTES + 1], 0).is_none());
    }

    #[test]
    fn resize_bounds_use_design_window_constants() {
        let main = parse_request(&request(1, "resize_main", "640x480"), 0).expect("resize");
        assert!(matches!(
            main.command,
            ProbeCommand::Resize {
                target: ResizeTarget::Main,
                width,
                height
            } if width == 640.0 && height == 480.0
        ));
        let settings =
            parse_request(&request(2, "resize_settings", "420x360"), 0).expect("settings resize");
        assert!(matches!(
            settings.command,
            ProbeCommand::Resize {
                target: ResizeTarget::Settings,
                width,
                height
            } if width == 420.0 && height == 360.0
        ));
        let below = parse_request(&request(3, "resize_main", "639x480"), 0).expect("resize");
        assert!(matches!(
            below.command,
            ProbeCommand::Invalid(ProbeCommandError::InvalidResize(ref message))
                if message == "Test resize is outside bounded window dimensions"
        ));
        let bad = parse_request(&request(4, "resize_main", "wide"), 0).expect("resize");
        assert!(matches!(
            bad.command,
            ProbeCommand::Invalid(ProbeCommandError::InvalidResize(ref message))
                if message == "Expected WIDTHxHEIGHT"
        ));
        let huge = parse_request(&request(5, "resize_main", "1601x480"), 0).expect("resize");
        assert!(matches!(
            huge.command,
            ProbeCommand::Invalid(ProbeCommandError::InvalidResize(_))
        ));
    }

    #[test]
    fn settings_commands_carry_parsed_values_or_typed_errors() {
        let accumulation =
            parse_request(&request(1, "settings_accumulation", "50"), 0).expect("accumulation");
        assert!(matches!(
            accumulation.command,
            ProbeCommand::ApplySettings(SettingsCommand::Accumulation(50))
        ));
        let bad_accumulation = parse_request(&request(2, "settings_accumulation", "abc"), 0)
            .expect("bad accumulation");
        assert!(matches!(
            bad_accumulation.command,
            ProbeCommand::ApplySettings(SettingsCommand::Invalid(
                SettingsCommandError::InvalidAccumulation(_)
            ))
        ));
        let fit = parse_request(&request(3, "settings_fit", "true"), 0).expect("fit");
        assert!(matches!(
            fit.command,
            ProbeCommand::ApplySettings(SettingsCommand::FitToWindow(true))
        ));
        let output = parse_request(&request(4, "settings_output", "/tmp/out"), 0).expect("output");
        assert!(matches!(
            output.command,
            ProbeCommand::ApplySettings(SettingsCommand::OutputDirectory(path))
                if path == std::path::Path::new("/tmp/out")
        ));
        let size =
            parse_request(&request(5, "settings_window_size", "compact"), 0).expect("window size");
        assert!(matches!(
            size.command,
            ProbeCommand::ApplySettings(SettingsCommand::WindowSizePreset(WindowSize::Compact))
        ));
        let unknown_size =
            parse_request(&request(6, "settings_window_size", "huge"), 0).expect("unknown size");
        let error = match unknown_size.command {
            ProbeCommand::ApplySettings(SettingsCommand::Invalid(error)) => error,
            _ => panic!("expected invalid settings command"),
        };
        assert_eq!(error.to_string(), "Unknown window size: huge");
    }

    #[test]
    fn unsupported_actions_format_the_original_action() {
        let parsed = parse_request(&request(1, "bogus_action", "x"), 0).expect("request");
        assert!(matches!(
            parsed.command,
            ProbeCommand::Invalid(ProbeCommandError::UnsupportedAction(ref action))
                if action == "bogus_action"
        ));
        let ProbeCommand::Invalid(error) = parsed.command else {
            panic!("expected unsupported action");
        };
        assert_eq!(
            error.to_string(),
            "Unsupported software-test action: bogus_action"
        );
    }

    #[test]
    fn synthetic_release_preserves_pause_and_rejects_other_sources() {
        assert!(matches!(
            synthetic_release_command(Source::Synthetic, false),
            Ok(UiCommand::ResumePreview)
        ));
        assert!(matches!(
            synthetic_release_command(Source::Synthetic, true),
            Ok(UiCommand::PausePreview)
        ));
        for source in [Source::Camera, Source::Replay] {
            for paused in [false, true] {
                assert!(synthetic_release_command(source, paused).is_err());
            }
        }
    }
}
