use std::{error::Error, io};

use native_camera::{CameraOpenErrorKind, NativeConfigurationValidationError};
use prophesee_events::{
    raw_evt3::{DerivationError, RawEvt3ReadError},
    replay_index::ReplayIndexError,
};

#[test]
fn typed_library_errors_preserve_thiserror_source_chains() {
    let configuration = NativeConfigurationValidationError::RateLimiterPeriod;
    let camera = native_camera::CameraOpenError::Configuration(configuration.clone());
    assert_eq!(camera.kind(), CameraOpenErrorKind::OpenFailure);
    let source = Error::source(&camera).expect("camera configuration source");
    assert_eq!(
        source.downcast_ref::<NativeConfigurationValidationError>(),
        Some(&configuration)
    );
    assert!(source.downcast_ref::<io::Error>().is_none());

    let read = RawEvt3ReadError::OpenHash {
        source: io::Error::new(io::ErrorKind::PermissionDenied, "hash source leaf"),
    };
    let direct = Error::source(&read).expect("raw read source");
    assert_eq!(
        direct.downcast_ref::<io::Error>().map(io::Error::kind),
        Some(io::ErrorKind::PermissionDenied)
    );
    let error = DerivationError::Source(read);
    let leaf = Error::source(&error).expect("derivation transparent source");
    assert_eq!(
        leaf.downcast_ref::<io::Error>().map(io::Error::kind),
        Some(io::ErrorKind::PermissionDenied)
    );

    let index = ReplayIndexError::OpenSource {
        source: io::Error::new(io::ErrorKind::NotFound, "replay index leaf"),
    };
    let leaf = Error::source(&index).expect("replay index source");
    assert_eq!(
        leaf.downcast_ref::<io::Error>().map(io::Error::kind),
        Some(io::ErrorKind::NotFound)
    );
}
