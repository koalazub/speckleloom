use std::error::Error;

#[test]
fn typed_library_errors_preserve_thiserror_source_chains() {
    let camera = native_camera::CameraOpenError::Configuration(
        native_camera::NativeConfigurationValidationError::RateLimiterPeriod,
    );
    let source = Error::source(&camera).expect("camera configuration source");
    assert!(source.to_string().contains("rate-limiter"), "{source}");

    let read = prophesee_events::raw_evt3::RawEvt3ReadError::OpenHash {
        source: std::io::Error::other("hash source leaf"),
    };
    let error = prophesee_events::raw_evt3::DerivationError::Source(read);
    let inner = Error::source(&error).expect("derivation source");
    let leaf = Error::source(inner).expect("io source");
    assert!(leaf.to_string().contains("hash source leaf"), "{leaf}");

    let index = prophesee_events::replay_index::ReplayIndexError::OpenSource {
        source: std::io::Error::other("replay index leaf"),
    };
    let leaf = Error::source(&index).expect("replay index source");
    assert!(leaf.to_string().contains("replay index leaf"), "{leaf}");
}
