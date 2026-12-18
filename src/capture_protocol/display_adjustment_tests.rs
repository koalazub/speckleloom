use super::*;

fn fixtures() -> Vec<Option<DisplayAdjustmentDiagnostics>> {
    use wire::{
        DisplayAdjustmentProvenance as P, DisplayAdjustmentReason as R, DisplayMode as M,
        DisplayPreset as S,
    };
    vec![
        None,
        Some((
            75,
            M::Manual,
            S::Context,
            R::Manual,
            P::ManualRequest,
            Some(0),
            None,
        )),
        Some((
            50,
            M::Automatic,
            S::Balanced,
            R::AwaitingStatistics,
            P::ApplicationPolicy,
            Some(0),
            None,
        )),
        Some((
            25,
            M::Automatic,
            S::Detail,
            R::TargetEventCount,
            P::EventBatchSensorClock,
            Some(9),
            Some(0.1),
        )),
        Some((
            5,
            M::Automatic,
            S::Balanced,
            R::MinimumWindow,
            P::EventBatchSensorClock,
            Some(1),
            Some(1.001),
        )),
        Some((
            1000,
            M::Automatic,
            S::Context,
            R::MaximumWindow,
            P::EventBatchSensorClock,
            Some(2),
            Some(0.002),
        )),
        Some((
            50,
            M::Automatic,
            S::Balanced,
            R::Unknown,
            P::Unknown,
            None,
            None,
        )),
    ]
    .into_iter()
    .map(|item| {
        item.map(
            |(
                applied_accumulation_ms,
                mode,
                preset,
                reason,
                provenance,
                observed_batches,
                median_events_per_us,
            )| DisplayAdjustmentDiagnostics {
                applied_accumulation_ms,
                mode,
                preset,
                reason,
                provenance,
                observed_batches,
                median_events_per_us,
            },
        )
    })
    .collect()
}

fn packet(value: Option<&DisplayAdjustmentDiagnostics>) -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let display_adjustment = value.map(|value| {
        wire::DisplayAdjustmentDiagnostics::create(
            &mut builder,
            &wire::DisplayAdjustmentDiagnosticsArgs {
                applied_accumulation_ms: value.applied_accumulation_ms,
                mode: value.mode.into(),
                preset: value.preset.into(),
                reason: value.reason.into(),
                provenance: value.provenance.into(),
                observed_batches: value.observed_batches,
                median_events_per_us: value.median_events_per_us,
            },
        )
    });
    let preview = wire::PreviewDiagnostics::create(
        &mut builder,
        &wire::PreviewDiagnosticsArgs {
            display_adjustment,
            ..Default::default()
        },
    );
    let diagnostics = wire::Diagnostics::create(
        &mut builder,
        &wire::DiagnosticsArgs {
            preview: Some(preview),
            ..Default::default()
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::Diagnostics,
            payload: Some(diagnostics.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

#[test]
fn display_diagnostics_absent_and_known_values_round_trip_in_rust() {
    let expected = fixtures();
    let mut encoded = Vec::new();
    for fixture in &expected {
        encoded.extend(packet(fixture.as_ref()));
    }
    let mut reader = std::io::Cursor::new(encoded);
    let mut sequence = 42;
    for fixture in expected {
        let Message::Diagnostics(actual) = read_message(&mut reader, &mut sequence)
            .expect("display adjustment test operation")
            .expect("display adjustment test operation")
            .expect("display adjustment test operation")
        else {
            panic!("diagnostics");
        };
        assert_eq!(actual.preview.display_adjustment, fixture);
    }
    assert!(
        read_message(&mut reader, &mut sequence)
            .expect("display adjustment test operation")
            .is_none()
    );
}

#[test]
fn display_diagnostics_decode_rejects_unknown_wire_enums() {
    fn raw_packet(
        mode: wire::raw::DisplayMode,
        preset: wire::raw::DisplayPreset,
        reason: wire::raw::DisplayAdjustmentReason,
        provenance: wire::raw::DisplayAdjustmentProvenance,
    ) -> Vec<u8> {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let display_adjustment = wire::DisplayAdjustmentDiagnostics::create(
            &mut builder,
            &wire::DisplayAdjustmentDiagnosticsArgs {
                applied_accumulation_ms: 5,
                mode,
                preset,
                reason,
                provenance,
                observed_batches: None,
                median_events_per_us: None,
            },
        );
        let preview = wire::PreviewDiagnostics::create(
            &mut builder,
            &wire::PreviewDiagnosticsArgs {
                display_adjustment: Some(display_adjustment),
                ..Default::default()
            },
        );
        let diagnostics = wire::Diagnostics::create(
            &mut builder,
            &wire::DiagnosticsArgs {
                preview: Some(preview),
                ..Default::default()
            },
        );
        let envelope = wire::Envelope::create(
            &mut builder,
            &wire::EnvelopeArgs {
                version: 1,
                payload_type: wire::Payload::Diagnostics,
                payload: Some(diagnostics.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        builder.finished_data().to_vec()
    }
    let valid = || {
        (
            wire::raw::DisplayMode::Automatic,
            wire::raw::DisplayPreset::Balanced,
            wire::raw::DisplayAdjustmentReason::TargetEventCount,
            wire::raw::DisplayAdjustmentProvenance::ApplicationPolicy,
        )
    };
    let (mode, preset, reason, provenance) = valid();
    let invalid = [
        (
            raw_packet(wire::raw::DisplayMode(2), preset, reason, provenance),
            "DisplayMode",
            2,
        ),
        (
            raw_packet(mode, wire::raw::DisplayPreset(3), reason, provenance),
            "DisplayPreset",
            3,
        ),
        (
            raw_packet(
                mode,
                preset,
                wire::raw::DisplayAdjustmentReason(6),
                provenance,
            ),
            "DisplayAdjustmentReason",
            6,
        ),
        (
            raw_packet(
                mode,
                preset,
                reason,
                wire::raw::DisplayAdjustmentProvenance(4),
            ),
            "DisplayAdjustmentProvenance",
            4,
        ),
    ];
    for (packet, enum_name, raw) in invalid {
        let mut sequence = 42;
        assert_eq!(
            decode_size_prefixed(&packet, &mut sequence),
            Err(ProtocolError::UnknownEnum(
                capture_protocol_core::UnknownWireEnum { enum_name, raw }
            ))
        );
        assert_eq!(sequence, 42);
    }
}

#[test]
fn display_diagnostics_reject_invalid_windows_and_nonfinite_rates() {
    let original = fixtures()[3]
        .clone()
        .expect("display adjustment test operation");
    let mut invalid = Vec::new();
    for window in [0, 10_001] {
        invalid.push(DisplayAdjustmentDiagnostics {
            applied_accumulation_ms: window,
            ..original.clone()
        });
    }
    invalid.push(DisplayAdjustmentDiagnostics {
        observed_batches: Some(0),
        ..original.clone()
    });
    for rate in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        invalid.push(DisplayAdjustmentDiagnostics {
            median_events_per_us: Some(rate),
            ..original.clone()
        });
    }
    for value in invalid {
        let mut sequence = 42;
        assert_eq!(
            decode_size_prefixed(&packet(Some(&value)), &mut sequence),
            Err(ProtocolError::InvalidDisplayAdjustment)
        );
        assert_eq!(sequence, 42);
    }
}
