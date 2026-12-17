use std::io::Write;
use std::os::unix::net::UnixStream;
use std::process::Command;

use capture_protocol_core::{CommonMessage, Source};
use supervisor_core::{
    ExitStatus, FrameDecoder, Pid, ProcessEvent, ProcessPhase, ProcessTable, SupervisorWake,
    WakeSet,
};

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
        use std::io::Read;
        let read = reader.read(&mut buffer).unwrap();
        if read == 0 {
            break;
        }
        decoder.feed(&buffer[..read], &mut actual).unwrap();
    }
    decoder.finish().unwrap();
    assert_eq!(actual, expected);
    assert_eq!(actual.len(), 2);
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
