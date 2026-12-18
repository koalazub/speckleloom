use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        net::UnixStream,
        process::{CommandExt, ExitStatusExt},
    },
    process::{Child, Command, Stdio},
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
        Some(number) if number == Signal::User1.number() => ExitStatus::Signal(Signal::User1),
        _ => ExitStatus::Signal(Signal::Kill),
    }
}

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn spawn(command: &mut Command) -> std::io::Result<Self> {
        let child = command.spawn()?;
        Ok(Self { child: Some(child) })
    }

    fn id(&self) -> Result<u32, &'static str> {
        self.child
            .as_ref()
            .map(Child::id)
            .ok_or("child process is no longer owned")
    }

    fn take_stdout(&mut self) -> Result<std::process::ChildStdout, &'static str> {
        let child = self
            .child
            .as_mut()
            .ok_or("child process is no longer owned")?;
        child.stdout.take().ok_or("child stdout was not piped")
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child
            .as_mut()
            .ok_or_else(|| std::io::Error::other("child process is no longer owned"))?
            .try_wait()
    }

    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let status = self
            .child
            .as_mut()
            .ok_or_else(|| std::io::Error::other("child process is no longer owned"))?
            .wait()?;
        self.child = None;
        Ok(status)
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        match child.try_wait() {
            Ok(Some(_)) => {}
            Ok(None) => {
                if let Err(error) = child.kill() {
                    eprintln!("os parity child kill failed during cleanup: {error}");
                }
            }
            Err(error) => {
                eprintln!("os parity child try_wait failed during cleanup: {error}");
                if let Err(kill_error) = child.kill() {
                    eprintln!("os parity child kill failed during cleanup: {kill_error}");
                }
            }
        }
        if let Err(error) = child.wait() {
            eprintln!("os parity child wait failed during cleanup: {error}");
        }
    }
}

#[test]
fn framing_matches_production_reader_over_unix_stream_pair()
-> Result<(), Box<dyn std::error::Error>> {
    let ready = capture_protocol_core::encode_session_ready(Source::Synthetic, None, 0)?;
    let finished = capture_protocol_core::encode_session_finished(5, 0.5, None)?;
    let (mut writer, mut reader) = UnixStream::pair()?;
    let mut combined = ready.clone();
    combined.extend_from_slice(&finished);
    let expected: Vec<CommonMessage> = {
        let mut expected = Vec::new();
        let mut last_sequence = 0;
        let mut cursor: &[u8] = &combined;
        while let Some(result) =
            capture_protocol_core::read_message(&mut cursor, &mut last_sequence)?
        {
            expected.push(result?);
        }
        expected
    };
    writer.write_all(&combined)?;
    drop(writer);
    let mut decoder = FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut actual = Vec::new();
    let mut buffer = [0u8; 7];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        let chunk = buffer
            .get(..read)
            .ok_or("read count must not exceed buffer length")?;
        decoder.feed(chunk, &mut actual)?;
    }
    decoder.finish()?;
    assert_eq!(actual, expected);
    assert_eq!(actual.len(), 2);
    assert_eq!(decoder.decoded_frames(), 2);
    Ok(())
}

#[test]
fn framing_handles_partial_multiple_oversized_and_truncated_unix_streams()
-> Result<(), Box<dyn std::error::Error>> {
    let ready = capture_protocol_core::encode_session_ready(Source::Synthetic, None, 0)?;
    let error = capture_protocol_core::encode_session_error("camera_read", "frame fault")?;
    let finished = capture_protocol_core::encode_session_finished(9, 0.25, None)?;
    let mut combined = ready.clone();
    combined.extend_from_slice(&error);
    combined.extend_from_slice(&finished);
    let (mut writer, mut reader) = UnixStream::pair()?;
    for chunk in combined.chunks(5) {
        writer.write_all(chunk)?;
        writer.flush()?;
    }
    drop(writer);
    let mut decoder = FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut decoded: Vec<CommonMessage> = Vec::new();
    let mut buffer = [0u8; 3];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        let chunk = buffer
            .get(..read)
            .ok_or("read count must not exceed buffer length")?;
        decoder.feed(chunk, &mut decoded)?;
    }
    decoder.finish()?;
    assert_eq!(decoded.len(), 3);
    let mut decoded_messages = decoded.iter();
    let ready_message = decoded_messages.next().ok_or("ready message expected")?;
    let error_message = decoded_messages.next().ok_or("error message expected")?;
    let finished_message = decoded_messages
        .next()
        .ok_or("finished message expected")?;
    assert!(matches!(ready_message, CommonMessage::Ready { .. }));
    assert!(matches!(error_message, CommonMessage::Error { .. }));
    assert!(matches!(
        finished_message,
        CommonMessage::Finished { .. }
    ));
    assert_eq!(decoder.decoded_frames(), 3);

    let (mut writer, mut reader) = UnixStream::pair()?;
    writer.write_all(&[0xff, 0xff, 0xff, 0xff])?;
    drop(writer);
    let mut oversized = FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut scratch = Vec::new();
    let mut buffer = [0u8; 4];
    let read = reader.read(&mut buffer)?;
    let chunk = buffer
        .get(..read)
        .ok_or("read count must not exceed buffer length")?;
    assert_eq!(
        oversized.feed(chunk, &mut scratch),
        Err(FramingFault::Protocol(ProtocolError::TooLarge))
    );

    let (mut writer, mut reader) = UnixStream::pair()?;
    writer.write_all(&[0x0a, 0x00, 0x00])?;
    drop(writer);
    let mut truncated_prefix =
        FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut read_all = Vec::new();
    reader.read_to_end(&mut read_all)?;
    truncated_prefix.feed(&read_all, &mut scratch)?;
    assert_eq!(
        truncated_prefix.finish(),
        Err(FramingFault::Trail { remaining: 3 })
    );

    let (mut writer, mut reader) = UnixStream::pair()?;
    let truncated_len = ready
        .len()
        .checked_sub(1)
        .ok_or("ready packet must contain at least one byte")?;
    let truncated_ready = ready
        .get(..truncated_len)
        .ok_or("truncated ready packet range must be valid")?;
    writer.write_all(truncated_ready)?;
    drop(writer);
    let mut truncated_payload =
        FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut read_all = Vec::new();
    reader.read_to_end(&mut read_all)?;
    truncated_payload.feed(&read_all, &mut scratch)?;
    assert_eq!(
        truncated_payload.finish(),
        Err(FramingFault::Trail {
            remaining: truncated_len
        })
    );

    let (mut writer, mut reader) = UnixStream::pair()?;
    writer.write_all(&ready)?;
    drop(writer);
    let mut bounded = FrameDecoder::new(16, 65536);
    let mut read_all = Vec::new();
    reader.read_to_end(&mut read_all)?;
    assert!(matches!(
        bounded.feed(&read_all, &mut scratch),
        Err(FramingFault::BufferLimit { limit: 16, .. })
    ));
    Ok(())
}

#[test]
fn custom_decoder_feed_uses_shared_framing_and_sequence_accounting()
-> Result<(), Box<dyn std::error::Error>> {
    let ready = capture_protocol_core::encode_session_ready(Source::Synthetic, None, 0)?;
    let finished = capture_protocol_core::encode_session_finished(4, 0.1, None)?;
    let mut combined = ready;
    combined.extend_from_slice(&finished);
    let (mut writer, mut reader) = UnixStream::pair()?;
    writer.write_all(&combined)?;
    drop(writer);
    let mut read_all = Vec::new();
    reader.read_to_end(&mut read_all)?;
    let mut decoder = FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut decoded = Vec::new();
    decoder.feed_with(&read_all, &mut decoded, |packet, last_sequence| {
        let message = capture_protocol_core::decode_size_prefixed(packet, last_sequence)?;
        Ok((message, *last_sequence))
    })?;
    decoder.finish()?;
    assert_eq!(decoded.len(), 2);
    let first_sequence = decoded
        .first()
        .map(|(_, sequence)| *sequence)
        .ok_or("first decoded message expected")?;
    let second_sequence = decoded
        .get(1)
        .map(|(_, sequence)| *sequence)
        .ok_or("second decoded message expected")?;
    assert_eq!(first_sequence, 0);
    assert_eq!(second_sequence, 0);
    assert_eq!(decoder.decoded_frames(), 2);
    Ok(())
}

#[test]
fn real_process_exit_matches_typed_process_table_transitions()
-> Result<(), Box<dyn std::error::Error>> {
    let mut command = Command::new("/usr/bin/true");
    let mut child = ChildGuard::spawn(&mut command)?;
    let pid = Pid(child.id()?);
    let raw_status = child.wait()?;
    let status = match raw_status.code() {
        Some(code) => ExitStatus::Code(code),
        None => ExitStatus::Signal(supervisor_core::Signal::Kill),
    };
    assert!(raw_status.success());
    let mut table = ProcessTable::new();
    let tracked = table.spawn(1)?;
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
    let record = table
        .record(tracked)
        .ok_or("tracked process must remain recorded")?;
    assert_eq!(record.phase, ProcessPhase::Reaped);
    Ok(())
}

#[test]
fn real_process_spawn_exit_reap_and_group_signal_match_process_table()
-> Result<(), Box<dyn std::error::Error>> {
    let mut failing = ProcessTable::new();
    let missing = failing.spawn(2)?;
    assert_eq!(
        failing.transition(missing, ProcessEvent::ExecFailed),
        Ok(ProcessPhase::Exited(ExitStatus::Code(127)))
    );
    assert_eq!(failing.reap(missing), Ok(ExitStatus::Code(127)));

    let mut shell_command = Command::new("/bin/sh");
    shell_command.args(["-c", "exit 7"]).process_group(0);
    let mut child = ChildGuard::spawn(&mut shell_command)?;
    let pid = Pid(child.id()?);
    let mut table = ProcessTable::new();
    table.track(pid, 3)?;
    assert_eq!(
        table.transition(pid, ProcessEvent::Exec),
        Ok(ProcessPhase::Running)
    );
    let raw = child.wait()?;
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
    let record = table
        .record(pid)
        .ok_or("exited process must remain recorded")?;
    assert_eq!(record.phase, ProcessPhase::Reaped);
    assert!(table.track(pid, 4).is_err());
    assert!(table.track(Pid(0), 4).is_err());

    let mut sleeper_command = Command::new("/bin/sleep");
    sleeper_command
        .arg("30")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut sleeper = ChildGuard::spawn(&mut sleeper_command)?;
    let sleeper_pid = Pid(sleeper.id()?);
    table.track(sleeper_pid, 4)?;
    assert_eq!(
        table.transition(sleeper_pid, ProcessEvent::Exec),
        Ok(ProcessPhase::Running)
    );
    let members = table.deliver_signal_to_group(sleeper_pid, Signal::Interrupt);
    assert_eq!(members, vec![sleeper_pid]);
    let sleeper_record = table
        .record(sleeper_pid)
        .ok_or("signalled process must remain recorded")?;
    assert_eq!(sleeper_record.last_signal, Some(Signal::Interrupt));
    let target = format!("-{sleeper_pid}");
    let signal_status = Command::new("/bin/kill")
        .args(["-s", "INT", target.as_str()])
        .status()?;
    assert!(signal_status.success());
    let raw = sleeper.wait()?;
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
    Ok(())
}

#[test]
fn control_pipe_core_drives_nonblocking_partial_writes_and_deadline()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut writer, mut reader) = UnixStream::pair()?;
    writer.set_nonblocking(true)?;
    let filler = [0u8; 65536];
    let mut filled = 0usize;
    loop {
        match writer.write(&filler) {
            Ok(written) => filled += written,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(format!("fill write failed: {error}").into()),
        }
    }
    assert!(filled > 0);
    let drained = filled.min(4096);
    let mut drain = vec![0u8; drained];
    reader.read_exact(&mut drain)?;

    let mut core = ControlPipeCore::new(
        50,
        capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES,
        capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES,
    );
    let packet = vec![9u8; capture_protocol_core::MAX_ENVELOPE_BYTES];
    core.enqueue(&packet, 10)?;
    assert_eq!(core.deadline_ns(), Some(60));
    let first = loop {
        match writer.write(core.remaining_bytes()) {
            Ok(0) => return Err("nonblocking write returned zero while pending".into()),
            Ok(written) => break written,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                return Err(
                    "expected partial progress after draining socket capacity".into(),
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(format!("partial write failed: {error}").into()),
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
            Ok(0) => return Err("nonblocking write returned zero while pending".into()),
            Ok(written) => {
                let progress = core.poll_write(written, 20)?;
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
            Err(error) => return Err(format!("backpressure probe failed: {error}").into()),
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
    Ok(())
}

#[test]
fn cleanup_escalation_orders_interrupt_then_kill_and_reaps_real_process_group()
-> Result<(), Box<dyn std::error::Error>> {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "trap '' INT; echo ready; exec /bin/sleep 30"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = ChildGuard::spawn(&mut command)?;
    let pid = Pid(child.id()?);
    let stdout = child.take_stdout()?;
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line)?;
    assert_eq!(line.trim(), "ready");

    let mut table = ProcessTable::new();
    table.track(pid, 7)?;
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
    assert_eq!(
        owner.stage(),
        CleanupStage::Graceful { deadline_ns: 1_010 }
    );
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
        .status()?;
    assert!(interrupt.success());
    assert!(child.try_wait()?.is_none());
    assert_eq!(
        owner.apply(CleanupEvent::InterruptDeadline { now_ns: 2_010 }, 2_010),
        Ok(CleanupEffect::SignalProcessGroup(Signal::Kill))
    );
    assert_eq!(owner.stage(), CleanupStage::Kill { deadline_ns: 3_010 });
    let members = table.deliver_signal_to_group(pid, Signal::Kill);
    assert_eq!(members, vec![pid]);
    let kill = Command::new("/bin/kill")
        .args(["-s", "KILL", target.as_str()])
        .status()?;
    assert!(kill.success());
    let raw = child.wait()?;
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
    let reaped = owner.reap_available(&mut table, 3_010)?;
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
    Ok(())
}

#[test]
fn wake_set_coalesces_distinct_reason_bits() -> Result<(), Box<dyn std::error::Error>> {
    let mut set = WakeSet::new();
    assert!(set.signal(SupervisorWake::Control));
    assert!(set.signal(SupervisorWake::StopWatchdog));
    assert!(!set.signal(SupervisorWake::Control));
    let reasons = set.take().ok_or("coalesced wake reasons expected")?;
    assert!(SupervisorWake::Control.present(reasons));
    assert!(SupervisorWake::StopWatchdog.present(reasons));
    assert!(!SupervisorWake::ChildExit.present(reasons));
    Ok(())
}
