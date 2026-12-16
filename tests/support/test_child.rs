use std::env;
use std::io::{self, Write};
use std::path::Path;
use std::thread;
use std::time::Duration;

fn main() {
    let name = env::args()
        .next()
        .and_then(|value| {
            Path::new(&value)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    match name.as_str() {
        "failing-event-cli" => {
            eprintln!("prophesee-events: fixture MCAP failure");
            std::process::exit(1);
        }
        "reporting-event-cli" => {
            println!("PCAP_EVENT_SOURCE_VIEWER\t4321");
            println!("PCAP_EVENT_SOURCE_VIEWER\t9999");
        }
        "early-exit-event-cli" => {
            eprintln!(
                "prophesee-events: Rerun exited before opening the original source: exit status: 1"
            );
            std::process::exit(1);
        }
        "owned-cli" => {
            unsafe {
                libc::signal(libc::SIGINT, libc::SIG_IGN);
            }
            println!("CLOSE_JOB_PID={}", std::process::id());
            io::stdout().flush().expect("flush test child pid");
            loop {
                thread::sleep(Duration::from_secs(1));
            }
        }
        "slow-native-event-cli" => loop {
            thread::sleep(Duration::from_millis(50));
        },
        "voice-hex-fixture" => {
            println!("start recording");
            io::stdout()
                .flush()
                .expect("flush voice hex fixture output");
        }
        _ => {}
    }
}
