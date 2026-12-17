use std::{
    io,
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
};

use super::protocol::{self, ControlMessage, DecodeError, DiagnosticCategory};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum ControlEvent {
    Message(ControlMessage),
    Error(DecodeError),
    Eof,
    OutputFailed(String),
    ExportFinished(u64),
}

pub(super) fn start_control_reader()
-> Result<(Receiver<ControlEvent>, SyncSender<ControlEvent>), String> {
    configure_control_input(libc::STDIN_FILENO)?;
    let (sender, receiver) = mpsc::sync_channel(protocol::MAX_CONTROL_QUEUE);
    let wake = sender.clone();
    thread::Builder::new()
        .name("replay-control-reader".to_owned())
        .spawn(move || control_reader(sender))
        .map_err(|error| format!("cannot start replay control reader: {error}"))?;
    Ok((receiver, wake))
}

fn configure_control_input(fd: libc::c_int) -> Result<(), String> {
    crate::unix_lifecycle::set_nonblocking(fd, crate::unix_lifecycle::NonBlocking::Disabled)
        .map_err(|error| format!("cannot configure replay control input: {error}"))
}

fn send_or_disconnect(sender: &SyncSender<ControlEvent>, event: ControlEvent) -> bool {
    sender.send(event).is_ok()
}

fn control_reader(sender: SyncSender<ControlEvent>) {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let terminal = loop {
        match protocol::read_packet(&mut input) {
            Ok(Some(bytes)) => match protocol::decode_control(&bytes) {
                Ok(message) => {
                    if !send_or_disconnect(&sender, ControlEvent::Message(message)) {
                        return;
                    }
                }
                Err(error) => {
                    let fatal = error.fatal;
                    if !send_or_disconnect(&sender, ControlEvent::Error(error)) {
                        return;
                    }
                    if fatal {
                        return;
                    }
                }
            },
            Ok(None) => break ControlEvent::Eof,
            Err(error) => {
                break ControlEvent::Error(DecodeError {
                    category: DiagnosticCategory::Control,
                    message: format!("control input failed: {error}"),
                    fatal: true,
                    cause: None,
                });
            }
        }
    };
    send_or_disconnect(&sender, terminal);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_input_configuration_failure_is_propagated() {
        let error = configure_control_input(-1).unwrap_err();
        assert!(
            error.contains("cannot configure replay control input"),
            "{error}"
        );
    }

    #[test]
    fn disconnected_control_receiver_reports_undeliverable_event() {
        let (sender, receiver) = mpsc::sync_channel(1);
        drop(receiver);
        assert!(!send_or_disconnect(&sender, ControlEvent::Eof));
    }
}
