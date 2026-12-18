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

#[derive(Debug)]
pub(super) enum ProbeCommandError {
    UnsupportedAction(String),
    InvalidResize {
        message: &'static str,
        source: Option<std::num::ParseFloatError>,
    },
}

impl ProbeCommandError {
    fn resize_message(message: &'static str) -> Self {
        Self::InvalidResize {
            message,
            source: None,
        }
    }

    fn resize_dimension(axis: &'static str, source: std::num::ParseFloatError) -> Self {
        Self::InvalidResize {
            message: match axis {
                "width" => "Invalid resize width",
                _ => "Invalid resize height",
            },
            source: Some(source),
        }
    }
}

impl Display for ProbeCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedAction(action) => {
                write!(formatter, "Unsupported software-test action: {action}")
            }
            Self::InvalidResize { message, source } => match source {
                Some(source) => write!(formatter, "{message}: {source}"),
                None => formatter.write_str(message),
            },
        }
    }
}

impl std::error::Error for ProbeCommandError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidResize {
                source: Some(source),
                ..
            } => Some(source),
            Self::UnsupportedAction(_) | Self::InvalidResize { source: None, .. } => None,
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

#[derive(Debug)]
pub(super) enum SettingsCommandError {
    InvalidAccumulation { source: std::num::ParseIntError },
    InvalidBoolean { source: std::str::ParseBoolError },
    UnknownWindowSize(String),
}

impl Display for SettingsCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidAccumulation { source } => {
                write!(formatter, "Invalid accumulation value: {source}")
            }
            Self::InvalidBoolean { source } => {
                write!(formatter, "Invalid boolean value: {source}")
            }
            Self::UnknownWindowSize(argument) => {
                write!(formatter, "Unknown window size: {argument}")
            }
        }
    }
}

impl std::error::Error for SettingsCommandError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidAccumulation { source } => Some(source),
            Self::InvalidBoolean { source } => Some(source),
            Self::UnknownWindowSize(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResizeTarget {
    Main,
    Settings,
}

#[derive(Debug)]
enum RequestParseError {
    TooLarge { bytes: usize, maximum: usize },
    NotUtf8(std::str::Utf8Error),
    MissingAction,
    InvalidId(std::num::ParseIntError),
    StaleId { id: u64, last_id: u64 },
}

impl Display for RequestParseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge { bytes, maximum } => {
                write!(
                    formatter,
                    "request is {bytes} bytes, above the {maximum}-byte bound"
                )
            }
            Self::NotUtf8(error) => write!(formatter, "request is not UTF-8: {error}"),
            Self::MissingAction => formatter.write_str("request is missing its action field"),
            Self::InvalidId(error) => write!(formatter, "request id is invalid: {error}"),
            Self::StaleId { id, last_id } => {
                write!(formatter, "request id {id} does not advance past {last_id}")
            }
        }
    }
}

impl std::error::Error for RequestParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotUtf8(source) => Some(source),
            Self::InvalidId(source) => Some(source),
            Self::TooLarge { .. } | Self::MissingAction | Self::StaleId { .. } => None,
        }
    }
}

fn parse_request_result(
    bytes: &[u8],
    last_id: u64,
) -> Result<Option<ProbeRequest>, RequestParseError> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(RequestParseError::TooLarge {
            bytes: bytes.len(),
            maximum: MAX_REQUEST_BYTES,
        });
    }
    let request = std::str::from_utf8(bytes).map_err(RequestParseError::NotUtf8)?;
    let fields: Vec<_> = request.trim_end().splitn(3, '\t').collect();
    let Some(id_field) = fields.first() else {
        return Err(RequestParseError::MissingAction);
    };
    let id = id_field
        .parse::<u64>()
        .map_err(RequestParseError::InvalidId)?;
    let Some(action) = fields.get(1) else {
        return Err(RequestParseError::MissingAction);
    };
    if id <= last_id {
        return Err(RequestParseError::StaleId { id, last_id });
    }
    let argument = match fields.get(2) {
        Some(argument) => *argument,
        None => "",
    };
    Ok(Some(ProbeRequest {
        id,
        command: parse_command(action, argument),
    }))
}

pub(super) fn parse_request(bytes: &[u8], last_id: u64) -> Option<ProbeRequest> {
    match parse_request_result(bytes, last_id) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("software-test request ignored: {error}");
            None
        }
    }
}

fn parse_command(action: &str, argument: &str) -> ProbeCommand {
    match action {
        "status" => ProbeCommand::Status,
        "open_settings" => ProbeCommand::OpenSettings,
        "settings_accumulation" => ProbeCommand::ApplySettings(match argument.parse::<u32>() {
            Ok(value) => SettingsCommand::Accumulation(value),
            Err(source) => {
                SettingsCommand::Invalid(SettingsCommandError::InvalidAccumulation { source })
            }
        }),
        "settings_fit" => ProbeCommand::ApplySettings(match argument.parse::<bool>() {
            Ok(value) => SettingsCommand::FitToWindow(value),
            Err(source) => {
                SettingsCommand::Invalid(SettingsCommandError::InvalidBoolean { source })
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
        .ok_or_else(|| ProbeCommandError::resize_message("Expected WIDTHxHEIGHT"))?;
    let width = width
        .parse::<f32>()
        .map_err(|source| ProbeCommandError::resize_dimension("width", source))?;
    let height = height
        .parse::<f32>()
        .map_err(|source| ProbeCommandError::resize_dimension("height", source))?;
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
        return Err(ProbeCommandError::resize_message(
            "Test resize is outside bounded window dimensions",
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
            ProbeCommand::Invalid(ProbeCommandError::InvalidResize { message, .. })
                if message == "Test resize is outside bounded window dimensions"
        ));
        let bad = parse_request(&request(4, "resize_main", "wide"), 0).expect("resize");
        assert!(matches!(
            bad.command,
            ProbeCommand::Invalid(ProbeCommandError::InvalidResize { message, .. })
                if message == "Expected WIDTHxHEIGHT"
        ));
        let huge = parse_request(&request(5, "resize_main", "1601x480"), 0).expect("resize");
        assert!(matches!(
            huge.command,
            ProbeCommand::Invalid(ProbeCommandError::InvalidResize { .. })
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
                SettingsCommandError::InvalidAccumulation { .. }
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
    fn invalid_resize_and_settings_values_keep_typed_parse_sources() {
        let resize = parse_resize_dimensions(ResizeTarget::Main, "widex480")
            .expect_err("non-numeric resize width must fail");
        assert!(matches!(
            &resize,
            ProbeCommandError::InvalidResize {
                source: Some(_),
                ..
            }
        ));
        assert!(resize.to_string().contains("Invalid resize width"));
        assert!(std::error::Error::source(&resize).is_some());
        let settings = parse_command("settings_accumulation", "not-a-number");
        let ProbeCommand::ApplySettings(SettingsCommand::Invalid(error)) = settings else {
            std::panic::panic_any("invalid accumulation must produce a typed settings error")
        };
        assert!(matches!(
            &error,
            SettingsCommandError::InvalidAccumulation { .. }
        ));
        assert!(std::error::Error::source(&error).is_some());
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
