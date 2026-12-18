use std::env;
use std::io::{self, Write};
use std::path::Path;
use std::thread;
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(invoked) = env::args_os().next() else {
        return Err("test child requires argv[0]".into());
    };
    let name = match Path::new(&invoked)
        .file_name()
        .and_then(|name| name.to_str())
    {
        Some(name) => name,
        None => "",
    };
    match name {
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
            io::stdout().flush()?;
            loop {
                thread::sleep(Duration::from_secs(1));
            }
        }
        "slow-native-event-cli" => loop {
            thread::sleep(Duration::from_millis(50));
        },
        "voice-hex-fixture" => {
            println!("start recording");
            io::stdout().flush()?;
        }
        _ => {}
    }
    Ok(())
}
