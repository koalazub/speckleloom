use std::{path::PathBuf, time::Duration};

use super::protocol::{PlaybackSelection, SENSOR_TIME_END_EXCLUSIVE_MAX};

pub(super) const ERROR_EXIT_CODE: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkerMode {
    Replay,
    Synthetic,
}

pub(super) struct Arguments {
    pub(super) mode: WorkerMode,
    pub(super) input: Option<PathBuf>,
    pub(super) accumulation_ms: u32,
    pub(super) preview_fps: f64,
    pub(super) playback: PlaybackSelection,
    pub(super) playback_loop: bool,
}

pub(super) fn frame_interval(fps: f64) -> Duration {
    native_replay::replay_core::frame_interval(fps)
}

pub(super) fn parse_arguments() -> Result<Arguments, String> {
    parse_argument_list(std::env::args().skip(1))
}

pub(super) fn parse_argument_list(
    arguments: impl Iterator<Item = String>,
) -> Result<Arguments, String> {
    let mut arguments = arguments.peekable();
    let mode = match arguments.peek().map(String::as_str) {
        Some("replay") => {
            arguments.next();
            WorkerMode::Replay
        }
        Some("synthetic") => {
            arguments.next();
            WorkerMode::Synthetic
        }
        _ => WorkerMode::Replay,
    };
    let mut input = None;
    let mut accumulation_ms = 50_u32;
    let mut preview_fps = 120.0_f64;
    let mut playback_start_us = None;
    let mut playback_end_us_exclusive = None;
    let mut playback_loop = false;
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--playback-loop" => {
                playback_loop = true;
            }
            "--input" => {
                input = Some(PathBuf::from(
                    arguments
                        .next()
                        .ok_or_else(|| "--input requires a path".to_owned())?,
                ));
            }
            "--playback-start-us" => {
                playback_start_us = Some(
                    arguments
                        .next()
                        .ok_or_else(|| "--playback-start-us requires a value".to_owned())?
                        .parse()
                        .map_err(|error| format!("invalid --playback-start-us: {error}"))?,
                );
            }
            "--playback-end-us-exclusive" => {
                playback_end_us_exclusive = Some(
                    arguments
                        .next()
                        .ok_or_else(|| "--playback-end-us-exclusive requires a value".to_owned())?
                        .parse()
                        .map_err(|error| format!("invalid --playback-end-us-exclusive: {error}"))?,
                );
            }
            "--accumulation-ms" => {
                accumulation_ms = arguments
                    .next()
                    .ok_or_else(|| "--accumulation-ms requires a value".to_owned())?
                    .parse()
                    .map_err(|error| format!("invalid --accumulation-ms: {error}"))?;
            }
            "--preview-fps" => {
                preview_fps = arguments
                    .next()
                    .ok_or_else(|| "--preview-fps requires a value".to_owned())?
                    .parse()
                    .map_err(|error| format!("invalid --preview-fps: {error}"))?;
            }
            "--output" => {
                return Err("replay does not support --output".to_owned());
            }
            "--help" | "-h" => {
                return Err(
                    "usage: capture_replay replay --input <recording.mcap> [--accumulation-ms N] [--preview-fps N] [--playback-start-us N] [--playback-end-us-exclusive N] [--playback-loop] | capture_replay synthetic [--accumulation-ms N] [--preview-fps N]"
                        .to_owned(),
                );
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if !(1..=10_000).contains(&accumulation_ms) {
        return Err("--accumulation-ms must be between 1 and 10000".to_owned());
    }
    if !(1.0..=240.0).contains(&preview_fps) || !preview_fps.is_finite() {
        return Err("--preview-fps must be between 1 and 240".to_owned());
    }
    if mode == WorkerMode::Replay && input.is_none() {
        return Err("replay requires --input".to_owned());
    }
    if mode == WorkerMode::Synthetic && input.is_some() {
        return Err("synthetic does not accept --input".to_owned());
    }
    if mode == WorkerMode::Synthetic
        && (playback_start_us.is_some() || playback_end_us_exclusive.is_some() || playback_loop)
    {
        return Err("synthetic does not accept playback bounds".to_owned());
    }
    if let Some(end) = playback_end_us_exclusive
        && end > SENSOR_TIME_END_EXCLUSIVE_MAX
    {
        return Err("--playback-end-us-exclusive is out of range".to_owned());
    }
    if let (Some(start), Some(end)) = (playback_start_us, playback_end_us_exclusive)
        && end <= u128::from(start)
    {
        return Err("--playback-end-us-exclusive must be after --playback-start-us".to_owned());
    }
    let playback = PlaybackSelection::from_endpoints(playback_start_us, playback_end_us_exclusive)
        .map_err(|error| format!("invalid playback bounds: {error}"))?;
    Ok(Arguments {
        mode,
        input,
        accumulation_ms,
        preview_fps,
        playback,
        playback_loop,
    })
}
