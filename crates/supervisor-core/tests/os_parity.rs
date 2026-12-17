use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        net::UnixStream,
        process::{CommandExt, ExitStatusExt},
    },
    process::{Command, Stdio},
};

use capture_protocol_core::{CommonMessage, ProtocolError, Source};
use supervisor_core::{
    CleanupEffect, CleanupEvent, CleanupOwner, CleanupPolicy, CleanupStage, ControlPipeCore,
    ControlWriteFault, ExitStatus, FrameDecoder, FramingFault, Pid, ProcessEvent, ProcessPhase,
    ProcessTable, Signal, SupervisorWake, WakeSet, WriteProgress,
};

fn core_exit_status(status: &std::process::ExitStatus) -> ExitStatus {
    if let Some(code) = status.code() {
        return ExitStatus::Code(code);
    }
    match status.signal() {
        Some(number) if number == Signal::Interrupt.number() => {
            ExitStatus::Signal(Signal::Interrupt)
        }
        Some(number) if number == Signal::User1.number() => {
            ExitStatus::Signal(Signal::User1)
        }
        _ => ExitStatus::Signal(Signal::Kill),
    }
}

#[test]
fn framing_matches_production_reader_over_unix_stream_pair() {
    let ready = capture_protocol_core::encode_session_ready(Source::Synthetic, None, 0).unwrap();
    let finished = capture_protocol_core::encode_session_finished(5, 0.5, None).unwrap();
    let (mut writer, mut reader) = UnixStream::pair().unwrap();
    let mut combined = ready.clone();
    combined.extend_from_slice(&finished);
    let expected: Vec<CommonMessage> = {
        let mut expected = Vec::new();
        let mut last_sequence = 0;
        let mut cursor: &[u8] = &combined;
        while let Some(result) =
            capture_protocol_core::read_message(&mut cursor, &mut last_sequence).unwrap()
        {
            expected.push(result.unwrap());
        }
        expected
    };
    writer.write_all(&combined).unwrap();
    drop(writer);
    let mut decoder = FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut actual = Vec::new();
    let mut buffer = [0u8; 7];
    loop {
        let read = reader.read(&mut buffer).unwrap();
        if read == 0 {
            break;
        }
        decoder.feed(&buffer[..read], &mut actual).unwrap();
    }
    decoder.finish().unwrap();
    assert_eq!(actual, expected);
    assert_eq!(actual.len(), 2);
    assert_eq!(decoder.decoded_frames(), 2);
}

#[test]
fn framing_handles_partial_multiple_oversized_and_truncated_unix_streams() {
    let ready = capture_protocol_core::encode_session_ready(Source::Synthetic, None, 0).unwrap();
    let error = capture_protocol_core::encode_session_error("camera_read", "frame fault").unwrap();
    let finished = capture_protocol_core::encode_session_finished(9, 0.25, None).unwrap();
    let mut combined = ready.clone();
    combined.extend_from_slice(&error);
    combined.extend_from_slice(&finished);
    let (mut writer, mut reader) = UnixStream::pair().unwrap();
    for chunk in combined.chunks(5) {
        writer.write_all(chunk).unwrap();
        writer.flush().unwrap();
    }
    drop(writer);
    let mut decoder = FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut decoded: Vec<CommonMessage> = Vec::new();
    let mut buffer = [0u8; 3];
    loop {
        let read = reader.read(&mut buffer).unwrap();
        if read == 0 {
            break;
        }
        decoder.feed(&buffer[..read], &mut decoded).unwrap();
    }
    decoder.finish().unwrap();
    assert_eq!(decoded.len(), 3);
    assert!(matches!(decoded[0], CommonMessage::Ready { .. }));
    assert!(matches!(decoded[1], CommonMessage::Error { .. }));
    assert!(matches!(decoded[2], CommonMessage::Finished { .. }));
    assert_eq!(decoder.decoded_frames(), 3);

    let (mut writer, mut reader) = UnixStream::pair().unwrap();
    writer.write_all(&[0xff, 0xff, 0xff, 0xff]).unwrap();
    drop(writer);
    let mut oversized = FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut scratch = Vec::new();
    let mut buffer = [0u8; 4];
    let read = reader.read(&mut buffer).unwrap();
    assert_eq!(
        oversized.feed(&buffer[..read], &mut scratch),
        Err(FramingFault::Protocol(ProtocolError::TooLarge))
    );

    let (mut writer, mut reader) = UnixStream::pair().unwrap();
    writer.write_all(&[0x0a, 0x00, 0x00]).unwrap();
    drop(writer);
    let mut truncated_prefix = FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut read_all = Vec::new();
    reader.read_to_end(&mut read_all).unwrap();
    truncated_prefix.feed(&read_all, &mut scratch).unwrap();
    assert_eq!(
        truncated_prefix.finish(),
        Err(FramingFault::Trail { remaining: 3 })
    );

    let (mut writer, mut reader) = UnixStream::pair().unwrap();
    writer.write_all(&ready[..ready.len() - 1]).unwrap();
    drop(writer);
    let mut truncated_payload =
        FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut read_all = Vec::new();
    reader.read_to_end(&mut read_all).unwrap();
    truncated_payload.feed(&read_all, &mut scratch).unwrap();
    assert_eq!(
        truncated_payload.finish(),
        Err(FramingFault::Trail {
            remaining: ready.len() - 1
        })
    );

    let (mut writer, mut reader) = UnixStream::pair().unwrap();
    writer.write_all(&ready).unwrap();
    drop(writer);
    let mut bounded = FrameDecoder::new(16, 65536);
    let mut read_all = Vec::new();
    reader.read_to_end(&mut read_all).unwrap();
    assert!(matches!(
        bounded.feed(&read_all, &mut scratch),
        Err(FramingFault::BufferLimit { limit: 16, .. })
    ));
}

#[test]
fn custom_decoder_feed_uses_shared_framing_and_sequence_accounting() {
    let ready = capture_protocol_core::encode_session_ready(Source::Synthetic, None, 0).unwrap();
    let finished = capture_protocol_core::encode_session_finished(4, 0.1, None).unwrap();
    let mut combined = ready;
    combined.extend_from_slice(&finished);
    let (mut writer, mut reader) = UnixStream::pair().unwrap();
    writer.write_all(&combined).unwrap();
    drop(writer);
    let mut read_all = Vec::new();
    reader.read_to_end(&mut read_all).unwrap();
    let mut decoder = FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut decoded = Vec::new();
    decoder
        .feed_with(&read_all, &mut decoded, |packet, last_sequence| {
            let message = capture_protocol_core::decode_size_prefixed(packet, last_sequence)?;
            Ok((message, *last_sequence))
        })
        .unwrap();
    decoder.finish().unwrap();
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].1, 0);
    assert_eq!(decoded[1].1, 0);
    assert_eq!(decoder.decoded_frames(), 2);
}

#[test]
fn real_process_exit_matches_typed_process_table_transitions() {
    let mut child = Command::new("/usr/bin/true").spawn().unwrap();
    let pid = Pid(child.id());
    let raw_status = child.wait().unwrap();
    let status = match raw_status.code() {
        Some(code) => ExitStatus::Code(code),
        None => ExitStatus::Signal(supervisor_core::Signal::Kill),
    };
    assert!(raw_status.success());
    let mut table = ProcessTable::new();
    let tracked = table.spawn(1).unwrap();
    assert_eq!(
        table.transition(tracked, ProcessEvent::Exec),
        Ok(ProcessPhase::Running)
    );
    assert!(pid.0 > 0);
    assert_eq!(
        table.transition(tracked, ProcessEvent::Exit(status)),
        Ok(ProcessPhase::Exited(status))
    );
    assert_eq!(table.reap(tracked), Ok(status));
    assert_eq!(table.record(tracked).unwrap().phase, ProcessPhase::Reaped);
}

#[test]
fn real_process_spawn_exit_reap_and_group_signal_match_process_table() {
    let mut failing = ProcessTable::new();
    let missing = failing.spawn(2).unwrap();
    assert_eq!(
        failing.transition(missing, ProcessEvent::ExecFailed),
        Ok(ProcessPhase::Exited(ExitStatus::Code(127)))
    );
    assert_eq!(failing.reap(missing), Ok(ExitStatus::Code(127)));

    let mut child = Command::new("/bin/sh")
        .args(["-c", "exit 7"])
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = Pid(child.id());
    let mut table = ProcessTable::new();
    table.track(pid, 3).unwrap();
    assert_eq!(
        table.transition(pid, ProcessEvent::Exec),
        Ok(ProcessPhase::Running)
    );
    let raw = child.wait().unwrap();
    assert_eq!(raw.code(), Some(7));
    let status = core_exit_status(&raw);
    assert_eq!(status, ExitStatus::Code(7));
    assert_eq!(
        table.transition(pid, ProcessEvent::Exit(status)),
        Ok(ProcessPhase::Exited(status))
    );
    assert_eq!(table.reap(pid), Ok(status));
    assert_eq!(table.reaped_count(), 1);
    assert!(table.unreaped_pids().is_empty());
    assert_eq!(table.record(pid).unwrap().phase, ProcessPhase::Reaped);
    assert!(table.track(pid, 4).is_err());
    assert!(table.track(Pid(0), 4).is_err());

    let mut sleeper = Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let sleeper_pid = Pid(sleeper.id());
    table.track(sleeper_pid, 4).unwrap();
    assert_eq!(
        table.transition(sleeper_pid, ProcessEvent::Exec),
        Ok(ProcessPhase::Running)
    );
    let members = table.deliver_signal_to_group(sleeper_pid, Signal::Interrupt);
    assert_eq!(members, vec![sleeper_pid]);
    assert_eq!(
        table.record(sleeper_pid).unwrap().last_signal,
        Some(Signal::Interrupt)
    );
    let target = format!("-{sleeper_pid}");
    let signal_status = Command::new("/bin/kill")
        .args(["-s", "INT", target.as_str()])
        .status()
        .unwrap();
    assert!(signal_status.success());
    let raw = sleeper.wait().unwrap();
    assert_eq!(raw.code(), None);
    assert_eq!(raw.signal(), Some(Signal::Interrupt.number()));
    let status = core_exit_status(&raw);
    assert_eq!(status, ExitStatus::Signal(Signal::Interrupt));
    assert_eq!(
        table.transition(sleeper_pid, ProcessEvent::Exit(status)),
        Ok(ProcessPhase::Exited(status))
    );
    assert_eq!(table.reap(sleeper_pid), Ok(status));
    assert!(table.unreaped_pids().is_empty());
}

#[test]
fn control_pipe_core_drives_nonblocking_partial_writes_and_deadline() {
    let (mut writer, mut reader) = UnixStream::pair().unwrap();
    writer.set_nonblocking(true).unwrap();
    let filler = [0u8; 65536];
    let mut filled = 0usize;
    loop {
        match writer.write(&filler) {
            Ok(written) => filled += written,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => panic!("fill write failed: {error}"),
        }
    }
    assert!(filled > 0);
    let drained = filled.min(4096);
    let mut drain = vec![0u8; drained];
    reader.read_exact(&mut drain).unwrap();

    let mut core = ControlPipeCore::new(
        50,
        capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES,
        capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES,
    );
    let packet = vec![9u8; capture_protocol_core::MAX_ENVELOPE_BYTES];
    core.enqueue(&packet, 10).unwrap();
    assert_eq!(core.deadline_ns(), Some(60));
    let first = loop {
        match writer.write(core.remaining_bytes()) {
            Ok(0) => panic!("nonblocking write returned zero while pending"),
            Ok(written) => break written,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                panic!("expected partial progress after draining socket capacity")
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => panic!("partial write failed: {error}"),
        }
    };
    assert!(first > 0);
    assert!(first < packet.len());
    assert_eq!(
        core.poll_write(first, 10),
        Ok(WriteProgress::Partial {
            written: first,
            remaining: packet.len() - first
        })
    );
    loop {
        match writer.write(core.remaining_bytes()) {
            Ok(0) => panic!("nonblocking write returned zero while pending"),
            Ok(written) => {
                let progress = core.poll_write(written, 20).unwrap();
                assert!(matches!(
                    progress,
                    WriteProgress::Partial { .. } | WriteProgress::Complete { .. }
                ));
                if core.queued_bytes() == 0 {
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert_eq!(
                    core.poll_write(0, 20),
                    Ok(WriteProgress::WouldBlock {
                        remaining: core.queued_bytes()
                    })
                );
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => panic!("backpressure probe failed: {error}"),
        }
    }
    assert!(
        core.queued_bytes() > 0,
        "4 MiB control packet should exceed the socket buffer"
    );
    assert_eq!(core.poll_write(0, 60), Err(ControlWriteFault::TimedOut));
    assert!(core.is_closed());
    assert!(core.remaining_bytes().is_empty());
    assert_eq!(core.enqueue(b"next", 70), Err(ControlWriteFault::Closed));
}

#[test]
fn cleanup_escalation_orders_interrupt_then_kill_and_reaps_real_process_group() {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "trap '' INT; echo ready; exec /bin/sleep 30"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = Pid(child.id());
    let stdout = child.stdout.take().unwrap();
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "ready");

    let mut table = ProcessTable::new();
    table.track(pid, 7).unwrap();
    assert_eq!(
        table.transition(pid, ProcessEvent::Exec),
        Ok(ProcessPhase::Running)
    );
    let policy = CleanupPolicy::new(1_000, 1_000, 1_000);
    let mut owner = CleanupOwner::new(policy);
    assert_eq!(
        owner.apply(CleanupEvent::Request { now_ns: 10 }, 10),
        Ok(CleanupEffect::SendShutdown)
    );
    assert_eq!(owner.stage(), CleanupStage::Graceful { deadline_ns: 1_010 });
    assert_eq!(
        owner.apply(CleanupEvent::GracefulDeadline { now_ns: 1_010 }, 1_010),
        Ok(CleanupEffect::SignalProcessGroup(Signal::Interrupt))
    );
    assert_eq!(
        owner.stage(),
        CleanupStage::Interrupt { deadline_ns: 2_010 }
    );
    let members = table.deliver_signal_to_group(pid, Signal::Interrupt);
    assert_eq!(members, vec![pid]);
    let target = format!("-{pid}");
    let interrupt = Command::new("/bin/kill")
        .args(["-s", "INT", target.as_str()])
        .status()
        .unwrap();
    assert!(interrupt.success());
    assert!(child.try_wait().unwrap().is_none());
    assert_eq!(
        owner.apply(
            CleanupEvent::InterruptDeadline { now_ns: 2_010 },
            2_010
        ),
        Ok(CleanupEffect::SignalProcessGroup(Signal::Kill))
    );
    assert_eq!(owner.stage(), CleanupStage::Kill { deadline_ns: 3_010 });
    let members = table.deliver_signal_to_group(pid, Signal::Kill);
    assert_eq!(members, vec![pid]);
    let kill = Command::new("/bin/kill")
        .args(["-s", "KILL", target.as_str()])
        .status()
        .unwrap();
    assert!(kill.success());
    let raw = child.wait().unwrap();
    assert_eq!(raw.signal(), Some(Signal::Kill.number()));
    let status = core_exit_status(&raw);
    assert_eq!(status, ExitStatus::Signal(Signal::Kill));
    assert_eq!(
        table.transition(pid, ProcessEvent::Exit(status)),
        Ok(ProcessPhase::Exited(status))
    );
    assert_eq!(
        owner.apply(CleanupEvent::WorkerExited, 3_010),
        Ok(CleanupEffect::ReapProcesses)
    );
    let reaped = owner.reap_available(&mut table, 3_010).unwrap();
    assert_eq!(reaped, vec![(pid, status)]);
    assert_eq!(owner.stage(), CleanupStage::Complete);
    assert_eq!(owner.escalations(), 2);
    assert_eq!(table.reaped_count(), 1);
    assert!(table.unreaped_pids().is_empty());
    assert_eq!(
        owner.apply(CleanupEvent::WorkerExited, 3_011),
        Err(supervisor_core::CleanupError::InvalidTransition {
            stage: CleanupStage::Complete,
            event: "worker_exited"
        })
    );
}

#[test]
fn wake_set_coalesces_distinct_reason_bits() {
    let mut set = WakeSet::new();
    assert!(set.signal(SupervisorWake::Control));
    assert!(set.signal(SupervisorWake::StopWatchdog));
    assert!(!set.signal(SupervisorWake::Control));
    let reasons = set.take().unwrap();
    assert!(SupervisorWake::Control.present(reasons));
    assert!(SupervisorWake::StopWatchdog.present(reasons));
    assert!(!SupervisorWake::ChildExit.present(reasons));
}
