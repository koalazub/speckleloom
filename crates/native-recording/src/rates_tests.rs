use super::*;

fn event(t_us: u64, on: bool) -> NativeEvent {
    NativeEvent {
        t_us,
        x: 0,
        y: 0,
        on,
    }
}

fn trigger(t_us: u64) -> NativeTrigger {
    NativeTrigger {
        t_us,
        id: 0,
        rising: true,
    }
}

#[test]
fn regression_and_finalized_bin_rejections_are_transactional() {
    let mut accumulator = Accumulator::default();
    accumulator
        .visit(&[event(8_000, true)], &[], &mut |_| Ok::<(), RateError>(()))
        .unwrap();
    let before = accumulator;
    assert_eq!(
        accumulator.validate(&[event(7_999, true)], &[]),
        Err(RateError::EventRegression)
    );
    assert_eq!(
        accumulator.validate(&[event(9_000, true), event(8_999, false)], &[]),
        Err(RateError::EventRegression)
    );
    assert_eq!(accumulator, before);
    accumulator.validate(&[], &[trigger(1_000)]).unwrap();
    accumulator
        .visit(&[], &[trigger(1_000)], &mut |_| Ok::<(), RateError>(()))
        .unwrap();
    assert_eq!(
        accumulator.validate(&[], &[trigger(999)]),
        Err(RateError::TriggerRegression)
    );
    assert_eq!(
        accumulator.validate(&[], &[trigger(2_000), trigger(1_999)]),
        Err(RateError::TriggerRegression)
    );
    accumulator
        .visit(
            &[event(20_000, true)],
            &[],
            &mut |_| Ok::<(), RateError>(()),
        )
        .unwrap();
    let before = accumulator;
    assert_eq!(
        accumulator.validate(&[], &[trigger(10_000), trigger(30_000)]),
        Err(RateError::FinalizedBin)
    );
    assert_eq!(accumulator, before);
}

#[test]
fn bin_count_overflow_preserves_pending_state_and_publishes_nothing() {
    let mut rates = DerivedRates::default();
    rates.accumulator.pending = Some(Bin {
        index: 0,
        counts: Counts {
            on: u128::from(u64::MAX),
            ..Counts::default()
        },
    });
    rates.seen = rates.accumulator.pending.unwrap().counts;
    let before = rates.accumulator;
    let mut payload = Vec::with_capacity(MAX_PAYLOAD_BYTES);
    rates
        .add(
            &[event(1, false), event(20_000, true)],
            &[],
            &mut payload,
            |_| panic!("overflow must be rejected before publication"),
        )
        .unwrap();
    assert_eq!(rates.error, Some(RateError::CountOverflow));
    assert_eq!(rates.accumulator, before);
    let mut metadata = BTreeMap::new();
    rates.append_metadata(&mut metadata);
    assert_eq!(
        metadata["derived_rate_stranded_events"],
        (u128::from(u64::MAX) + 2).to_string()
    );
    assert_eq!(metadata["derived_rate_published_events"], "0");
}

#[test]
fn sparse_maximum_gap_has_fixed_state_and_reuses_the_payload_allocation() {
    let mut rates = DerivedRates::default();
    let mut payload = Vec::with_capacity(MAX_PAYLOAD_BYTES);
    let pointer = payload.as_ptr();
    let mut rows = 0;
    rates
        .add(
            &[],
            &[trigger(7), trigger(u64::MAX)],
            &mut payload,
            |bytes| {
                assert_eq!(bytes.len(), 32);
                rows += 1;
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(
        rates.accumulator.empty_windows_omitted,
        u64::MAX / WINDOW_US - 1
    );
    assert_eq!(
        rates.accumulator.pending.unwrap().index,
        u64::MAX / WINDOW_US
    );
    rates
        .finish(&mut payload, |bytes| {
            assert_eq!(bytes.len(), 32);
            rows += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(rows, 2);
    assert_eq!(payload.as_ptr(), pointer);
    assert_eq!(payload.capacity(), MAX_PAYLOAD_BYTES);
    assert!(size_of::<DerivedRates>() < 1024);
}

#[test]
fn bounded_payload_output_failure_propagates_and_only_written_counts_are_published() {
    let mut rates = DerivedRates::default();
    let mut payload = Vec::with_capacity(MAX_PAYLOAD_BYTES);
    let events: Vec<_> = (0..2 * MAX_ROWS + 1)
        .map(|index| event(index as u64 * WINDOW_US, true))
        .collect();
    let mut calls = 0;
    let failure = rates
        .add(&events, &[], &mut payload, |bytes| {
            assert_eq!(bytes.len(), MAX_PAYLOAD_BYTES);
            calls += 1;
            if calls == 2 {
                Err("injected rate-message I/O failure".into())
            } else {
                Ok(())
            }
        })
        .unwrap_err();
    assert_eq!(failure, "injected rate-message I/O failure");
    assert_eq!(rates.published.on, MAX_ROWS as u128);
    assert!(rates.error.is_none());
    assert_eq!(payload.capacity(), MAX_PAYLOAD_BYTES);
}

#[test]
fn final_pending_output_failure_is_primary_and_finish_publishes_once() {
    for fail in [false, true] {
        let mut rates = DerivedRates::default();
        let mut payload = Vec::with_capacity(MAX_PAYLOAD_BYTES);
        rates
            .add(&[event(u64::MAX, true)], &[], &mut payload, |_| {
                panic!("pending bin")
            })
            .unwrap();
        let result = rates.finish(&mut payload, |_| {
            if fail {
                Err("final rate write failed".into())
            } else {
                Ok(())
            }
        });
        assert_eq!(result.is_err(), fail);
        assert_eq!(rates.published.on, u128::from(!fail));
        rates
            .finish(&mut payload, |_| panic!("duplicate publication"))
            .unwrap();
        assert_eq!(
            rates.accumulator.validate(&[], &[]),
            Err(RateError::Finished)
        );
    }
}
