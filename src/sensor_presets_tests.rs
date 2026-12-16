use super::*;
use std::sync::{Arc, Barrier};

fn driver() -> PresetDriver {
    PresetDriver::from_capabilities(
        &configuration::evk4_device_capabilities("0.17.0", None).unwrap(),
    )
    .unwrap()
}

fn sensor_configuration() -> DeviceSensorConfiguration {
    let mut config = DeviceSensorConfiguration::default();
    config.biases.diff_on = 42;
    config.biases.diff_off = 17;
    config.x_mask[19] = u64::MAX;
    config.y_mask[11] = 65535;
    config.pixel_mask[0] = 1280 * 720;
    config.clock = wire::ClockValue::InternalWithOutputEnabled;
    config.rate_limiter = Some(RateLimiter {
        reference_period_us: 200,
        maximum_events_per_period: (1 << 22) - 1,
    });
    config
}

#[test]
fn legacy_preset_on_disk_contract_pins_exact_ordered_keys_values_and_decode() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Bench thresholds.sensor-preset");
    save_new(&path, driver(), sensor_configuration()).unwrap();
    let expected = concat!(
        "format=prophesee-sensor-preset\n",
        "schema_version=1\n",
        "name=Bench thresholds\n",
        "driver.name=neuromorphic_drivers\n",
        "driver.version=0.17.0\n",
        "driver.model=PropheseeEvk4\n",
        "value_origin=operator-draft\n",
        "hardware_verification=not-asserted\n",
        "biases.pr=0\n",
        "biases.fo=0\n",
        "biases.hpf=0\n",
        "biases.diff_on=42\n",
        "biases.diff=0\n",
        "biases.diff_off=17\n",
        "biases.inv=0\n",
        "biases.refr=0\n",
        "biases.reqpuy=0\n",
        "biases.reqpux=0\n",
        "biases.sendreqpdy=0\n",
        "biases.unknown_1=0\n",
        "biases.unknown_2=0\n",
        "x_mask=0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,18446744073709551615\n",
        "y_mask=0,0,0,0,0,0,0,0,0,0,0,65535\n",
        "pixel_mask=921600,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0\n",
        "mask_intersection_only=false\n",
        "enable_external_trigger=true\n",
        "enable_output=true\n",
        "clock=internal-with-output\n",
        "rate_limiter=enabled\n",
        "rate_limiter.reference_period_us=200\n",
        "rate_limiter.maximum_events_per_period=4194303\n",
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    let legacy_path = directory.path().join("Legacy.sensor-preset");
    fs::write(
        &legacy_path,
        expected.replace("name=Bench thresholds", "name=Legacy"),
    )
    .unwrap();
    let decoded = load(&legacy_path, &driver()).unwrap();
    assert_eq!(decoded.name(), "Legacy");
    assert_eq!(decoded.configuration(), &sensor_configuration());
    assert_eq!(decoded.driver(), &driver());
}

#[test]
fn named_preset_round_trip_preserves_exact_integers_and_draft_provenance() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Bench thresholds.sensor-preset");
    let original = sensor_configuration();
    let saved = save_new(&path, driver(), original.clone()).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.starts_with(
            "format=prophesee-sensor-preset\nschema_version=1\nname=Bench thresholds\n"
        )
    );
    assert!(text.contains("value_origin=operator-draft\nhardware_verification=not-asserted\n"));
    assert!(text.contains(
        "driver.name=neuromorphic_drivers\ndriver.version=0.17.0\ndriver.model=PropheseeEvk4\n"
    ));
    assert!(text.contains("18446744073709551615"));
    assert!(text.contains("rate_limiter.reference_period_us=200\n"));
    assert_eq!(text.lines().count(), MAX_PRESET_FIELDS);
    let loaded = load(&path, &driver()).unwrap();
    assert_eq!(saved, loaded);
    assert_eq!(loaded.configuration(), &original);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn existing_preset_and_other_existing_files_are_never_overwritten() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Existing.sensor-preset");
    fs::write(&path, b"user-authored contents").unwrap();
    assert_eq!(
        save_new(&path, driver(), sensor_configuration()).unwrap_err(),
        PresetError::AlreadyExists
    );
    assert!(
        PresetError::AlreadyExists
            .to_string()
            .contains("already has that name")
    );
    assert_eq!(fs::read(&path).unwrap(), b"user-authored contents");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn concurrent_publication_has_one_complete_winner_and_no_temporary_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Concurrent.sensor-preset");
    let barrier = Arc::new(Barrier::new(2));
    let workers = (0..2)
        .map(|index| {
            let path = path.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let mut config = sensor_configuration();
                config.biases.diff_on = index;
                barrier.wait();
                save_new(&path, driver(), config)
            })
        })
        .collect::<Vec<_>>();
    let results = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        load(&path, &driver()).unwrap(),
        results.into_iter().find_map(Result::ok).unwrap()
    );
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn real_files_reject_malformed_schema_types_ranges_and_driver_identity() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Malformed.sensor-preset");
    save_new(&path, driver(), sensor_configuration()).unwrap();
    let original = fs::read_to_string(&path).unwrap();
    for (before, after) in [
        ("schema_version=1", "schema_version=2"),
        ("schema_version=1", "schema_version=true"),
        ("format=prophesee-sensor-preset", "format=another-format"),
        ("driver.version=0.17.0", "driver.version=0.18.2"),
        ("driver.name=neuromorphic_drivers", "driver.name=other"),
        ("driver.model=PropheseeEvk4", "driver.model=PropheseeEvk3"),
        (
            "value_origin=operator-draft",
            "value_origin=device-readback",
        ),
        (
            "hardware_verification=not-asserted",
            "hardware_verification=verified",
        ),
        ("biases.diff_on=42", "biases.diff_on=256"),
        ("biases.diff_on=42", "biases.diff_on=-1"),
        ("biases.diff_on=42", "biases.diff_on=true"),
        ("biases.diff_on=42", "biases.diff_on=42.0"),
        ("biases.diff_on=42", "biases.diff_on=+42"),
        ("biases.diff_on=42", "biases.diff_on=32768"),
        ("enable_output=true", "enable_output=1"),
        ("clock=internal-with-output", "clock=unknown"),
        (
            "rate_limiter.reference_period_us=200",
            "rate_limiter.reference_period_us=0",
        ),
        (
            "rate_limiter.reference_period_us=200",
            "rate_limiter.reference_period_us=201",
        ),
        (
            "rate_limiter.maximum_events_per_period=4194303",
            "rate_limiter.maximum_events_per_period=4194304",
        ),
        ("rate_limiter=enabled", "rate_limiter=disabled"),
        ("pixel_mask=921600", "pixel_mask=921601"),
        ("18446744073709551615", "18446744073709551616"),
        ("name=Malformed", "name= "),
    ] {
        assert!(original.contains(before), "{before}");
        fs::write(&path, original.replace(before, after)).unwrap();
        assert!(load(&path, &driver()).is_err(), "accepted {after}");
    }
    for text in [
        original.replace("biases.fo=0\n", ""),
        format!("{original}biases.fo=0\n"),
        format!("{original}applied=true\n"),
        format!("{original}invalid line\n"),
        original.replace(
            &format!("x_mask={}", encode_mask(&sensor_configuration().x_mask)),
            "x_mask=0",
        ),
        original.replace(
            &format!("y_mask={}", encode_mask(&sensor_configuration().y_mask)),
            &format!("y_mask={}65536", "0,".repeat(11)),
        ),
    ] {
        fs::write(&path, text).unwrap();
        assert!(load(&path, &driver()).is_err());
    }
    fs::write(&path, [255, 254]).unwrap();
    assert_eq!(load(&path, &driver()).unwrap_err(), PresetError::NotUtf8);
    assert!(PresetError::NotUtf8.to_string().contains("UTF-8"));
}

#[test]
fn bounded_loading_rejects_large_nonregular_and_symlink_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Large.sensor-preset");
    fs::write(&path, vec![b'x'; MAX_PRESET_BYTES + 1]).unwrap();
    assert!(
        load(&path, &driver())
            .unwrap_err()
            .to_string()
            .contains("16 KiB")
    );
    assert!(load(directory.path(), &driver()).is_err());
    let link = directory.path().join("Link.sensor-preset");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(load(&link, &driver()).is_err());
    assert!(save_new(&link, driver(), sensor_configuration()).is_err());
    let fifo = directory.path().join("Pipe.sensor-preset");
    let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert!(load(&fifo, &driver()).is_err());
}

#[test]
fn invalid_save_never_publishes_a_file_and_disabled_limiter_round_trips() {
    let directory = tempfile::tempdir().unwrap();
    for name in [
        "No extension",
        ".sensor-preset",
        " Trailing.sensor-preset",
        "Line\nbreak.sensor-preset",
    ] {
        assert!(
            save_new(
                &directory.path().join(name),
                driver(),
                sensor_configuration()
            )
            .is_err()
        );
    }
    let path = directory.path().join("Invalid.sensor-preset");
    let mut config = sensor_configuration();
    config.biases.fo = 256;
    assert!(save_new(&path, driver(), config).is_err());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    save_new(&path, driver(), DeviceSensorConfiguration::default()).unwrap();
    assert_eq!(
        load(&path, &driver()).unwrap().configuration().rate_limiter,
        None
    );
}

#[test]
fn preset_driver_requires_exact_native_camera_profile() {
    for version in ["0.18.2", "test-driver", "0.17.1"] {
        let capabilities = configuration::evk4_device_capabilities(version, None).unwrap();
        assert_eq!(
            PresetDriver::from_capabilities(&capabilities),
            Err(PresetError::DriverProfileMismatch)
        );
    }
    let mut capabilities = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
    capabilities.model = wire::DeviceModel::PropheseeEvk3Hd;
    assert_eq!(
        PresetDriver::from_capabilities(&capabilities),
        Err(PresetError::DriverProfileMismatch)
    );
}

#[test]
fn preset_schema_table_derives_field_count_and_parses_keys_once() {
    assert_eq!(MAX_PRESET_FIELDS, PRESET_SCHEMA.fields.len());
    for (index, field) in PRESET_SCHEMA.fields.into_iter().enumerate() {
        assert_eq!(field.index(), index);
        assert_eq!(PresetField::parse_key(&field.to_string()), Some(field));
    }
    assert_eq!(
        PresetField::parse_key("schema_version"),
        Some(PresetField::SchemaVersion)
    );
    let bias_fields = PRESET_SCHEMA
        .fields
        .iter()
        .filter_map(|field| match field {
            PresetField::Bias(bias) => Some(*bias),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(bias_fields, configuration::BiasField::ALL.to_vec());
    for bias in configuration::BiasField::ALL {
        let field = PresetField::Bias(bias);
        assert_eq!(PresetField::parse_key(bias.path()), Some(field));
    }
}

#[test]
fn preset_decode_reports_typed_field_and_schema_errors() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Typed errors.sensor-preset");
    save_new(&path, driver(), sensor_configuration()).unwrap();
    let original = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        original.replace("biases.diff_on=42", "biases.diff_on=two"),
    )
    .unwrap();
    assert_eq!(
        load(&path, &driver()).unwrap_err(),
        PresetError::InvalidDecimal(PresetField::Bias(configuration::BiasField::DiffOn))
    );
    fs::write(
        &path,
        original.replace("schema_version=1", "schema_version=2"),
    )
    .unwrap();
    assert_eq!(
        load(&path, &driver()).unwrap_err(),
        PresetError::UnsupportedConstant {
            field: PresetField::SchemaVersion,
            expected: PRESET_SCHEMA.version.to_string(),
        }
    );
    fs::write(&path, original.replace("biases.fo=0\n", "")).unwrap();
    assert_eq!(
        load(&path, &driver()).unwrap_err(),
        PresetError::MissingField(PresetField::Bias(configuration::BiasField::Fo))
    );
}
