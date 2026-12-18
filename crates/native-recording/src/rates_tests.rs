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
fn regression_and_finalized_bin_rejections_are_transactional(
) -> Result<(), Box<dyn std::error::Error>> {
    let mut accumulator = Accumulator::default();
    accumulator.visit(
        &[event(8_000, true)],
        &[],
        &mut |_| Ok::<(), RateError>(()),
    )?;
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
    accumulator.validate(&[], &[trigger(1_000)])?;
    accumulator.visit(&[], &[trigger(1_000)], &mut |_| Ok::<(), RateError>(()))?;
    assert_eq!(
        accumulator.validate(&[], &[trigger(999)]),
        Err(RateError::TriggerRegression)
    );
    assert_eq!(
        accumulator.validate(&[], &[trigger(2_000), trigger(1_999)]),
        Err(RateError::TriggerRegression)
    );
    accumulator.visit(
        &[event(20_000, true)],
        &[],
        &mut |_| Ok::<(), RateError>(()),
    )?;
    let before = accumulator;
    assert_eq!(
        accumulator.validate(&[], &[trigger(10_000), trigger(30_000)]),
        Err(RateError::FinalizedBin)
    );
    assert_eq!(accumulator, before);
    Ok(())
}

#[test]
fn bin_count_overflow_preserves_pending_state_and_publishes_nothing(
) -> Result<(), Box<dyn std::error::Error>> {
    let mut rates = DerivedRates::default();
    rates.accumulator.pending = Some(Bin {
        index: 0,
        counts: Counts {
            on: u128::from(u64::MAX),
            ..Counts::default()
        },
    });
    rates.seen = rates
        .accumulator
        .pending
        .ok_or("pending rate bin was not installed")?
        .counts;
    let before = rates.accumulator;
    let mut payload = Vec::with_capacity(MAX_PAYLOAD_BYTES);
    rates.add(
        &[event(1, false), event(20_000, true)],
        &[],
        &mut payload,
        |_| -> Result<(), Box<dyn std::error::Error>> {
            Err("overflow must be rejected before publication".into())
        },
    )?;
    assert_eq!(rates.error, Some(RateError::CountOverflow));
    assert_eq!(rates.accumulator, before);
    let mut metadata = BTreeMap::new();
    rates.append_metadata(&mut metadata);
    let stranded = metadata
        .get("derived_rate_stranded_events")
        .ok_or("derived_rate_stranded_events metadata is missing")?;
    assert_eq!(stranded, &(u128::from(u64::MAX) + 2).to_string());
    let published = metadata
        .get("derived_rate_published_events")
        .ok_or("derived_rate_published_events metadata is missing")?;
    assert_eq!(published.as_str(), "0");
    Ok(())
}

#[test]
fn sparse_maximum_gap_has_fixed_state_and_reuses_the_payload_allocation(
) -> Result<(), Box<dyn std::error::Error>> {
    let mut rates = DerivedRates::default();
    let mut payload = Vec::with_capacity(MAX_PAYLOAD_BYTES);
    let pointer = payload.as_ptr();
    let mut rows = 0;
    rates.add(
        &[],
        &[trigger(7), trigger(u64::MAX)],
        &mut payload,
        |bytes| -> Result<(), Box<dyn std::error::Error>> {
            assert_eq!(bytes.len(), 32);
            rows += 1;
            Ok(())
        },
    )?;
    assert_eq!(
        rates.accumulator.empty_windows_omitted,
        u64::MAX / WINDOW_US - 1
    );
    let pending = rates
        .accumulator
        .pending
        .ok_or("maximum-gap pending rate bin is missing")?;
    assert_eq!(pending.index, u64::MAX / WINDOW_US);
    rates.finish(
        &mut payload,
        |bytes| -> Result<(), Box<dyn std::error::Error>> {
            assert_eq!(bytes.len(), 32);
            rows += 1;
            Ok(())
        },
    )?;
    assert_eq!(rows, 2);
    assert_eq!(payload.as_ptr(), pointer);
    assert_eq!(payload.capacity(), MAX_PAYLOAD_BYTES);
    assert!(size_of::<DerivedRates>() < 1024);
    Ok(())
}

#[test]
fn bounded_payload_output_failure_propagates_and_only_written_counts_are_published(
) -> Result<(), Box<dyn std::error::Error>> {
    let mut rates = DerivedRates::default();
    let mut payload = Vec::with_capacity(MAX_PAYLOAD_BYTES);
    let events: Vec<_> = (0..2 * MAX_ROWS + 1)
        .map(|index| event(index as u64 * WINDOW_US, true))
        .collect();
    let mut calls = 0;
    let failure = match rates.add(
        &events,
        &[],
        &mut payload,
        |bytes| -> Result<(), Box<dyn std::error::Error>> {
            assert_eq!(bytes.len(), MAX_PAYLOAD_BYTES);
            calls += 1;
            if calls == 2 {
                Err("injected rate-message I/O failure".into())
            } else {
                Ok(())
            }
        },
    ) {
        Ok(()) => {
            return Err("injected bounded payload output failure was not propagated".into());
        }
        Err(error) => error,
    };
    assert_eq!(failure.to_string(), "injected rate-message I/O failure");
    assert_eq!(rates.published.on, MAX_ROWS as u128);
    assert!(rates.error.is_none());
    assert_eq!(payload.capacity(), MAX_PAYLOAD_BYTES);
    Ok(())
}

#[test]
fn final_pending_output_failure_is_primary_and_finish_publishes_once(
) -> Result<(), Box<dyn std::error::Error>> {
    for fail in [false, true] {
        let mut rates = DerivedRates::default();
        let mut payload = Vec::with_capacity(MAX_PAYLOAD_BYTES);
        rates.add(
            &[event(u64::MAX, true)],
            &[],
            &mut payload,
            |_| -> Result<(), Box<dyn std::error::Error>> {
                Err("pending bin must not be published by add".into())
            },
        )?;
        let result = rates.finish(
            &mut payload,
            |_| -> Result<(), Box<dyn std::error::Error>> {
                if fail {
                    Err("final rate write failed".into())
                } else {
                    Ok(())
                }
            },
        );
        match result {
            Ok(()) => assert!(!fail),
            Err(error) => {
                assert!(fail);
                assert_eq!(error.to_string(), "final rate write failed");
            }
        }
        assert_eq!(rates.published.on, u128::from(!fail));
        rates.finish(
            &mut payload,
            |_| -> Result<(), Box<dyn std::error::Error>> {
                Err("duplicate rate publication must not publish".into())
            },
        )?;
        assert_eq!(
            rates.accumulator.validate(&[], &[]),
            Err(RateError::Finished)
        );
    }
    Ok(())
}
