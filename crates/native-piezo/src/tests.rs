use super::discovery::{port_is_piezo, select_piezo_port};
use super::sample::LineBuffer;
use super::*;
use native_stream_types::PiezoSample;
use serialport::SerialPortType;

#[test]
fn parse_accepts_valid_sample_lines() {
    assert_eq!(parse_sample_line("12345,32768"), Some((12345, 32768)));
    assert_eq!(parse_sample_line(" 0,0\n"), Some((0, 0)));
}

#[test]
fn parse_rejects_headers_garbage_and_overflow() {
    for line in [
        "",
        "# piezo-rp2040 v1",
        ">>>",
        "1,2,3",
        "1,65536",
        "1073741824,100",
    ] {
        assert_eq!(parse_sample_line(line), None, "{line}");
    }
}

#[test]
fn unwrap_crosses_ticks_wrap() {
    let mut unwrapper = TickUnwrapper::default();
    assert_eq!(unwrapper.push(1_073_741_600), 1_073_741_600);
    assert_eq!(unwrapper.push(1_073_741_700), 1_073_741_700);
    assert_eq!(unwrapper.push(50), TICKS_PERIOD_US + 50);
    assert_eq!(unwrapper.push(150), TICKS_PERIOD_US + 150);
}

#[test]
fn phase_transitions_accept_valid_paths_and_reject_invalid() {
    let mut phase = PiezoPhase::Absent;
    assert!(
        phase
            .transition(PiezoPhase::Streaming { port: "p".into() })
            .is_err()
    );
    assert!(
        phase
            .transition(PiezoPhase::Connecting { port: "p".into() })
            .is_ok()
    );
    assert!(
        phase
            .transition(PiezoPhase::Streaming { port: "p".into() })
            .is_ok()
    );
    assert!(
        phase
            .transition(PiezoPhase::Connecting { port: "p".into() })
            .is_err()
    );
    assert!(phase.transition(PiezoPhase::Absent).is_ok());
    assert_eq!(phase, PiezoPhase::Absent);
}

#[test]
fn control_stopping_state_preserves_last_phase_until_acknowledged() {
    let control = phase::PiezoControl::active(PiezoPhase::Connecting { port: "p".into() });
    assert!(!control.is_stop_requested());
    control
        .transition(PiezoPhase::Streaming { port: "p".into() })
        .unwrap();
    control.request_stop();
    assert!(control.is_stop_requested());
    assert_eq!(control.phase(), PiezoPhase::Streaming { port: "p".into() });
    control.transition(PiezoPhase::Absent).unwrap();
    assert_eq!(control.phase(), PiezoPhase::Absent);
    assert!(control.is_stop_requested());
}

#[test]
fn tick_unwrapper_never_regresses_on_small_backward_jitter() {
    let mut unwrapper = TickUnwrapper::default();
    assert_eq!(unwrapper.push(1_000), 1_000);
    assert_eq!(unwrapper.push(900), 1_000);
    assert_eq!(unwrapper.push(950), 1_000);
    assert_eq!(unwrapper.push(1_050), 1_050);
    assert_eq!(unwrapper.push(1_070), 1_070);
}

#[test]
fn line_buffer_drops_oversized_lines_and_resynchronises_on_newline() {
    let mut lines = LineBuffer::default();
    lines.push(&vec![b'A'; 2_000]);
    lines.push(b"\n123,456\n");
    assert_eq!(lines.take_lines(), vec!["123,456".to_owned()]);
}

#[test]
fn stalled_piezo_consumer_fails_batch_delivery_without_blocking() {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let mut batch = vec![PiezoSample {
        device_us: 10,
        raw: 100,
        host_mono_ns: 20,
    }];
    let mut started = std::time::Instant::now();
    crate::reader::send_batch(&sender, &mut batch, &mut started).unwrap();
    assert!(batch.is_empty());
    batch.push(PiezoSample {
        device_us: 30,
        raw: 200,
        host_mono_ns: 40,
    });
    let error = crate::reader::send_batch(&sender, &mut batch, &mut started)
        .expect_err("a full bounded channel must fail visibly");
    assert!(error.contains("consumer stalled"));
    assert!(batch.is_empty());
    drop(receiver);
}

#[test]
fn port_matching_uses_raspberry_pi_usb_ids() {
    let piezo = serialport::SerialPortInfo {
        port_name: "/dev/cu.usbmodem1101".into(),
        port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid: 0x2E8A,
            pid: 0x101F,
            serial_number: Some("50543165407c961c".into()),
            manufacturer: Some("MicroPython".into()),
            product: Some("Board in FS mode".into()),
        }),
    };
    assert!(port_is_piezo(&piezo));
    let micropython_cdc = serialport::SerialPortInfo {
        port_name: "/dev/cu.usbmodem1101".into(),
        port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid: 0x2E8A,
            pid: 0x0005,
            serial_number: Some("50543165407c961c".into()),
            manufacturer: Some("MicroPython".into()),
            product: Some("MicroPython Board in FS mode".into()),
        }),
    };
    assert!(port_is_piezo(&micropython_cdc));
    let other = serialport::SerialPortInfo {
        port_name: "/dev/cu.usbserial-1".into(),
        port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid: 0x0403,
            pid: 0x6001,
            serial_number: None,
            manufacturer: None,
            product: None,
        }),
    };
    assert!(!port_is_piezo(&other));
}

fn piezo_port(port_name: &str, serial_number: Option<&str>) -> serialport::SerialPortInfo {
    serialport::SerialPortInfo {
        port_name: port_name.into(),
        port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid: 0x2E8A,
            pid: 0x101F,
            serial_number: serial_number.map(str::to_owned),
            manufacturer: Some("MicroPython".into()),
            product: Some("Board in FS mode".into()),
        }),
    }
}

#[test]
fn discovery_collapses_cu_tty_siblings_of_one_piezo_device() {
    let selected = select_piezo_port(vec![
        piezo_port("/dev/tty.usbmodem12101", Some("50543165407c961c")),
        piezo_port("/dev/cu.usbmodem12101", Some("50543165407c961c")),
    ])
    .expect("cu/tty siblings are one device");
    assert_eq!(selected.as_deref(), Some("/dev/cu.usbmodem12101"));
}

#[test]
fn discovery_collapses_cu_tty_siblings_without_serial_number() {
    for ports in [
        vec![
            piezo_port("/dev/cu.usbmodem12101", None),
            piezo_port("/dev/tty.usbmodem12101", None),
        ],
        vec![
            piezo_port("/dev/tty.usbmodem12101", None),
            piezo_port("/dev/cu.usbmodem12101", None),
        ],
    ] {
        let selected = select_piezo_port(ports).expect("node aliases are one device");
        assert_eq!(selected.as_deref(), Some("/dev/cu.usbmodem12101"));
    }
}

#[test]
fn discovery_prefers_callout_node_in_any_enumeration_order() {
    for ports in [
        vec![
            piezo_port("/dev/cu.usbmodem12101", Some("serial-a")),
            piezo_port("/dev/tty.usbmodem12101", Some("serial-a")),
        ],
        vec![
            piezo_port("/dev/tty.usbmodem12101", Some("serial-a")),
            piezo_port("/dev/cu.usbmodem12101", Some("serial-a")),
        ],
    ] {
        let selected = select_piezo_port(ports).expect("cu/tty aliases collapse");
        assert_eq!(selected.as_deref(), Some("/dev/cu.usbmodem12101"));
    }
    let tty_only = select_piezo_port(vec![piezo_port("/dev/tty.usbmodem12101", Some("serial-a"))])
        .expect("a single tty node is unambiguous");
    assert_eq!(tty_only.as_deref(), Some("/dev/tty.usbmodem12101"));
}

#[test]
fn discovery_rejects_distinct_piezo_devices_without_guessing() {
    let error = select_piezo_port(vec![
        piezo_port("/dev/cu.usbmodem12101", Some("serial-a")),
        piezo_port("/dev/tty.usbmodem12101", Some("serial-a")),
        piezo_port("/dev/cu.usbmodem12102", Some("serial-b")),
    ])
    .expect_err("two physical devices remain ambiguous");
    assert_eq!(
        error,
        "multiple piezo serial port candidates: /dev/cu.usbmodem12101, /dev/cu.usbmodem12102"
    );
}

#[test]
fn discovery_reports_distinct_devices_deterministically_in_any_order() {
    let ports = vec![
        piezo_port("/dev/tty.usbmodem12102", Some("serial-b")),
        piezo_port("/dev/cu.usbmodem12101", Some("serial-a")),
        piezo_port("/dev/tty.usbmodem12101", Some("serial-a")),
        piezo_port("/dev/cu.usbmodem12102", Some("serial-b")),
    ];
    let error = select_piezo_port(ports).expect_err("two physical devices remain ambiguous");
    assert_eq!(
        error,
        "multiple piezo serial port candidates: /dev/cu.usbmodem12101, /dev/cu.usbmodem12102"
    );

    let serialless_siblings = vec![
        piezo_port("/dev/cu.usbmodem12102", None),
        piezo_port("/dev/tty.usbmodem12101", None),
        piezo_port("/dev/cu.usbmodem12101", None),
        piezo_port("/dev/tty.usbmodem12102", None),
    ];
    let error =
        select_piezo_port(serialless_siblings).expect_err("two physical devices remain ambiguous");
    assert_eq!(
        error,
        "multiple piezo serial port candidates: /dev/cu.usbmodem12101, /dev/cu.usbmodem12102"
    );
}

#[test]
fn discovery_prefers_specific_piezo_usb_identity_over_fallback_identity() {
    let specific = serialport::SerialPortInfo {
        port_name: "/dev/cu.usbmodem-special".into(),
        port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid: 0x2E8A,
            pid: 0x101F,
            serial_number: Some("piezo".into()),
            manufacturer: None,
            product: None,
        }),
    };
    let fallback = serialport::SerialPortInfo {
        port_name: "/dev/cu.usbmodem-fallback".into(),
        port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid: 0x2E8A,
            pid: 0x0005,
            serial_number: Some("other".into()),
            manufacturer: Some("MicroPython".into()),
            product: Some("MicroPython Board in FS mode".into()),
        }),
    };
    let selected = select_piezo_port(vec![fallback, specific]).expect("priority selection");
    assert_eq!(selected.as_deref(), Some("/dev/cu.usbmodem-special"));
}
