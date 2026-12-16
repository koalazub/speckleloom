use std::{
    io,
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
};

use super::protocol::{self, ControlMessage, DecodeError};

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
    let (sender, receiver) = mpsc::sync_channel(protocol::MAX_CONTROL_QUEUE);
    let wake = sender.clone();
    thread::Builder::new()
        .name("replay-control-reader".to_owned())
        .spawn(move || control_reader(sender))
        .map_err(|error| format!("cannot start replay control reader: {error}"))?;
    Ok((receiver, wake))
}

fn control_reader(sender: SyncSender<ControlEvent>) {
    unsafe {
        let flags = libc::fcntl(libc::STDIN_FILENO, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(libc::STDIN_FILENO, libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
    }
    let stdin = io::stdin();
    let mut input = stdin.lock();
    loop {
        match protocol::read_packet(&mut input) {
            Ok(Some(bytes)) => match protocol::decode_control(&bytes) {
                Ok(message) => {
                    if sender.send(ControlEvent::Message(message)).is_err() {
                        return;
                    }
                }
                Err(error) => {
                    let fatal = error.fatal;
                    if sender.send(ControlEvent::Error(error)).is_err() {
                        return;
                    }
                    if fatal {
                        return;
                    }
                }
            },
            Ok(None) => {
                let _ = sender.send(ControlEvent::Eof);
                return;
            }
            Err(error) => {
                let _ = sender.send(ControlEvent::Error(DecodeError {
                    category: "control",
                    message: format!("control input failed: {error}"),
                    fatal: true,
                }));
                return;
            }
        }
    }
}
