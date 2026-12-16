use crate::files::file_identity;
use crate::mcap::scan_mcap;
use crate::verify_input_unchanged;
use native_recording::{NativeRecorder, SOURCE_KIND_METADATA_KEY};
use native_stream_types::{NativeDeviceInfo, NativeRecordingConfiguration};
use std::{
    fs::{self, File},
    os::unix::fs::symlink,
    path::PathBuf,
};

#[test]
fn completion_alias_markers_after_open_and_at_eof_veto_descriptor_confirmation() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.mcap");
    let configuration = NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
    };
    NativeRecorder::start(
        &source,
        &NativeDeviceInfo {
            name: "synthetic completion alias fixture".into(),
            serial: "completion-alias".into(),
            width: 4,
            height: 3,
        },
        Some(&configuration),
    )
    .unwrap()
    .finish()
    .unwrap();
    let original = fs::read(&source).unwrap();
    let alias = directory.path().join("alias.mcap");
    symlink(&source, &alias).unwrap();
    for at_eof in [false, true] {
        for marked in [&source, &alias] {
            for suffix in [".incomplete", ".incomplete.recovery"] {
                for dangling in [false, true] {
                    let mut file = File::open(&alias).unwrap();
                    let identity = file_identity(&file.metadata().unwrap());
                    verify_input_unchanged(&alias, &file, &identity).unwrap();
                    if at_eof {
                        scan_mcap(&mut file, |_| Ok(())).unwrap();
                    }
                    let mut marker = marked.as_os_str().to_owned();
                    marker.push(suffix);
                    let marker = PathBuf::from(marker);
                    if dangling {
                        symlink("missing-marker-target", &marker).unwrap();
                    } else {
                        fs::write(&marker, b"unconfirmed").unwrap();
                    }
                    assert!(
                        verify_input_unchanged(&alias, &file, &identity)
                            .unwrap_err()
                            .contains("incomplete or finalization is unconfirmed")
                    );
                    assert_eq!(file_identity(&file.metadata().unwrap()), identity);
                    fs::remove_file(marker).unwrap();
                    verify_input_unchanged(&alias, &file, &identity).unwrap();
                    assert_eq!(fs::read(&source).unwrap(), original);
                }
            }
        }
    }
}

#[test]
fn completion_alias_identity_rejects_retargeted_source_and_resolution_failure() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.mcap");
    let other = directory.path().join("other.mcap");
    fs::write(&source, b"original descriptor").unwrap();
    fs::write(&other, b"different descriptor").unwrap();
    let alias = directory.path().join("alias.mcap");
    symlink(&source, &alias).unwrap();
    let file = File::open(&alias).unwrap();
    let identity = file_identity(&file.metadata().unwrap());
    fs::remove_file(&alias).unwrap();
    symlink(&other, &alias).unwrap();
    assert!(
        verify_input_unchanged(&alias, &file, &identity)
            .unwrap_err()
            .contains("changed")
    );
    fs::remove_file(&alias).unwrap();
    symlink("missing-target", &alias).unwrap();
    assert!(
        verify_input_unchanged(&alias, &file, &identity)
            .unwrap_err()
            .contains("cannot resolve")
    );
}
