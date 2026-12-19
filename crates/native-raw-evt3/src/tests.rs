use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::format::{
    ATTACHMENT_ENTRY_HEADER_BYTES, ATTACHMENT_MAGIC, BLOCK_BODY_BYTES, BLOCK_MAGIC,
    COMPLETION_BODY_BYTES, COMPLETION_RECORD_BYTES, Crc32, FILE_HEADER_FIXED_BYTES, FILE_MAGIC,
    RECORD_HEADER_BYTES, RECORD_TRAILER_BYTES,
};
use crate::writer::EvidenceSink;
use crate::{
    AdmissionError, AttachmentKind, CONTAINER_NAME, CONTAINER_NAME_LEGACY, CONTAINER_VERSION,
    CompletionTimestampError, ContainerVersion, Evt3Encoding, Evt3InitialState,
    Evt3TimestampStateError, GeometryErrorContext, HostClockContract, HostReceipt,
    IncompleteReason, InitialStateError, ManifestEntry, RawEvt3Attachment, RawEvt3Error,
    RawEvt3Outcome, RawEvt3PoolConfig, RawEvt3Receipt, RawEvt3Spec, RawEvt3Stream,
    RawEvt3StreamItem, RawEvt3Writer, RecoveredRecording, RecoveryIssue, RecoveryOutcome,
    SensorClockStartMicros, SensorGeometry, SinkError, SourceIdentity, SourceKind, SourceModel,
};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

type ErrorPredicate = fn(&RawEvt3Error) -> bool;
type InitialStateCase = (&'static str, ErrorPredicate);
type AdmissionCase = (&'static str, Vec<u8>, IncompleteReason, HostReceipt);

struct TestDirectory {
    path: PathBuf,
}

impl TestDirectory {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let unique = NEXT_DIRECTORY.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "native-raw-evt3-{}-{unique}-{nanos}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        match fs::remove_dir_all(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => eprintln!(
                "failed to remove test directory {}: {error}",
                self.path.display()
            ),
        }
    }
}

fn source() -> Result<SourceIdentity, Box<dyn std::error::Error>> {
    Ok(SourceIdentity::new(
        SourceKind::Camera,
        SourceModel::PropheseeEvk4,
        "Prophesee EVK4",
        "EVK4-0001",
    )?)
}

fn spec() -> Result<RawEvt3Spec, Box<dyn std::error::Error>> {
    Ok(RawEvt3Spec::new(
        source()?,
        SensorGeometry::new(1280, 720)?,
        1_700_000_000_000_000_000,
        [0x11; 16],
    )
    .with_manifest_entries(vec![
        ManifestEntry::new("config.biases.pr", "12"),
        ManifestEntry::new("provenance.driver_version", "0.17.0"),
    ]))
}

fn pool(
    slots: usize,
    block_capacity_bytes: usize,
) -> Result<RawEvt3PoolConfig, Box<dyn std::error::Error>> {
    Ok(RawEvt3PoolConfig::new(slots, block_capacity_bytes)?)
}

fn payload(length: usize, seed: u64) -> Vec<u8> {
    (0..length)
        .map(|index| ((index as u64 * 31 + seed) % 251) as u8)
        .collect()
}

fn receipt(index: u64) -> HostReceipt {
    HostReceipt {
        unix_ns: 1_700_000_001_000_000_000 + index * 1000,
        monotonic_ns: index * 1_000_000,
    }
}

fn write_blocks(
    path: &Path,
    payloads: &[Vec<u8>],
) -> Result<RawEvt3Receipt, Box<dyn std::error::Error>> {
    let writer = RawEvt3Writer::create(path, spec()?, pool(4, 128)?)?;
    for (index, block) in payloads.iter().enumerate() {
        writer.admit_block(receipt(index as u64), block)?;
    }
    Ok(writer.finish())
}

fn complete_marker(
    receipt: &RawEvt3Receipt,
) -> Result<crate::CompletionMarker, Box<dyn std::error::Error>> {
    match &receipt.outcome {
        RawEvt3Outcome::Complete(marker) => Ok(*marker),
        RawEvt3Outcome::Incomplete(reason) => {
            Err(io::Error::other(format!("expected completion, got {reason}")).into())
        }
    }
}

fn incomplete_reason(
    receipt: &RawEvt3Receipt,
) -> Result<&IncompleteReason, Box<dyn std::error::Error>> {
    match &receipt.outcome {
        RawEvt3Outcome::Complete(_) => {
            Err(io::Error::other("expected an incomplete receipt").into())
        }
        RawEvt3Outcome::Incomplete(reason) => Ok(reason),
    }
}

fn byte_range(
    bytes: &[u8],
    start: usize,
    length: usize,
) -> Result<&[u8], Box<dyn std::error::Error>> {
    let end = start
        .checked_add(length)
        .ok_or_else(|| io::Error::other("byte range overflow"))?;
    let slice = bytes
        .get(start..end)
        .ok_or_else(|| io::Error::other("byte range is absent"))?;
    Ok(slice)
}

fn byte_range_mut(
    bytes: &mut [u8],
    start: usize,
    length: usize,
) -> Result<&mut [u8], Box<dyn std::error::Error>> {
    let end = start
        .checked_add(length)
        .ok_or_else(|| io::Error::other("byte range overflow"))?;
    let slice = bytes
        .get_mut(start..end)
        .ok_or_else(|| io::Error::other("byte range is absent"))?;
    Ok(slice)
}

fn write_bytes(
    bytes: &mut [u8],
    start: usize,
    replacement: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    byte_range_mut(bytes, start, replacement.len())?.copy_from_slice(replacement);
    Ok(())
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, Box<dyn std::error::Error>> {
    let slice = byte_range(bytes, offset, 2)?;
    let value: [u8; 2] = match slice.try_into() {
        Ok(value) => value,
        Err(_) => return Err(io::Error::other("two-byte field has the wrong length").into()),
    };
    Ok(u16::from_le_bytes(value))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, Box<dyn std::error::Error>> {
    let slice = byte_range(bytes, offset, 4)?;
    let value: [u8; 4] = match slice.try_into() {
        Ok(value) => value,
        Err(_) => return Err(io::Error::other("four-byte field has the wrong length").into()),
    };
    Ok(u32::from_le_bytes(value))
}

fn xor_byte(bytes: &mut [u8], offset: usize, mask: u8) -> Result<(), Box<dyn std::error::Error>> {
    let byte = bytes
        .get_mut(offset)
        .ok_or_else(|| io::Error::other("byte offset is absent"))?;
    *byte ^= mask;
    Ok(())
}

#[test]
fn initial_evt3_state_roundtrips_with_a_matching_sensor_clock_seed()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("initial-state.evt3");
    let state = Evt3InitialState {
        sensor_time_us: 43_444_008,
        overflows: 2,
        previous_msb_t: 0x96E,
        previous_lsb_t: 0x62,
        x: 17,
        y: 9,
        polarity_on: true,
    };
    let spec = spec()?
        .with_sensor_clock_start(SensorClockStartMicros::new(state.sensor_time_us))
        .with_evt3_initial_state(Some(state));
    let writer = RawEvt3Writer::create(&path, spec.clone(), pool(4, 64)?)?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    writer.finish();
    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.manifest.evt3_initial_state()?, Some(state));
    assert_eq!(
        recovered.manifest.sensor_clock_start()?,
        SensorClockStartMicros::new(state.sensor_time_us)
    );

    let mut mismatch = state;
    mismatch.sensor_time_us += 1;
    let rejected = match RawEvt3Writer::create(
        directory.path().join("mismatch.evt3"),
        spec.with_evt3_initial_state(Some(mismatch)),
        pool(4, 64)?,
    ) {
        Ok(_) => {
            return Err(
                io::Error::other("mismatched initial state and clock must be refused").into(),
            );
        }
        Err(error) => error,
    };
    assert!(matches!(rejected, RawEvt3Error::InvalidConfiguration(_)));
    assert!(!directory.path().join("mismatch.evt3").exists());
    Ok(())
}

#[test]
fn host_clock_contract_roundtrips_and_rejects_unknown_declarations()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let shared_path = directory.path().join("shared-clock.evt3");
    let writer = RawEvt3Writer::create(
        &shared_path,
        spec()?.with_host_clock_contract(Some(HostClockContract::SharedProcessHostMonotonicV1)),
        pool(4, 128)?,
    )?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    assert!(matches!(
        writer.finish().outcome,
        RawEvt3Outcome::Complete(_)
    ));
    let recovered = RecoveredRecording::read(&shared_path)?;
    assert_eq!(
        recovered.manifest.host_clock_contract()?,
        HostClockContract::SharedProcessHostMonotonicV1
    );

    let legacy_path = directory.path().join("legacy-clock.evt3");
    write_blocks(&legacy_path, &[payload(8, 2)])?;
    let legacy = RecoveredRecording::read(&legacy_path)?;
    assert_eq!(
        legacy.manifest.host_clock_contract()?,
        HostClockContract::LegacyProcessLocalOrigins
    );

    let key = b"provenance.host_clock_contract";
    let value = b"future_unknown_contract";
    let mut encoded = 1_u32.to_le_bytes().to_vec();
    encoded.extend_from_slice(&(key.len() as u16).to_le_bytes());
    encoded.extend_from_slice(&(value.len() as u16).to_le_bytes());
    encoded.extend_from_slice(key);
    encoded.extend_from_slice(value);
    let unknown = crate::format::EvidenceManifest::decode(&encoded)?;
    assert!(matches!(
        unknown.host_clock_contract(),
        Err(RawEvt3Error::InvalidContainer(message)) if message.contains("host clock contract")
    ));
    Ok(())
}

#[test]
fn initial_evt3_state_validation_rejects_impossible_timestamp_states()
-> Result<(), Box<dyn std::error::Error>> {
    let inconsistent = [
        (
            Evt3InitialState {
                sensor_time_us: 0,
                overflows: 0,
                previous_msb_t: 0,
                previous_lsb_t: 1,
                x: 0,
                y: 0,
                polarity_on: false,
            },
            Evt3TimestampStateError::SensorTimeBelowMinimum {
                sensor_time_us: 0,
                minimum_us: 1,
            },
        ),
        (
            Evt3InitialState {
                sensor_time_us: 100,
                overflows: 1,
                previous_msb_t: 0,
                previous_lsb_t: 0,
                x: 0,
                y: 0,
                polarity_on: false,
            },
            Evt3TimestampStateError::SensorTimeOverflowMismatch {
                sensor_time_us: 100,
                overflows: 1,
            },
        ),
        (
            Evt3InitialState {
                sensor_time_us: 0,
                overflows: 300,
                previous_msb_t: 0,
                previous_lsb_t: 0,
                x: 0,
                y: 0,
                polarity_on: false,
            },
            Evt3TimestampStateError::SensorTimeOverflowMismatch {
                sensor_time_us: 0,
                overflows: 300,
            },
        ),
        (
            Evt3InitialState {
                sensor_time_us: 100,
                overflows: 0,
                previous_msb_t: 1,
                previous_lsb_t: 0,
                x: 0,
                y: 0,
                polarity_on: false,
            },
            Evt3TimestampStateError::SensorTimeBelowMinimum {
                sensor_time_us: 100,
                minimum_us: 4096,
            },
        ),
        (
            Evt3InitialState {
                sensor_time_us: 255,
                overflows: 0,
                previous_msb_t: 0,
                previous_lsb_t: 256,
                x: 0,
                y: 0,
                polarity_on: false,
            },
            Evt3TimestampStateError::SensorTimeBelowMinimum {
                sensor_time_us: 255,
                minimum_us: 256,
            },
        ),
        (
            Evt3InitialState {
                sensor_time_us: 1_u64 << 56,
                overflows: 0,
                previous_msb_t: 0,
                previous_lsb_t: 0,
                x: 0,
                y: 0,
                polarity_on: false,
            },
            Evt3TimestampStateError::SensorTimeOutOfRange {
                sensor_time_us: 1_u64 << 56,
            },
        ),
        (
            Evt3InitialState {
                sensor_time_us: 1_u64 << 32,
                overflows: 0,
                previous_msb_t: 0,
                previous_lsb_t: 0,
                x: 0,
                y: 0,
                polarity_on: false,
            },
            Evt3TimestampStateError::SensorTimeOverflowMismatch {
                sensor_time_us: 1_u64 << 32,
                overflows: 0,
            },
        ),
        (
            Evt3InitialState {
                sensor_time_us: (1_u64 << 56) - 1,
                overflows: 0,
                previous_msb_t: 0,
                previous_lsb_t: 0,
                x: 0,
                y: 0,
                polarity_on: false,
            },
            Evt3TimestampStateError::SensorTimeOverflowMismatch {
                sensor_time_us: (1_u64 << 56) - 1,
                overflows: 0,
            },
        ),
    ];
    let directory = TestDirectory::new()?;
    for (index, (state, expected)) in inconsistent.into_iter().enumerate() {
        match state.validate() {
            Err(RawEvt3Error::InvalidTimestampState(error)) => assert_eq!(error, expected),
            Err(other) => {
                return Err(io::Error::other(format!(
                    "case {index}: unexpected validation error {other}"
                ))
                .into());
            }
            Ok(()) => {
                return Err(io::Error::other(format!(
                    "case {index}: inconsistent initial state validated"
                ))
                .into());
            }
        }
        match Evt3InitialState::decode(&state.encode()) {
            Err(RawEvt3Error::InvalidInitialState(InitialStateError::Timestamp(error))) => {
                assert_eq!(error, expected);
            }
            Err(other) => {
                return Err(io::Error::other(format!(
                    "case {index}: unexpected decode error {other}"
                ))
                .into());
            }
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "case {index}: decoded an inconsistent initial state"
                ))
                .into());
            }
        }
        let path = directory.path().join(format!("inconsistent-{index}.evt3"));
        match RawEvt3Writer::create(
            &path,
            spec()?.with_evt3_initial_state(Some(state)),
            pool(4, 64)?,
        ) {
            Err(RawEvt3Error::InvalidTimestampState(error)) => assert_eq!(error, expected),
            Err(other) => {
                return Err(io::Error::other(format!(
                    "case {index}: unexpected rejection {other}"
                ))
                .into());
            }
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "case {index}: writer accepted an inconsistent initial state"
                ))
                .into());
            }
        }
        assert!(!path.exists());
    }
    Ok(())
}

#[test]
fn initial_evt3_state_validation_accepts_zero_and_exact_implied_minimum()
-> Result<(), Box<dyn std::error::Error>> {
    let zero = Evt3InitialState {
        sensor_time_us: 0,
        overflows: 0,
        previous_msb_t: 0,
        previous_lsb_t: 0,
        x: 0,
        y: 0,
        polarity_on: false,
    };
    zero.validate()?;
    assert_eq!(Evt3InitialState::decode(&zero.encode())?, zero);

    let overflows = 300_u32;
    let previous_msb_t = 0xABC_u16;
    let previous_lsb_t = 0xDEF_u16;
    let minimum_us = (u64::from(overflows) << 24)
        | (u64::from(previous_msb_t) << 12)
        | u64::from(previous_lsb_t);
    let boundary = Evt3InitialState {
        sensor_time_us: minimum_us,
        overflows,
        previous_msb_t,
        previous_lsb_t,
        x: 2047,
        y: 1023,
        polarity_on: true,
    };
    boundary.validate()?;
    assert_eq!(Evt3InitialState::decode(&boundary.encode())?, boundary);

    let directory = TestDirectory::new()?;
    for (name, state) in [("boundary", boundary), ("zero", zero)] {
        let path = directory.path().join(format!("{name}-initial.evt3"));
        let writer = RawEvt3Writer::create(
            &path,
            spec()?.with_evt3_initial_state(Some(state)),
            pool(4, 64)?,
        )?;
        writer.admit_block(receipt(0), &payload(8, 1))?;
        assert!(matches!(
            writer.finish().outcome,
            RawEvt3Outcome::Complete(_)
        ));
        let recovered = RecoveredRecording::read(&path)?;
        assert_eq!(recovered.manifest.evt3_initial_state()?, Some(state));
    }
    Ok(())
}

#[test]
fn initial_state_decode_rejects_malformed_and_inconsistent_encodings()
-> Result<(), Box<dyn std::error::Error>> {
    let cases: [InitialStateCase; 11] = [
        ("v1,0,0,0,1,0,0,0", |error| {
            matches!(
                error,
                RawEvt3Error::InvalidInitialState(InitialStateError::Timestamp(
                    Evt3TimestampStateError::SensorTimeBelowMinimum {
                        sensor_time_us: 0,
                        minimum_us: 1,
                    }
                ))
            )
        }),
        ("v1,100,1,0,0,0,0,0", |error| {
            matches!(
                error,
                RawEvt3Error::InvalidInitialState(InitialStateError::Timestamp(
                    Evt3TimestampStateError::SensorTimeOverflowMismatch {
                        sensor_time_us: 100,
                        overflows: 1,
                    }
                ))
            )
        }),
        ("v1,100,0,1,0,0,0,0", |error| {
            matches!(
                error,
                RawEvt3Error::InvalidInitialState(InitialStateError::Timestamp(
                    Evt3TimestampStateError::SensorTimeBelowMinimum {
                        sensor_time_us: 100,
                        minimum_us: 4096,
                    }
                ))
            )
        }),
        ("v1,72057594037927936,0,0,0,0,0,0", |error| {
            matches!(
                error,
                RawEvt3Error::InvalidInitialState(InitialStateError::Timestamp(
                    Evt3TimestampStateError::SensorTimeOutOfRange {
                        sensor_time_us: 72057594037927936,
                    }
                ))
            )
        }),
        ("v1,0,0,4096,0,0,0,0", |error| {
            matches!(
                error,
                RawEvt3Error::InvalidInitialState(InitialStateError::Timestamp(
                    Evt3TimestampStateError::TimestampFieldsOutOfRange
                ))
            )
        }),
        ("v1,0,0,0,0,2048,0,0", |error| {
            matches!(
                error,
                RawEvt3Error::InvalidInitialState(InitialStateError::CoordinatesOutOfRange)
            )
        }),
        ("v1,0,0,0,0,0,0,2", |error| {
            matches!(
                error,
                RawEvt3Error::InvalidInitialState(InitialStateError::InvalidPolarity)
            )
        }),
        ("v1,0,0,0,0,0,0", |error| {
            matches!(
                error,
                RawEvt3Error::InvalidInitialState(InitialStateError::MissingField {
                    name: "polarity",
                })
            )
        }),
        ("v1,0,0,0,0,0,0,0,0", |error| {
            matches!(
                error,
                RawEvt3Error::InvalidInitialState(InitialStateError::TrailingFields)
            )
        }),
        ("v1,18446744073709551616,0,0,0,0,0,0", |error| {
            matches!(
                error,
                RawEvt3Error::InvalidInitialState(InitialStateError::InvalidInteger {
                    name: "sensor time",
                    ..
                })
            )
        }),
        ("v2,0,0,0,0,0,0,0", |error| {
            matches!(
                error,
                RawEvt3Error::InvalidInitialState(InitialStateError::UnsupportedVersion)
            )
        }),
    ];
    for (value, expected) in cases {
        match Evt3InitialState::decode(value) {
            Err(error) => {
                if !expected(&error) {
                    return Err(
                        io::Error::other(format!("{value}: unexpected error {error}")).into(),
                    );
                }
            }
            Ok(state) => {
                return Err(io::Error::other(format!(
                    "{value}: decoded unexpectedly as {state:?}"
                ))
                .into());
            }
        }
    }
    Ok(())
}

#[test]
fn persisted_manifest_with_inconsistent_initial_state_is_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("inconsistent-manifest.evt3");
    let state = Evt3InitialState {
        sensor_time_us: 1_000,
        overflows: 0,
        previous_msb_t: 0,
        previous_lsb_t: 1_000,
        x: 0,
        y: 0,
        polarity_on: false,
    };
    let writer = RawEvt3Writer::create(
        &path,
        spec()?.with_evt3_initial_state(Some(state)),
        pool(4, 64)?,
    )?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    assert!(matches!(
        writer.finish().outcome,
        RawEvt3Outcome::Complete(_)
    ));
    let encoded = state.encode();
    let forged = encoded.replacen("1000", "0999", 1);
    assert_eq!(encoded.len(), forged.len());
    let mut bytes = fs::read(&path)?;
    rewrite_manifest_value(&mut bytes, "config.evt3.initial_state", &forged)?;
    fs::write(&path, &bytes)?;
    match RecoveredRecording::read(&path) {
        Err(RawEvt3Error::InvalidInitialState(InitialStateError::Timestamp(
            Evt3TimestampStateError::SensorTimeBelowMinimum {
                sensor_time_us,
                minimum_us,
            },
        ))) => {
            assert_eq!(sensor_time_us, 999);
            assert_eq!(minimum_us, 1000);
        }
        other => {
            return Err(io::Error::other(format!("unexpected recovery result: {other:?}")).into());
        }
    }

    let mismatch_path = directory.path().join("overlap-mismatch-manifest.evt3");
    let mismatch_state = Evt3InitialState {
        sensor_time_us: 1_u64 << 24,
        overflows: 1,
        previous_msb_t: 0,
        previous_lsb_t: 0,
        x: 0,
        y: 0,
        polarity_on: false,
    };
    let writer = RawEvt3Writer::create(
        &mismatch_path,
        spec()?.with_evt3_initial_state(Some(mismatch_state)),
        pool(4, 64)?,
    )?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    assert!(matches!(
        writer.finish().outcome,
        RawEvt3Outcome::Complete(_)
    ));
    let encoded = mismatch_state.encode();
    let forged = encoded.replacen("16777216,1", "16777216,0", 1);
    assert_eq!(encoded.len(), forged.len());
    let mut bytes = fs::read(&mismatch_path)?;
    rewrite_manifest_value(&mut bytes, "config.evt3.initial_state", &forged)?;
    fs::write(&mismatch_path, &bytes)?;
    match RecoveredRecording::read(&mismatch_path) {
        Err(RawEvt3Error::InvalidInitialState(InitialStateError::Timestamp(
            Evt3TimestampStateError::SensorTimeOverflowMismatch {
                sensor_time_us,
                overflows,
            },
        ))) => {
            assert_eq!(sensor_time_us, 16_777_216);
            assert_eq!(overflows, 0);
        }
        other => {
            return Err(io::Error::other(format!("unexpected recovery result: {other:?}")).into());
        }
    }
    Ok(())
}

#[test]
fn sensor_clock_start_outside_the_timestamp_domain_is_rejected()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("clock-domain.evt3");
    let start = SensorClockStartMicros::new(1_u64 << 56)
        .ok_or_else(|| io::Error::other("sensor clock start must be nonzero"))?;
    match RawEvt3Writer::create(
        &path,
        spec()?.with_sensor_clock_start(Some(start)),
        pool(4, 64)?,
    ) {
        Err(RawEvt3Error::InvalidConfiguration(_)) => {}
        Err(other) => {
            return Err(io::Error::other(format!("unexpected rejection {other}")).into());
        }
        Ok(_) => {
            return Err(io::Error::other(
                "writer accepted a sensor clock start outside the EVT3 domain",
            )
            .into());
        }
    }
    assert!(!path.exists());

    let persisted = directory.path().join("clock-domain-persisted.evt3");
    let start = SensorClockStartMicros::new(10_000_000_000_000_000)
        .ok_or_else(|| io::Error::other("sensor clock start must be nonzero"))?;
    let writer = RawEvt3Writer::create(
        &persisted,
        spec()?.with_sensor_clock_start(Some(start)),
        pool(4, 64)?,
    )?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    assert!(matches!(
        writer.finish().outcome,
        RawEvt3Outcome::Complete(_)
    ));
    let mut bytes = fs::read(&persisted)?;
    rewrite_manifest_value(
        &mut bytes,
        "config.sensor.clock_start_us",
        "99999999999999999",
    )?;
    fs::write(&persisted, &bytes)?;
    match RecoveredRecording::read(&persisted) {
        Err(RawEvt3Error::InvalidContainer(message)) => {
            assert!(message.contains("domain"), "{message}");
        }
        other => {
            return Err(io::Error::other(format!("unexpected recovery result: {other:?}")).into());
        }
    }
    Ok(())
}

#[test]
fn container_roundtrip_preserves_every_block_byte_and_order()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("roundtrip.evt3");
    let payloads = vec![payload(2, 1), payload(32, 2), payload(64, 3), payload(4, 4)];
    let finish = write_blocks(&path, &payloads)?;
    let marker = complete_marker(&finish)?;

    assert_eq!(marker.block_count, payloads.len() as u64);
    assert_eq!(
        marker.payload_bytes,
        payloads.iter().map(Vec::len).sum::<usize>() as u64
    );
    assert_eq!(finish.blocks_accepted, payloads.len() as u64);
    assert_eq!(finish.blocks_written, payloads.len() as u64);
    assert_eq!(finish.blocks_unwritten, 0);

    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.header.version, CONTAINER_VERSION);
    assert_eq!(recovered.header.encoding, Evt3Encoding::Evt3);
    assert_eq!(recovered.header.geometry, SensorGeometry::new(1280, 720)?);
    assert_eq!(recovered.header.source, source()?);
    assert_eq!(recovered.header.created_unix_ns, 1_700_000_000_000_000_000);
    assert_eq!(recovered.header.session_id, [0x11; 16]);
    assert_eq!(recovered.manifest.get("source.serial"), Some("EVK4-0001"));
    assert_eq!(
        recovered.manifest.get("config.sensor.width_px"),
        Some("1280")
    );
    assert_eq!(
        recovered.manifest.get("config.sensor.height_px"),
        Some("720")
    );
    assert_eq!(
        recovered.manifest.get("provenance.session_id"),
        Some("11111111111111111111111111111111")
    );
    assert_eq!(
        recovered.manifest.get("provenance.container"),
        Some(CONTAINER_NAME)
    );
    assert_eq!(recovered.manifest.get("config.biases.pr"), Some("12"));
    assert_eq!(
        recovered.manifest.get("provenance.driver_version"),
        Some("0.17.0")
    );
    assert_eq!(recovered.blocks.len(), payloads.len());
    let mut prior_offset = 0;
    for (index, (block, expected)) in recovered.blocks.iter().zip(&payloads).enumerate() {
        assert_eq!(block.sequence, index as u64);
        assert_eq!(block.host_receipt_unix_ns, receipt(index as u64).unix_ns);
        assert_eq!(
            block.host_receipt_monotonic_ns,
            receipt(index as u64).monotonic_ns
        );
        assert_eq!(&block.payload, expected);
        assert!(block.record_offset_bytes > prior_offset);
        assert_eq!(
            block.record_bytes,
            (RECORD_HEADER_BYTES + BLOCK_BODY_BYTES + expected.len() + RECORD_TRAILER_BYTES) as u64
        );
        prior_offset = block.record_offset_bytes;
    }
    assert_eq!(recovered.outcome, RecoveryOutcome::Complete(marker));
    assert_eq!(recovered.file_bytes, finish.file_bytes_written);

    let raw = fs::read(&path)?;
    assert_eq!(byte_range(&raw, 0, 8)?, FILE_MAGIC.as_slice());
    assert!(
        raw.windows(4)
            .any(|window| window == BLOCK_MAGIC.to_le_bytes().as_slice())
    );
    assert_ne!(raw, payloads.concat());
    Ok(())
}

#[test]
fn existing_path_is_never_overwritten() -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("existing.evt3");
    fs::write(&path, b"preexisting research evidence")?;
    match RawEvt3Writer::create(&path, spec()?, pool(4, 64)?) {
        Err(RawEvt3Error::AlreadyExists(reported)) => assert_eq!(reported, path),
        Err(other) => {
            return Err(
                io::Error::other(format!("expected an existing-file error, got {other}")).into(),
            );
        }
        Ok(_) => {
            return Err(io::Error::other("the writer accepted an existing path").into());
        }
    }
    assert_eq!(fs::read(&path)?, b"preexisting research evidence");
    Ok(())
}

#[test]
fn reserved_manifest_override_is_rejected_before_file_creation()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("reserved.evt3");
    let mut spec = spec()?;
    spec.manifest_entries
        .push(ManifestEntry::new("provenance.container", "forged"));
    match RawEvt3Writer::create(&path, spec, pool(4, 64)?) {
        Err(RawEvt3Error::InvalidConfiguration(message)) => {
            assert!(message.contains("reserved"))
        }
        Err(other) => {
            return Err(
                io::Error::other(format!("expected a manifest rejection, got {other}")).into(),
            );
        }
        Ok(_) => {
            return Err(io::Error::other("the writer accepted a reserved manifest key").into());
        }
    }
    assert!(!path.exists());
    Ok(())
}

#[test]
fn invalid_pool_is_rejected_before_file_creation() -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("pool.evt3");
    for (slots, capacity) in [(0, 64), (1, 0), (1, 63), (1, 65), (4097, 2)] {
        let invalid = RawEvt3PoolConfig {
            slots,
            block_capacity_bytes: capacity,
        };
        match RawEvt3Writer::create(&path, spec()?, invalid) {
            Err(RawEvt3Error::InvalidConfiguration(_)) => {}
            Err(other) => {
                return Err(
                    io::Error::other(format!("expected a pool rejection, got {other}")).into(),
                );
            }
            Ok(_) => {
                return Err(io::Error::other("the writer accepted an invalid pool").into());
            }
        }
        assert!(!path.exists());
    }
    let valid_pool = RawEvt3PoolConfig::new(4, 64)?;
    assert_eq!(valid_pool.slots, 4);
    assert_eq!(valid_pool.block_capacity_bytes, 64);
    Ok(())
}

#[test]
fn empty_oversized_unaligned_and_unknown_receipts_latch_incomplete()
-> Result<(), Box<dyn std::error::Error>> {
    let cases: [AdmissionCase; 4] = [
        (
            "empty",
            Vec::new(),
            IncompleteReason::EmptyBlock,
            receipt(0),
        ),
        (
            "unaligned",
            vec![0u8; 3],
            IncompleteReason::UnalignedBlock { length_bytes: 3 },
            receipt(1),
        ),
        (
            "oversized",
            vec![0u8; 130],
            IncompleteReason::BlockTooLarge {
                length_bytes: 130,
                capacity_bytes: 128,
            },
            receipt(2),
        ),
        (
            "unknown-time",
            vec![0u8; 4],
            IncompleteReason::InvalidReceiptTimestamp,
            HostReceipt {
                unix_ns: 0,
                monotonic_ns: 1,
            },
        ),
    ];
    for (name, block, expected, host_receipt) in cases {
        let directory = TestDirectory::new()?;
        let path = directory.path().join(format!("{name}.evt3"));
        let writer = RawEvt3Writer::create(&path, spec()?, pool(4, 128)?)?;
        match writer.admit_block(host_receipt, &block) {
            Err(AdmissionError::Incomplete(reason)) => assert_eq!(reason, expected),
            Err(other) => {
                return Err(io::Error::other(format!(
                    "{name}: unexpected admission error {other}"
                ))
                .into());
            }
            Ok(sequence) => {
                return Err(io::Error::other(format!(
                    "{name}: admission unexpectedly returned {sequence}"
                ))
                .into());
            }
        }
        assert_eq!(writer.stats()?.incomplete, Some(expected.clone()));
        match writer.admit_block(receipt(9), &payload(4, 1)) {
            Err(AdmissionError::Incomplete(reason)) => assert_eq!(reason, expected),
            other => {
                return Err(io::Error::other(format!(
                    "{name}: incomplete writer accepted another block: {other:?}"
                ))
                .into());
            }
        }
        let finish = writer.finish();
        assert_eq!(incomplete_reason(&finish)?, &expected);
        assert_eq!(finish.blocks_accepted, 0);
        assert_eq!(finish.blocks_written, 0);
        let recovered = RecoveredRecording::read(&path)?;
        assert!(recovered.blocks.is_empty());
        assert!(matches!(
            recovered.outcome,
            RecoveryOutcome::Incomplete(RecoveryIssue::MissingCompletion)
        ));
    }
    Ok(())
}

#[test]
fn non_monotonic_host_receipts_latch_incomplete_after_the_first_block()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("receipt-order.evt3");
    let writer = RawEvt3Writer::create(&path, spec()?, pool(4, 64)?)?;
    writer.admit_block(receipt(5), &payload(8, 1))?;
    match writer.admit_block(
        HostReceipt {
            unix_ns: receipt(6).unix_ns,
            monotonic_ns: receipt(5).monotonic_ns - 1,
        },
        &payload(8, 2),
    ) {
        Err(AdmissionError::Incomplete(IncompleteReason::NonMonotonicReceipt {
            previous_monotonic_ns,
            monotonic_ns,
        })) => {
            assert_eq!(previous_monotonic_ns, receipt(5).monotonic_ns);
            assert_eq!(monotonic_ns, receipt(5).monotonic_ns - 1);
        }
        other => {
            return Err(io::Error::other(format!("unexpected admission result: {other:?}")).into());
        }
    }
    let finish = writer.finish();
    assert!(matches!(
        incomplete_reason(&finish)?,
        IncompleteReason::NonMonotonicReceipt { .. }
    ));
    assert_eq!(finish.blocks_accepted, 1);
    assert_eq!(finish.blocks_written, 1);
    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.blocks.len(), 1);
    let block = recovered
        .blocks
        .first()
        .ok_or_else(|| io::Error::other("expected one recovered block"))?;
    assert_eq!(block.payload, payload(8, 1));
    assert!(matches!(
        recovered.outcome,
        RecoveryOutcome::Incomplete(RecoveryIssue::MissingCompletion)
    ));
    Ok(())
}

struct BlockingState {
    armed: bool,
    block_started: bool,
    released: bool,
}

struct BlockingSink {
    state: Arc<(Mutex<BlockingState>, Condvar)>,
}

impl BlockingSink {
    fn new() -> (Self, Arc<(Mutex<BlockingState>, Condvar)>) {
        let state = Arc::new((
            Mutex::new(BlockingState {
                armed: false,
                block_started: false,
                released: false,
            }),
            Condvar::new(),
        ));
        (
            Self {
                state: state.clone(),
            },
            state,
        )
    }
}

impl EvidenceSink for BlockingSink {
    fn write_record(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.starts_with(&BLOCK_MAGIC.to_le_bytes()) {
            let (lock, changed) = &*self.state;
            let mut state = match lock.lock() {
                Ok(state) => state,
                Err(_) => return Err(io::Error::other("test mutex poisoned")),
            };
            if state.armed {
                state.armed = false;
                state.block_started = true;
                changed.notify_all();
                while !state.released {
                    state = match changed.wait(state) {
                        Ok(state) => state,
                        Err(_) => return Err(io::Error::other("test mutex poisoned")),
                    };
                }
            }
        }
        Ok(())
    }

    fn sync_all(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn truncate_tail(&mut self, _bytes: u64) -> io::Result<()> {
        Ok(())
    }
}

fn wait_for_blocked_writer(
    state: &Arc<(Mutex<BlockingState>, Condvar)>,
) -> Result<(), Box<dyn std::error::Error>> {
    let (lock, changed) = &**state;
    let mut guard = match lock.lock() {
        Ok(guard) => guard,
        Err(_) => return Err("test mutex poisoned".into()),
    };
    let deadline = Duration::from_secs(5);
    while !guard.block_started {
        let (next, timed_out) = match changed.wait_timeout(guard, deadline) {
            Ok(result) => result,
            Err(_) => return Err("test mutex poisoned".into()),
        };
        guard = next;
        if timed_out.timed_out() {
            return Err("writer never reached the blocking sink".into());
        }
    }
    Ok(())
}

fn release_blocked_writer(
    state: &Arc<(Mutex<BlockingState>, Condvar)>,
) -> Result<(), Box<dyn std::error::Error>> {
    let (lock, changed) = &**state;
    let mut guard = match lock.lock() {
        Ok(guard) => guard,
        Err(_) => return Err("test mutex poisoned".into()),
    };
    guard.released = true;
    changed.notify_all();
    Ok(())
}

#[test]
fn pool_overflow_never_waits_for_the_sink_and_latches_incomplete()
-> Result<(), Box<dyn std::error::Error>> {
    let (sink, state) = BlockingSink::new();
    let writer = RawEvt3Writer::create_with_sink(spec()?, pool(1, 16)?, Box::new(sink))?;
    {
        let mut guard = match state.0.lock() {
            Ok(guard) => guard,
            Err(_) => return Err("test mutex poisoned".into()),
        };
        guard.armed = true;
    }
    writer.admit_block(receipt(0), &payload(4, 1))?;
    wait_for_blocked_writer(&state)?;
    let blocked_stats = writer.stats()?;
    assert_eq!(blocked_stats.pool_slots, 1);
    assert_eq!(blocked_stats.pool_slot_capacity_bytes, 16);
    assert_eq!(blocked_stats.free_slots, 0);
    assert_eq!(blocked_stats.in_flight_blocks, 1);
    assert_eq!(blocked_stats.accepted_blocks, 1);

    let (sender, receiver) = mpsc::channel();
    thread::scope(|scope| -> Result<(), Box<dyn std::error::Error>> {
        let writer_ref = &writer;
        let handle = scope.spawn(move || -> Result<(), String> {
            let result = writer_ref.admit_block(receipt(1), &payload(4, 2));
            match sender.send(result) {
                Ok(()) => Ok(()),
                Err(_) => Err("test admission receiver dropped".to_owned()),
            }
        });
        let result = match receiver.recv_timeout(Duration::from_secs(2)) {
            Ok(result) => result,
            Err(error) => {
                return Err(io::Error::other(format!(
                    "raw admission waited for the blocked sink: {error}"
                ))
                .into());
            }
        };
        match result {
            Err(AdmissionError::Incomplete(IncompleteReason::PoolExhausted { slots })) => {
                assert_eq!(slots, 1)
            }
            other => {
                return Err(
                    io::Error::other(format!("unexpected admission result: {other:?}")).into(),
                );
            }
        }
        match handle.join() {
            Ok(Ok(())) => Ok(()),
            Ok(Err(message)) => Err(io::Error::other(message).into()),
            Err(_) => Err(io::Error::other("admission thread panicked").into()),
        }
    })?;

    release_blocked_writer(&state)?;
    let finish = writer.finish();
    assert!(matches!(
        incomplete_reason(&finish)?,
        IncompleteReason::PoolExhausted { slots: 1 }
    ));
    assert_eq!(finish.blocks_accepted, 1);
    assert_eq!(finish.blocks_written, 1);
    assert_eq!(finish.blocks_unwritten, 0);
    assert_eq!(finish.queue_high_water_blocks, 1);
    Ok(())
}

struct FailingFileSink {
    file: File,
    calls: usize,
    fail_on_call: usize,
    error_kind: io::ErrorKind,
}

impl FailingFileSink {
    fn new(path: &Path, fail_on_call: usize, error_kind: io::ErrorKind) -> io::Result<Self> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Self {
            file,
            calls: 0,
            fail_on_call,
            error_kind,
        })
    }
}

impl EvidenceSink for FailingFileSink {
    fn write_record(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.calls += 1;
        if self.calls == self.fail_on_call {
            return Err(io::Error::new(
                self.error_kind,
                "injected transport failure for the raw container sink",
            ));
        }
        self.file.write_all(bytes)
    }

    fn sync_all(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn truncate_tail(&mut self, bytes: u64) -> io::Result<()> {
        let length = self.file.metadata()?.len().saturating_sub(bytes);
        self.file.set_len(length)
    }
}

#[test]
fn disk_full_and_unplug_latch_incomplete_and_keep_the_written_prefix()
-> Result<(), Box<dyn std::error::Error>> {
    for (name, error_kind) in [
        ("disk-full", io::ErrorKind::StorageFull),
        ("unplug", io::ErrorKind::BrokenPipe),
    ] {
        let directory = TestDirectory::new()?;
        let path = directory.path().join(format!("{name}.evt3"));
        let sink = FailingFileSink::new(&path, 3, error_kind)?;
        let writer = RawEvt3Writer::create_with_sink(spec()?, pool(4, 64)?, Box::new(sink))?;
        writer.admit_block(receipt(0), &payload(8, 1))?;
        writer.admit_block(receipt(1), &payload(8, 2))?;
        let finish = writer.finish();
        match incomplete_reason(&finish)? {
            IncompleteReason::SinkFailure {
                operation,
                message,
                source,
            } => {
                assert_eq!(operation, "write_block");
                assert_eq!(source.kind(), error_kind);
                assert_eq!(source.message(), message.as_str());
                assert!(message.contains("injected transport failure"));
            }
            other => {
                return Err(io::Error::other(format!(
                    "{name}: unexpected incomplete reason {other}"
                ))
                .into());
            }
        }
        assert_eq!(finish.blocks_accepted, 2);
        assert_eq!(finish.blocks_written, 1);
        assert_eq!(finish.blocks_unwritten, 1);

        let recovered = RecoveredRecording::read(&path)?;
        assert_eq!(recovered.blocks.len(), 1);
        let block = recovered
            .blocks
            .first()
            .ok_or_else(|| io::Error::other("expected one recovered block"))?;
        assert_eq!(block.sequence, 0);
        assert_eq!(block.payload, payload(8, 1));
        assert!(matches!(
            recovered.outcome,
            RecoveryOutcome::Incomplete(RecoveryIssue::MissingCompletion)
        ));
    }
    Ok(())
}

struct FailingSyncSink {
    file: File,
    sync_calls: usize,
    fail_on_sync_call: usize,
    error_kind: io::ErrorKind,
}

impl FailingSyncSink {
    fn new(path: &Path, fail_on_sync_call: usize, error_kind: io::ErrorKind) -> io::Result<Self> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Self {
            file,
            sync_calls: 0,
            fail_on_sync_call,
            error_kind,
        })
    }
}

impl EvidenceSink for FailingSyncSink {
    fn write_record(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)
    }

    fn sync_all(&mut self) -> io::Result<()> {
        self.sync_calls += 1;
        if self.sync_calls == self.fail_on_sync_call {
            return Err(io::Error::new(
                self.error_kind,
                "injected sync failure for the raw container sink",
            ));
        }
        self.file.sync_all()
    }

    fn truncate_tail(&mut self, bytes: u64) -> io::Result<()> {
        let length = self.file.metadata()?.len().saturating_sub(bytes);
        self.file.set_len(length)
    }
}

#[test]
fn sync_failure_latches_incomplete_without_a_completion_marker()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("sync-failure.evt3");
    let sink = FailingSyncSink::new(&path, 2, io::ErrorKind::StorageFull)?;
    let writer = RawEvt3Writer::create_with_sink(spec()?, pool(4, 64)?, Box::new(sink))?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    let finish = writer.finish();
    match incomplete_reason(&finish)? {
        IncompleteReason::SinkFailure {
            operation,
            message,
            source,
        } => {
            assert_eq!(operation, "sync_container_data");
            assert_eq!(source.kind(), io::ErrorKind::StorageFull);
            assert_eq!(source.message(), message.as_str());
            assert!(message.contains("injected sync failure"));
        }
        other => {
            return Err(io::Error::other(format!("unexpected incomplete reason {other}")).into());
        }
    }
    assert_eq!(finish.blocks_written, 1);

    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.blocks.len(), 1);
    let block = recovered
        .blocks
        .first()
        .ok_or_else(|| io::Error::other("expected one recovered block"))?;
    assert_eq!(block.payload, payload(8, 1));
    assert!(matches!(
        recovered.outcome,
        RecoveryOutcome::Incomplete(RecoveryIssue::MissingCompletion)
    ));
    Ok(())
}

#[test]
fn post_marker_sync_failure_removes_the_unacknowledged_completion_marker()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("post-marker-sync-failure.evt3");
    let sink = FailingSyncSink::new(&path, 3, io::ErrorKind::StorageFull)?;
    let writer = RawEvt3Writer::create_with_sink(spec()?, pool(4, 64)?, Box::new(sink))?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    let finish = writer.finish();
    match incomplete_reason(&finish)? {
        IncompleteReason::SinkFailure {
            operation,
            message,
            source,
        } => {
            assert_eq!(operation, "sync_completion");
            assert_eq!(source.kind(), io::ErrorKind::StorageFull);
            assert_eq!(source.message(), message.as_str());
            assert!(message.contains("injected sync failure"));
        }
        other => {
            return Err(io::Error::other(format!("unexpected incomplete reason {other}")).into());
        }
    }
    assert_eq!(finish.blocks_written, 1);

    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.blocks.len(), 1);
    let block = recovered
        .blocks
        .first()
        .ok_or_else(|| io::Error::other("expected one recovered block"))?;
    assert_eq!(block.payload, payload(8, 1));
    assert!(matches!(
        recovered.outcome,
        RecoveryOutcome::Incomplete(RecoveryIssue::MissingCompletion)
    ));
    Ok(())
}

#[test]
fn cancellation_drains_accepted_blocks_without_a_completion_marker()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("cancelled.evt3");
    let payloads = vec![payload(8, 1), payload(16, 2), payload(4, 3)];
    let writer = RawEvt3Writer::create(&path, spec()?, pool(4, 64)?)?;
    for (index, block) in payloads.iter().enumerate() {
        writer.admit_block(receipt(index as u64), block)?;
    }
    writer.cancel();
    match writer.admit_block(receipt(9), &payload(4, 9)) {
        Err(AdmissionError::Incomplete(IncompleteReason::Cancelled)) => {}
        other => {
            return Err(io::Error::other(format!(
                "unexpected admission result after cancellation: {other:?}"
            ))
            .into());
        }
    }
    let finish = writer.finish();
    assert!(matches!(
        incomplete_reason(&finish)?,
        IncompleteReason::Cancelled
    ));
    assert_eq!(finish.blocks_accepted, 3);
    assert_eq!(finish.blocks_written, 3);
    assert_eq!(finish.blocks_unwritten, 0);

    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.blocks.len(), 3);
    for (block, expected) in recovered.blocks.iter().zip(&payloads) {
        assert_eq!(&block.payload, expected);
    }
    assert!(matches!(
        recovered.outcome,
        RecoveryOutcome::Incomplete(RecoveryIssue::MissingCompletion)
    ));
    Ok(())
}

#[test]
fn dropping_an_unfinished_writer_leaves_the_recording_incomplete()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("dropped.evt3");
    let writer = RawEvt3Writer::create(&path, spec()?, pool(4, 64)?)?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    drop(writer);

    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.blocks.len(), 1);
    let block = recovered
        .blocks
        .first()
        .ok_or_else(|| io::Error::other("expected one recovered block"))?;
    assert_eq!(block.payload, payload(8, 1));
    assert!(matches!(
        recovered.outcome,
        RecoveryOutcome::Incomplete(RecoveryIssue::MissingCompletion)
    ));
    Ok(())
}

#[test]
fn finish_without_blocks_writes_a_zero_count_completion_marker()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("empty.evt3");
    let writer = RawEvt3Writer::create(&path, spec()?, pool(4, 64)?)?;
    let finish = writer.finish();
    let marker = complete_marker(&finish)?;
    assert_eq!(marker.block_count, 0);
    assert_eq!(marker.payload_bytes, 0);
    assert_eq!(marker.payload_crc32, 0);
    assert!(marker.completed_unix_ns > 0);

    let recovered = RecoveredRecording::read(&path)?;
    assert!(recovered.blocks.is_empty());
    assert_eq!(recovered.outcome, RecoveryOutcome::Complete(marker));
    assert_eq!(recovered.file_bytes, finish.file_bytes_written);
    Ok(())
}

#[test]
fn truncation_before_the_completion_marker_recovers_all_blocks()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("no-completion.evt3");
    let payloads = vec![payload(8, 1), payload(12, 2)];
    let finish = write_blocks(&path, &payloads)?;
    assert_eq!(finish.blocks_written, 2);
    let complete_len = fs::metadata(&path)?.len();
    let truncated_len = complete_len
        .checked_sub(COMPLETION_RECORD_BYTES as u64)
        .ok_or_else(|| io::Error::other("container is shorter than a completion record"))?;
    OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(truncated_len)?;

    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.blocks.len(), 2);
    for (block, expected) in recovered.blocks.iter().zip(&payloads) {
        assert_eq!(&block.payload, expected);
    }
    assert!(matches!(
        recovered.outcome,
        RecoveryOutcome::Incomplete(RecoveryIssue::MissingCompletion)
    ));
    Ok(())
}

#[test]
fn truncation_inside_the_completion_marker_is_incomplete() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = TestDirectory::new()?;
    let path = directory.path().join("partial-completion.evt3");
    let payloads = vec![payload(8, 1), payload(12, 2)];
    write_blocks(&path, &payloads)?;
    let complete_len = fs::metadata(&path)?.len();
    let truncated_len = complete_len
        .checked_sub(3)
        .ok_or_else(|| io::Error::other("container is shorter than three bytes"))?;
    OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(truncated_len)?;

    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.blocks.len(), 2);
    assert!(matches!(
        recovered.outcome,
        RecoveryOutcome::Incomplete(RecoveryIssue::TruncatedRecord { .. })
    ));
    Ok(())
}

#[test]
fn truncation_inside_a_block_recovers_the_exact_prefix() -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("partial-block.evt3");
    let payloads = vec![payload(8, 1), payload(12, 2), payload(10, 3)];
    write_blocks(&path, &payloads)?;
    let recovered = RecoveredRecording::read(&path)?;
    let last = recovered
        .blocks
        .last()
        .ok_or_else(|| io::Error::other("expected a final recovered block"))?;
    let truncated_len = last
        .record_offset_bytes
        .checked_add(8)
        .ok_or_else(|| io::Error::other("truncated length overflow"))?;
    OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(truncated_len)?;

    let truncated = RecoveredRecording::read(&path)?;
    assert_eq!(truncated.blocks.len(), 2);
    for (block, expected) in truncated.blocks.iter().zip(&payloads) {
        assert_eq!(&block.payload, expected);
    }
    assert!(matches!(
        truncated.outcome,
        RecoveryOutcome::Incomplete(RecoveryIssue::TruncatedRecord { offset_bytes })
            if offset_bytes == last.record_offset_bytes
    ));
    Ok(())
}

#[test]
fn payload_corruption_is_rejected_by_the_block_checksum() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = TestDirectory::new()?;
    let path = directory.path().join("corrupt.evt3");
    let payloads = vec![payload(8, 1), payload(12, 2), payload(10, 3)];
    write_blocks(&path, &payloads)?;
    let recovered = RecoveredRecording::read(&path)?;
    let last = recovered
        .blocks
        .last()
        .ok_or_else(|| io::Error::other("expected a final recovered block"))?;
    let payload_offset = last
        .record_offset_bytes
        .checked_add((RECORD_HEADER_BYTES + BLOCK_BODY_BYTES) as u64)
        .ok_or_else(|| io::Error::other("payload offset overflow"))?;
    let mut bytes = fs::read(&path)?;
    xor_byte(&mut bytes, usize::try_from(payload_offset)?, 0xff)?;
    fs::write(&path, &bytes)?;

    let corrupt = RecoveredRecording::read(&path)?;
    assert_eq!(corrupt.blocks.len(), 2);
    let block = corrupt
        .blocks
        .get(1)
        .ok_or_else(|| io::Error::other("expected a second recovered block"))?;
    let expected = payloads
        .get(1)
        .ok_or_else(|| io::Error::other("expected a second payload"))?;
    assert_eq!(block.payload.as_slice(), expected.as_slice());
    assert!(matches!(
        corrupt.outcome,
        RecoveryOutcome::Incomplete(RecoveryIssue::BlockCrcMismatch {
            offset_bytes,
            sequence: 2,
        }) if offset_bytes == last.record_offset_bytes
    ));
    Ok(())
}

fn rewrite_block_sequence(
    bytes: &mut [u8],
    record_offset_bytes: u64,
    sequence: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let record_start = usize::try_from(record_offset_bytes)?;
    let body_bytes = read_u32_le(bytes, record_start + 8)? as usize;
    let body_start = record_start
        .checked_add(RECORD_HEADER_BYTES)
        .ok_or_else(|| io::Error::other("block body offset overflow"))?;
    write_bytes(bytes, body_start, &sequence.to_le_bytes())?;
    let mut crc = Crc32::new();
    crc.update(byte_range(bytes, body_start, body_bytes)?);
    write_bytes(bytes, record_start + 12, &crc.finish().to_le_bytes())?;
    Ok(())
}

#[test]
fn block_sequence_gaps_and_regressions_are_refused_with_the_typed_issue()
-> Result<(), Box<dyn std::error::Error>> {
    let cases = [
        ("gap", 1usize, 5u64, 1usize, 1u64, 5u64),
        ("regression", 2usize, 0u64, 2usize, 2u64, 0u64),
    ];
    for (label, block_index, replacement, recovered_blocks, expected, actual) in cases {
        let directory = TestDirectory::new()?;
        let path = directory.path().join(format!("{label}.evt3"));
        let payloads = vec![payload(8, 1), payload(12, 2), payload(10, 3)];
        write_blocks(&path, &payloads)?;
        let recorded = RecoveredRecording::read(&path)?;
        let target = recorded.blocks.get(block_index).ok_or_else(|| {
            io::Error::other(format!("{label}: block index {block_index} is absent"))
        })?;
        let mut bytes = fs::read(&path)?;
        rewrite_block_sequence(&mut bytes, target.record_offset_bytes, replacement)?;
        fs::write(&path, &bytes)?;

        let recovered = RecoveredRecording::read(&path)?;
        assert_eq!(recovered.blocks.len(), recovered_blocks, "{label}");
        for (block, expected_payload) in recovered.blocks.iter().zip(&payloads) {
            assert_eq!(&block.payload, expected_payload, "{label}");
        }
        match recovered.outcome {
            RecoveryOutcome::Incomplete(RecoveryIssue::SequenceMismatch {
                expected: reported_expected,
                actual: reported_actual,
            }) => {
                assert_eq!(reported_expected, expected, "{label}");
                assert_eq!(reported_actual, actual, "{label}");
            }
            other => {
                return Err(io::Error::other(format!(
                    "{label}: unexpected recovery outcome: {other:?}"
                ))
                .into());
            }
        }
    }
    Ok(())
}

#[test]
fn trailing_bytes_after_the_completion_marker_are_incomplete()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("trailing.evt3");
    let payloads = vec![payload(8, 1)];
    write_blocks(&path, &payloads)?;
    OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(b"x")?;

    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.blocks.len(), 1);
    assert!(matches!(
        recovered.outcome,
        RecoveryOutcome::Incomplete(RecoveryIssue::TrailingData {
            length_bytes: 1,
            ..
        })
    ));
    Ok(())
}

#[test]
fn completion_block_accounting_is_verified() -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("completion-accounting.evt3");
    let payloads = vec![payload(8, 1), payload(12, 2)];
    write_blocks(&path, &payloads)?;
    let mut bytes = fs::read(&path)?;
    let completion_offset = bytes
        .len()
        .checked_sub(COMPLETION_RECORD_BYTES)
        .ok_or_else(|| io::Error::other("container is shorter than a completion record"))?;
    let body_offset = completion_offset
        .checked_add(RECORD_HEADER_BYTES)
        .ok_or_else(|| io::Error::other("completion body offset overflow"))?;
    write_bytes(&mut bytes, body_offset, &7u64.to_le_bytes())?;
    let mut crc = Crc32::new();
    crc.update(byte_range(&bytes, body_offset, COMPLETION_BODY_BYTES)?);
    let crc_offset = completion_offset
        .checked_add(12)
        .ok_or_else(|| io::Error::other("completion checksum offset overflow"))?;
    write_bytes(&mut bytes, crc_offset, &crc.finish().to_le_bytes())?;
    fs::write(&path, &bytes)?;

    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.blocks.len(), 2);
    match recovered.outcome {
        RecoveryOutcome::Incomplete(RecoveryIssue::CompletionMismatch { detail }) => {
            assert!(detail.contains("marker reports 7 blocks"));
        }
        other => {
            return Err(io::Error::other(format!("unexpected recovery outcome: {other:?}")).into());
        }
    }
    Ok(())
}

#[test]
fn unsupported_header_version_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("version.evt3");
    write_blocks(&path, &[payload(8, 1)])?;
    let mut bytes = fs::read(&path)?;
    let version_byte = bytes
        .get_mut(8)
        .ok_or_else(|| io::Error::other("header version byte is absent"))?;
    *version_byte = version_byte.wrapping_add(1);
    fs::write(&path, &bytes)?;

    match RecoveredRecording::read(&path) {
        Err(RawEvt3Error::InvalidContainer(message)) => {
            assert!(message.contains("version"))
        }
        other => {
            return Err(io::Error::other(format!("unexpected recovery result: {other:?}")).into());
        }
    }
    Ok(())
}

fn header_lengths(bytes: &[u8]) -> Result<(usize, usize, usize), Box<dyn std::error::Error>> {
    let name_length = usize::from(read_u16_le(bytes, 52)?);
    let serial_length = usize::from(read_u16_le(bytes, 54)?);
    let manifest_length = usize::try_from(read_u32_le(bytes, 56)?)?;
    Ok((name_length, serial_length, manifest_length))
}

fn rewrite_header_checksum(bytes: &mut [u8]) -> Result<(), Box<dyn std::error::Error>> {
    let (name_length, serial_length, manifest_length) = header_lengths(bytes)?;
    let variable_length = name_length
        .checked_add(serial_length)
        .and_then(|length| length.checked_add(manifest_length))
        .ok_or_else(|| io::Error::other("header length overflow"))?;
    let mut crc = Crc32::new();
    crc.update(byte_range(bytes, 0, 60)?);
    crc.update(byte_range(bytes, FILE_HEADER_FIXED_BYTES, variable_length)?);
    write_bytes(bytes, 60, &crc.finish().to_le_bytes())?;
    Ok(())
}

fn manifest_value_span(
    bytes: &[u8],
    key: &str,
) -> Result<(usize, usize), Box<dyn std::error::Error>> {
    let (name_length, serial_length, manifest_length) = header_lengths(bytes)?;
    let manifest_start = FILE_HEADER_FIXED_BYTES
        .checked_add(name_length)
        .and_then(|length| length.checked_add(serial_length))
        .ok_or_else(|| io::Error::other("manifest offset overflow"))?;
    let manifest_end = manifest_start
        .checked_add(manifest_length)
        .ok_or_else(|| io::Error::other("manifest length overflow"))?;
    let mut cursor = manifest_start;
    let count = usize::try_from(read_u32_le(bytes, cursor)?)?;
    cursor = cursor
        .checked_add(4)
        .ok_or_else(|| io::Error::other("manifest cursor overflow"))?;
    for _ in 0..count {
        let key_length = usize::from(read_u16_le(bytes, cursor)?);
        let value_length_offset = cursor
            .checked_add(2)
            .ok_or_else(|| io::Error::other("manifest cursor overflow"))?;
        let value_length = usize::from(read_u16_le(bytes, value_length_offset)?);
        cursor = cursor
            .checked_add(4)
            .ok_or_else(|| io::Error::other("manifest cursor overflow"))?;
        let entry_key = std::str::from_utf8(byte_range(bytes, cursor, key_length)?)?;
        cursor = cursor
            .checked_add(key_length)
            .ok_or_else(|| io::Error::other("manifest cursor overflow"))?;
        let value_offset = cursor;
        cursor = cursor
            .checked_add(value_length)
            .ok_or_else(|| io::Error::other("manifest cursor overflow"))?;
        if cursor > manifest_end {
            return Err(
                io::Error::other("manifest entry exceeds the declared manifest length").into(),
            );
        }
        if entry_key == key {
            return Ok((value_offset, value_length));
        }
    }
    Err(io::Error::other(format!("manifest key {key:?} is absent")).into())
}

fn rewrite_manifest_value(
    bytes: &mut [u8],
    key: &str,
    replacement: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let (value_offset, value_length) = manifest_value_span(bytes, key)?;
    if replacement.len() != value_length {
        return Err(io::Error::other("the replacement must keep the manifest byte length").into());
    }
    write_bytes(bytes, value_offset, replacement.as_bytes())?;
    rewrite_header_checksum(bytes)?;
    Ok(())
}

fn rewrite_manifest_length(
    bytes: &mut [u8],
    manifest_length: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let manifest_length = u32::try_from(manifest_length)?;
    write_bytes(bytes, 56, &manifest_length.to_le_bytes())?;
    rewrite_header_checksum(bytes)?;
    Ok(())
}

#[test]
fn isolated_header_checksum_bit_flip_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("header-checksum.evt3");
    write_blocks(&path, &[payload(8, 1)])?;
    let intact = fs::read(&path)?;
    let mut corrupt = intact.clone();
    xor_byte(&mut corrupt, 60, 0x01)?;
    fs::write(&path, &corrupt)?;

    let changed = intact
        .iter()
        .zip(&corrupt)
        .filter(|(original, tampered)| original != tampered)
        .count();
    assert_eq!(changed, 1);

    match RecoveredRecording::read(&path) {
        Err(RawEvt3Error::InvalidContainer(message)) => {
            assert!(message.contains("checksum"), "{message}")
        }
        other => {
            return Err(io::Error::other(format!("unexpected recovery result: {other:?}")).into());
        }
    }
    Ok(())
}

#[test]
fn header_manifest_length_disagreement_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    for (label, delta) in [("declared-longer", 4isize), ("declared-shorter", -4isize)] {
        let directory = TestDirectory::new()?;
        let path = directory.path().join(format!("{label}.evt3"));
        write_blocks(&path, &[payload(8, 1)])?;
        let mut bytes = fs::read(&path)?;
        let (_, _, manifest_length) = header_lengths(&bytes)?;
        let declared_length = usize::try_from(manifest_length as isize + delta)?;
        rewrite_manifest_length(&mut bytes, declared_length)?;
        fs::write(&path, &bytes)?;

        match RecoveredRecording::read(&path) {
            Err(RawEvt3Error::InvalidContainer(message)) => {
                assert!(message.contains("manifest"), "{label}: {message}");
                assert!(!message.contains("checksum"), "{label}: {message}");
            }
            other => {
                return Err(io::Error::other(format!(
                    "{label}: unexpected recovery result: {other:?}"
                ))
                .into());
            }
        }
    }
    Ok(())
}

#[test]
fn manifest_values_disagreeing_with_the_header_are_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let cases = [
        ("source-name", "source.name", "Forged Capture"),
        ("sensor-width", "config.sensor.width_px", "0640"),
        (
            "session-id",
            "provenance.session_id",
            "22222222222222222222222222222222",
        ),
    ];
    for (label, key, replacement) in cases {
        let directory = TestDirectory::new()?;
        let path = directory.path().join(format!("{label}.evt3"));
        write_blocks(&path, &[payload(8, 1)])?;
        let mut bytes = fs::read(&path)?;
        rewrite_manifest_value(&mut bytes, key, replacement)?;
        fs::write(&path, &bytes)?;

        match RecoveredRecording::read(&path) {
            Err(RawEvt3Error::InvalidContainer(message)) => {
                assert!(message.contains(key), "{label}: {message}");
                assert!(
                    message.contains("disagrees with the file header"),
                    "{label}: {message}"
                );
            }
            other => {
                return Err(io::Error::other(format!(
                    "{label}: unexpected recovery result: {other:?}"
                ))
                .into());
            }
        }
    }
    Ok(())
}

fn attachment_payloads() -> Vec<RawEvt3Attachment> {
    vec![
        RawEvt3Attachment::new(
            AttachmentKind::ConfigurationState,
            "configuration-state.pcapmsg",
            payload(96, 41),
        ),
        RawEvt3Attachment::new(
            AttachmentKind::DeviceCapabilities,
            "device-capabilities.pcapmsg",
            payload(72, 42),
        ),
    ]
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[test]
fn version_two_roundtrip_preserves_typed_attachments() -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("attachments.evt3");
    let attachments = attachment_payloads();
    let writer = RawEvt3Writer::create(
        &path,
        spec()?.with_attachments(attachments.clone()),
        pool(4, 128)?,
    )?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    let finish = writer.finish();
    let marker = complete_marker(&finish)?;
    assert_eq!(marker.block_count, 1);

    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.header.version, CONTAINER_VERSION);
    assert_eq!(recovered.header.version, 2);
    assert_eq!(recovered.attachments, attachments);
    assert_eq!(recovered.blocks.len(), 1);
    assert_eq!(recovered.outcome, RecoveryOutcome::Complete(marker));
    assert_eq!(recovered.file_bytes, finish.file_bytes_written);
    assert_eq!(
        recovered.manifest.get("provenance.container"),
        Some(CONTAINER_NAME)
    );
    assert_eq!(
        recovered.manifest.get("provenance.attachments"),
        Some("attachment_record_kind_3,kind,name,payload,payload_crc32")
    );
    for attachment in &recovered.attachments {
        let mut crc = Crc32::new();
        crc.update(&attachment.payload);
        assert_eq!(attachment.crc32, crc.finish());
    }

    let raw = fs::read(&path)?;
    assert!(
        raw.windows(4)
            .any(|window| window == ATTACHMENT_MAGIC.to_le_bytes().as_slice())
    );
    Ok(())
}

#[test]
fn corrupted_attachment_data_is_refused_without_returning_content()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("corrupt-attachment.evt3");
    let attachments = attachment_payloads();
    let writer = RawEvt3Writer::create(
        &path,
        spec()?.with_attachments(attachments.clone()),
        pool(4, 128)?,
    )?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    assert!(matches!(
        writer.finish().outcome,
        RawEvt3Outcome::Complete(_)
    ));

    let recovered = RecoveredRecording::read(&path)?;
    let first_block_offset = recovered
        .blocks
        .first()
        .ok_or_else(|| io::Error::other("expected a recovered block"))?
        .record_offset_bytes;
    let body_bytes = 4 + attachments
        .iter()
        .map(|attachment| {
            ATTACHMENT_ENTRY_HEADER_BYTES + attachment.name.len() + attachment.payload.len()
        })
        .sum::<usize>();
    let record_bytes = RECORD_HEADER_BYTES + body_bytes + RECORD_TRAILER_BYTES;
    let record_offset = first_block_offset
        .checked_sub(record_bytes as u64)
        .ok_or_else(|| io::Error::other("attachment record offset underflow"))?;
    let original = fs::read(&path)?;
    let first_attachment = attachments
        .first()
        .ok_or_else(|| io::Error::other("expected a configuration-state attachment"))?;
    let payload_offset = find_bytes(&original, &first_attachment.payload).ok_or_else(|| {
        io::Error::other("configuration-state payload is present in the container")
    })?;

    let mut corrupt = original.clone();
    xor_byte(&mut corrupt, payload_offset, 0xff)?;
    fs::write(&path, &corrupt)?;
    let refused = RecoveredRecording::read(&path)?;
    assert!(refused.attachments.is_empty());
    assert!(refused.blocks.is_empty());
    match refused.outcome {
        RecoveryOutcome::Incomplete(RecoveryIssue::AttachmentRecordCrcMismatch {
            offset_bytes,
        }) if offset_bytes == record_offset => {}
        other => {
            return Err(io::Error::other(format!("unexpected recovery outcome: {other:?}")).into());
        }
    }

    let mut corrupt_with_record_crc = original;
    xor_byte(&mut corrupt_with_record_crc, payload_offset, 0xff)?;
    let body_start = usize::try_from(record_offset)?
        .checked_add(RECORD_HEADER_BYTES)
        .ok_or_else(|| io::Error::other("attachment body offset overflow"))?;
    let mut crc = Crc32::new();
    crc.update(byte_range(
        &corrupt_with_record_crc,
        body_start,
        body_bytes,
    )?);
    let crc_offset = usize::try_from(record_offset)?
        .checked_add(12)
        .ok_or_else(|| io::Error::other("attachment checksum offset overflow"))?;
    write_bytes(
        &mut corrupt_with_record_crc,
        crc_offset,
        &crc.finish().to_le_bytes(),
    )?;
    fs::write(&path, &corrupt_with_record_crc)?;
    let refused = RecoveredRecording::read(&path)?;
    assert!(refused.attachments.is_empty());
    match refused.outcome {
        RecoveryOutcome::Incomplete(RecoveryIssue::AttachmentCrcMismatch {
            offset_bytes,
            index,
            name,
        }) if offset_bytes == record_offset => {
            assert_eq!(index, 0);
            assert_eq!(name.as_str(), "configuration-state.pcapmsg");
        }
        other => {
            return Err(io::Error::other(format!("unexpected recovery outcome: {other:?}")).into());
        }
    }
    Ok(())
}

#[test]
fn version_one_containers_remain_readable_with_the_legacy_layout()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("legacy.evt3");
    let writer = RawEvt3Writer::create(
        &path,
        spec()?.with_container_version(ContainerVersion::V1),
        pool(4, 64)?,
    )?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    let finish = writer.finish();
    let marker = complete_marker(&finish)?;

    let recovered = RecoveredRecording::read(&path)?;
    assert_eq!(recovered.header.version, 1);
    assert!(recovered.attachments.is_empty());
    assert_eq!(
        recovered.manifest.get("provenance.container"),
        Some(CONTAINER_NAME_LEGACY)
    );
    assert_eq!(recovered.manifest.get("provenance.attachments"), None);
    assert_eq!(recovered.outcome, RecoveryOutcome::Complete(marker));
    assert_eq!(recovered.file_bytes, finish.file_bytes_written);

    let raw = fs::read(&path)?;
    assert_eq!(read_u16_le(&raw, 8)?, 1);
    assert_eq!(read_u16_le(&raw, 12)?, 0);
    assert!(
        !raw.windows(4)
            .any(|window| window == ATTACHMENT_MAGIC.to_le_bytes().as_slice())
    );
    let (name_length, serial_length, manifest_length) = header_lengths(&raw)?;
    let first_block = recovered
        .blocks
        .first()
        .ok_or_else(|| io::Error::other("expected a recovered block"))?;
    let expected_offset =
        u64::try_from(FILE_HEADER_FIXED_BYTES + name_length + serial_length + manifest_length)?;
    assert_eq!(first_block.record_offset_bytes, expected_offset);
    Ok(())
}

#[test]
fn version_one_specs_refuse_attachments_before_file_creation()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("legacy-attachment.evt3");
    let spec = spec()?
        .with_container_version(ContainerVersion::V1)
        .with_attachments(attachment_payloads());
    match RawEvt3Writer::create(&path, spec, pool(4, 64)?) {
        Err(RawEvt3Error::InvalidConfiguration(message)) => {
            assert!(message.contains("version 1"), "{message}")
        }
        Err(other) => {
            return Err(
                io::Error::other(format!("expected a version rejection, got {other}")).into(),
            );
        }
        Ok(_) => {
            return Err(io::Error::other(
                "the writer accepted attachments in a version 1 container",
            )
            .into());
        }
    }
    assert!(!path.exists());
    Ok(())
}

#[test]
fn invalid_attachments_are_rejected_before_file_creation() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = TestDirectory::new()?;
    let path = directory.path().join("invalid-attachment.evt3");
    let duplicate_kind = vec![
        RawEvt3Attachment::new(
            AttachmentKind::ConfigurationState,
            "configuration-state.pcapmsg",
            payload(32, 1),
        ),
        RawEvt3Attachment::new(
            AttachmentKind::ConfigurationState,
            "second-state.pcapmsg",
            payload(32, 2),
        ),
    ];
    let mut bad_crc = attachment_payloads();
    let first = bad_crc
        .first_mut()
        .ok_or_else(|| io::Error::other("expected a configuration-state attachment"))?;
    first.crc32 ^= 0x1;
    let bad_name = vec![RawEvt3Attachment::new(
        AttachmentKind::ConfigurationState,
        "Configuration State",
        payload(32, 3),
    )];
    for (label, attachments) in [
        ("duplicate-kind", duplicate_kind),
        ("bad-crc", bad_crc),
        ("bad-name", bad_name),
    ] {
        match RawEvt3Writer::create(&path, spec()?.with_attachments(attachments), pool(4, 64)?) {
            Err(RawEvt3Error::InvalidConfiguration(_)) => {}
            Err(other) => {
                return Err(io::Error::other(format!("{label}: unexpected error {other}")).into());
            }
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "{label}: the writer accepted an invalid attachment"
                ))
                .into());
            }
        }
        assert!(!path.exists(), "{label}: the writer created a file");
    }
    Ok(())
}

#[test]
fn raw_evt3_io_failures_convert_from_io_and_keep_the_original_source()
-> Result<(), Box<dyn std::error::Error>> {
    let error: RawEvt3Error =
        io::Error::new(io::ErrorKind::StorageFull, "injected storage exhaustion").into();
    assert!(matches!(&error, RawEvt3Error::Io(_)));
    assert_eq!(
        error.to_string(),
        "raw EVT3 container I/O failed: injected storage exhaustion"
    );
    let source = std::error::Error::source(&error)
        .ok_or_else(|| io::Error::other("I/O failures keep their cause"))?;
    let original = source
        .downcast_ref::<io::Error>()
        .ok_or_else(|| io::Error::other("the source is the original I/O error"))?;
    assert_eq!(original.kind(), io::ErrorKind::StorageFull);
    assert_eq!(original.to_string(), "injected storage exhaustion");
    Ok(())
}

#[test]
fn recovery_issues_keep_their_variant_identity_and_messages()
-> Result<(), Box<dyn std::error::Error>> {
    let cases = [
        (
            RecoveryIssue::MissingCompletion,
            "completion marker is absent",
        ),
        (
            RecoveryIssue::TruncatedRecord { offset_bytes: 96 },
            "record at byte 96 is truncated",
        ),
        (
            RecoveryIssue::UnexpectedRecordMagic { offset_bytes: 96 },
            "record at byte 96 has an unknown magic",
        ),
        (
            RecoveryIssue::UnsupportedRecordKind {
                offset_bytes: 96,
                kind: 9,
            },
            "record at byte 96 has unsupported kind 9",
        ),
        (
            RecoveryIssue::InvalidRecordFlags {
                offset_bytes: 96,
                flags: 3,
            },
            "record at byte 96 has nonzero flags 0x3",
        ),
        (
            RecoveryIssue::InvalidRecordLength {
                offset_bytes: 96,
                body_bytes: 7,
            },
            "record at byte 96 declares an invalid 7-byte body",
        ),
        (
            RecoveryIssue::InvalidBlockField {
                offset_bytes: 96,
                detail: "reserved field is nonzero".to_owned(),
            },
            "block at byte 96 is invalid: reserved field is nonzero",
        ),
        (
            RecoveryIssue::BlockCrcMismatch {
                offset_bytes: 96,
                sequence: 2,
            },
            "block 2 at byte 96 failed its body checksum",
        ),
        (
            RecoveryIssue::BlockTrailerMismatch {
                offset_bytes: 96,
                sequence: 2,
            },
            "block 2 at byte 96 has a missing or corrupt trailer",
        ),
        (
            RecoveryIssue::SequenceMismatch {
                expected: 2,
                actual: 3,
            },
            "block sequence 3 does not follow the expected 2",
        ),
        (
            RecoveryIssue::NonMonotonicReceipt { sequence: 2 },
            "block 2 has a host receipt monotonic timestamp below its predecessor",
        ),
        (
            RecoveryIssue::CompletionCrcMismatch { offset_bytes: 96 },
            "completion record at byte 96 failed its checksum",
        ),
        (
            RecoveryIssue::CompletionTrailerMismatch { offset_bytes: 96 },
            "completion record at byte 96 has a missing or corrupt trailer",
        ),
        (
            RecoveryIssue::CompletionMismatch {
                detail: "completion timestamp is zero".to_owned(),
            },
            "completion record is inconsistent: completion timestamp is zero",
        ),
        (
            RecoveryIssue::MissingAttachmentTable { offset_bytes: 96 },
            "attachment record is absent at byte 96 of a version 2 container",
        ),
        (
            RecoveryIssue::DuplicateAttachmentTable { offset_bytes: 96 },
            "attachment record at byte 96 is not the first record of a version 2 container",
        ),
        (
            RecoveryIssue::AttachmentRecordCrcMismatch { offset_bytes: 96 },
            "attachment record at byte 96 failed its checksum",
        ),
        (
            RecoveryIssue::AttachmentRecordTrailerMismatch { offset_bytes: 96 },
            "attachment record at byte 96 has a missing or corrupt trailer",
        ),
        (
            RecoveryIssue::AttachmentField {
                offset_bytes: 96,
                detail: "attachment name is truncated".to_owned(),
            },
            "attachment record at byte 96 is invalid: attachment name is truncated",
        ),
        (
            RecoveryIssue::AttachmentCrcMismatch {
                offset_bytes: 96,
                index: 1,
                name: "device-capabilities.pcapmsg".to_owned(),
            },
            "attachment 1 (\"device-capabilities.pcapmsg\") at byte 96 failed its payload checksum",
        ),
        (
            RecoveryIssue::TrailingData {
                offset_bytes: 96,
                length_bytes: 1,
            },
            "1 unexpected bytes follow the completion record at byte 96",
        ),
    ];
    for (issue, expected) in cases {
        assert_eq!(issue.to_string(), expected);
        assert!(std::error::Error::source(&issue).is_none());
    }

    let attachment_issue = RecoveryIssue::AttachmentCrcMismatch {
        offset_bytes: 4096,
        index: 1,
        name: "configuration-state.pcapmsg".to_owned(),
    };
    match attachment_issue {
        RecoveryIssue::AttachmentCrcMismatch {
            offset_bytes,
            index,
            name,
        } => {
            assert_eq!(offset_bytes, 4096);
            assert_eq!(index, 1);
            assert_eq!(name, "configuration-state.pcapmsg");
        }
        other => {
            return Err(io::Error::other(format!(
                "expected an attachment checksum issue, got {other:?}"
            ))
            .into());
        }
    }
    Ok(())
}

#[test]
fn incomplete_reasons_stay_distinct_and_reach_admission_callers_as_a_source()
-> Result<(), Box<dyn std::error::Error>> {
    let cases = [
        (
            IncompleteReason::PoolExhausted { slots: 4 },
            "raw block pool with 4 slots was exhausted",
        ),
        (
            IncompleteReason::BlockTooLarge {
                length_bytes: 130,
                capacity_bytes: 128,
            },
            "raw block of 130 bytes exceeds the 128-byte slot capacity",
        ),
        (IncompleteReason::EmptyBlock, "raw block was empty"),
        (
            IncompleteReason::UnalignedBlock { length_bytes: 3 },
            "raw block length 3 is not aligned to 16-bit EVT3 words",
        ),
        (
            IncompleteReason::InvalidReceiptTimestamp,
            "host receipt UNIX timestamp is zero or unknown",
        ),
        (
            IncompleteReason::NonMonotonicReceipt {
                previous_monotonic_ns: 9,
                monotonic_ns: 8,
            },
            "host receipt monotonic timestamp regressed from 9 to 8",
        ),
        (
            IncompleteReason::SequenceExhausted,
            "host block sequence exhausted",
        ),
        (IncompleteReason::Cancelled, "raw recording was cancelled"),
        (
            IncompleteReason::SinkFailure {
                operation: "write_block".to_owned(),
                message: "injected transport failure".to_owned(),
                source: SinkError::new(io::ErrorKind::StorageFull, "injected transport failure"),
            },
            "raw container write_block failed: injected transport failure",
        ),
        (
            IncompleteReason::InvalidCompletionTimestamp(CompletionTimestampError::Unavailable),
            "completion timestamp is unavailable: completion timestamp is unavailable",
        ),
        (
            IncompleteReason::WriterPanicked,
            "raw writer thread panicked",
        ),
    ];
    for (reason, expected) in cases {
        assert_eq!(reason.to_string(), expected);
        match &reason {
            IncompleteReason::SinkFailure { source, .. } => {
                let chained = std::error::Error::source(&reason)
                    .ok_or_else(|| io::Error::other("sink failure keeps its source"))?;
                let typed = chained
                    .downcast_ref::<SinkError>()
                    .ok_or_else(|| io::Error::other("sink failure source is typed"))?;
                assert_eq!(typed, source);
            }
            IncompleteReason::InvalidCompletionTimestamp(error) => {
                let chained = std::error::Error::source(&reason).ok_or_else(|| {
                    io::Error::other("completion timestamp failure keeps its source")
                })?;
                let typed = chained
                    .downcast_ref::<CompletionTimestampError>()
                    .ok_or_else(|| io::Error::other("completion timestamp source is typed"))?;
                assert_eq!(typed, error);
            }
            _ => assert!(std::error::Error::source(&reason).is_none()),
        }
    }

    let reason = IncompleteReason::PoolExhausted { slots: 4 };
    let admission = AdmissionError::Incomplete(reason.clone());
    assert!(matches!(&admission, AdmissionError::Incomplete(_)));
    assert_eq!(
        admission.to_string(),
        "raw writer is incomplete: raw block pool with 4 slots was exhausted"
    );
    let source = std::error::Error::source(&admission)
        .ok_or_else(|| io::Error::other("incomplete admission keeps its reason"))?;
    assert_eq!(source.downcast_ref::<IncompleteReason>(), Some(&reason));
    assert_eq!(
        std::error::Error::source(&admission)
            .and_then(|source| source.downcast_ref::<IncompleteReason>())
            .map(ToString::to_string),
        Some("raw block pool with 4 slots was exhausted".to_owned())
    );

    let closed = AdmissionError::Closed;
    assert!(matches!(&closed, AdmissionError::Closed));
    assert_eq!(
        closed.to_string(),
        "raw writer is no longer accepting blocks"
    );
    assert!(std::error::Error::source(&closed).is_none());
    Ok(())
}

#[test]
fn sensor_geometry_preserves_raw_evt3_uint16_edge_and_pixel_limits()
-> Result<(), Box<dyn std::error::Error>> {
    let evk4 = SensorGeometry::new(1280, 720)?;
    assert_eq!((evk4.width_px(), evk4.height_px()), (1280, 720));
    assert_eq!(evk4.pixel_count(), 921_600);
    let maximum_pixels = SensorGeometry::new(65_535, 256)?;
    assert_eq!(
        (maximum_pixels.width_px(), maximum_pixels.height_px()),
        (65_535, 256)
    );
    assert_eq!(maximum_pixels.pixel_count(), 16_776_960);
    for (width, height) in [(0, 1), (1, 0), (65_536, 1), (1, 65_536), (65_535, 257)] {
        assert!(
            matches!(
                SensorGeometry::new(width, height),
                Err(RawEvt3Error::InvalidGeometry {
                    context: GeometryErrorContext::Configuration,
                    width_px,
                    height_px,
                    ..
                }) if width_px == width && height_px == height
            ),
            "{width}x{height} must remain outside raw EVT3 bounds"
        );
    }
    Ok(())
}

#[test]
fn version_two_requires_the_attachment_channel_before_blocks()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("missing-attachments.evt3");
    let writer = RawEvt3Writer::create(&path, spec()?, pool(4, 64)?)?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    assert!(matches!(
        writer.finish().outcome,
        RawEvt3Outcome::Complete(_)
    ));
    let recovered = RecoveredRecording::read(&path)?;
    let first_block_offset = recovered
        .blocks
        .first()
        .ok_or_else(|| io::Error::other("expected a recovered block"))?
        .record_offset_bytes;
    let record_bytes = RECORD_HEADER_BYTES + 4 + RECORD_TRAILER_BYTES;
    let attachment_offset = first_block_offset
        .checked_sub(record_bytes as u64)
        .ok_or_else(|| io::Error::other("attachment record offset underflow"))?;
    let start = usize::try_from(attachment_offset)?;
    let end = usize::try_from(first_block_offset)?;
    let mut bytes = fs::read(&path)?;
    bytes.drain(start..end);
    fs::write(&path, &bytes)?;

    let refused = RecoveredRecording::read(&path)?;
    assert!(refused.attachments.is_empty());
    assert!(matches!(
        refused.outcome,
        RecoveryOutcome::Incomplete(RecoveryIssue::MissingAttachmentTable { .. })
    ));
    Ok(())
}

#[test]
fn streaming_reader_yields_blocks_and_completion_like_full_recovery()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("streaming.evt3");
    let payloads = vec![payload(64, 1), payload(96, 2), payload(32, 3)];
    let receipt = write_blocks(&path, &payloads)?;
    let recovered = RecoveredRecording::read(&path)?;
    let mut stream = RawEvt3Stream::open(&path)?;
    let mut streamed = Vec::new();
    loop {
        match stream.next_item()? {
            Some(RawEvt3StreamItem::Block(block)) => streamed.push(block.payload),
            Some(RawEvt3StreamItem::Complete(marker)) => {
                assert_eq!(marker, complete_marker(&receipt)?);
                break;
            }
            None => {
                return Err(io::Error::other("stream ended before its completion record").into());
            }
        }
    }
    let summary = stream.finish()?;
    assert_eq!(streamed, payloads);
    assert_eq!(summary.block_count, payloads.len() as u64);
    assert_eq!(
        summary.payload_bytes,
        payloads.iter().map(|payload| payload.len() as u64).sum()
    );
    assert_eq!(
        recovered
            .blocks
            .iter()
            .map(|block| block.payload.clone())
            .collect::<Vec<_>>(),
        payloads
    );
    Ok(())
}

#[test]
fn incomplete_containers_are_refused_before_decoding() -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDirectory::new()?;
    let path = directory.path().join("incomplete.evt3");
    let writer = RawEvt3Writer::create(&path, spec()?, pool(4, 64)?)?;
    writer.admit_block(receipt(0), &payload(8, 1))?;
    writer.cancel();
    let finish = writer.finish();
    assert!(matches!(
        finish.outcome,
        RawEvt3Outcome::Incomplete(IncompleteReason::Cancelled)
    ));

    let error = match RawEvt3Stream::open(&path) {
        Ok(_) => return Err(io::Error::other("incomplete container must be refused").into()),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        RawEvt3Error::Incomplete(RecoveryIssue::MissingCompletion)
    ));
    Ok(())
}
