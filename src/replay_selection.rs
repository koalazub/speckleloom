mod request;
mod selection;

#[cfg(test)]
use self::request::MCAP_MAGIC;
#[cfg(test)]
pub use self::request::ReplaySelectionError;
pub use self::request::{
    PickerOutcome, ReplayRequest, ReplaySourceKind, classify_prompt_selection, is_raw_evt3,
};
pub use self::selection::{PlaybackSelection, ReplayCompletion, ReplaySelection};
#[cfg(test)]
pub use self::selection::{PlaybackSelectionError, SensorTimeRange};

#[cfg(test)]
mod tests {
    use super::{
        MCAP_MAGIC, PickerOutcome, ReplayRequest, ReplaySelection, ReplaySelectionError,
        ReplaySourceKind, classify_prompt_selection,
    };
    use native_raw_evt3::{
        HostReceipt, RawEvt3PoolConfig, RawEvt3Spec, RawEvt3Writer, SensorGeometry, SourceIdentity,
        SourceKind, SourceModel,
    };
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    static NEXT_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

    struct TemporaryDirectory(PathBuf);

    impl TemporaryDirectory {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "replay-picker-{}-{}-{label}",
                std::process::id(),
                NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("replay selection test operation");
            Self(path)
        }

        fn mcap(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, MCAP_MAGIC).expect("replay selection test operation");
            path
        }

        fn raw_evt3(&self, name: &str, complete: bool) -> PathBuf {
            let path = self.0.join(name);
            let spec = RawEvt3Spec::new(
                SourceIdentity::new(
                    SourceKind::Camera,
                    SourceModel::PropheseeEvk4,
                    "Prophesee EVK4",
                    "00000001",
                )
                .expect("replay selection test operation"),
                SensorGeometry::new(1280, 720).expect("replay selection test operation"),
                1,
                [0x11; 16],
            );
            let writer = RawEvt3Writer::create(&path, spec, RawEvt3PoolConfig::default())
                .expect("replay selection test operation");
            let payload: Vec<u8> = [0x6005u16, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500]
                .iter()
                .flat_map(|word| word.to_le_bytes())
                .collect();
            writer
                .admit_block(
                    HostReceipt {
                        unix_ns: 1_000,
                        monotonic_ns: 2_000,
                    },
                    &payload,
                )
                .expect("replay selection test operation");
            if !complete {
                writer.cancel();
            }
            let _ = writer.finish();
            path
        }
    }

    impl Drop for TemporaryDirectory {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir_all(&self.0) {
                eprintln!("could not remove replay selection test directory: {error}");
            }
        }
    }

    #[test]
    fn prompt_without_selection_is_cancelled() {
        assert_eq!(classify_prompt_selection(None), PickerOutcome::Cancelled);
        assert_eq!(
            classify_prompt_selection(Some(Vec::new())),
            PickerOutcome::Rejected(ReplaySelectionError::NoFiles)
        );
    }

    #[test]
    fn prompt_selection_preserves_unicode_spaces_in_full_path() {
        let root = TemporaryDirectory::new("配置 with spaces");
        let selected = root.mcap("事件 数据.MCAP");
        let PickerOutcome::Selected(request) =
            classify_prompt_selection(Some(vec![selected.clone()]))
        else {
            panic!("valid MCAP path was not admitted")
        };
        assert_eq!(request.path(), selected);
    }

    #[test]
    fn loop_selection_persists_with_the_recording_and_reports_its_range() {
        let root = TemporaryDirectory::new("loop");
        let path = root.mcap("looped.mcap");
        let request =
            ReplayRequest::validate(path.clone()).expect("replay selection test operation");
        let mut selection = ReplaySelection::Empty;
        selection.load(request.clone());
        assert!(selection.toggle_looping());
        let range = super::SensorTimeRange::new(250, 750).expect("replay selection test operation");
        selection.set_playback_selection(super::PlaybackSelection::Committed(range));
        selection.load(request);
        assert!(selection.looping());
        assert_eq!(selection.playback_selection().committed(), Some(range));
        assert_eq!(
            selection.playback_selection(),
            super::PlaybackSelection::Committed(range)
        );
        assert_eq!(selection.path(), Some(path.as_path()));
    }

    #[test]
    fn playback_selection_tracks_drafts_and_commits_only_complete_ranges() {
        use super::{PlaybackSelection, PlaybackSelectionError, SensorTimeRange};

        let in_only = PlaybackSelection::from_endpoints(Some(250), None)
            .expect("replay selection test operation");
        assert_eq!(in_only, PlaybackSelection::InPoint { in_point_us: 250 });
        assert_eq!(in_only.committed(), None);

        let out_only = PlaybackSelection::from_endpoints(None, Some(750))
            .expect("replay selection test operation");
        assert_eq!(
            out_only,
            PlaybackSelection::OutPointExclusive {
                out_point_us_exclusive: 750
            }
        );
        assert_eq!(out_only.committed(), None);

        let committed = PlaybackSelection::from_endpoints(Some(250), Some(750))
            .expect("replay selection test operation");
        assert_eq!(
            committed.committed(),
            Some(SensorTimeRange::new(250, 750).expect("replay selection test operation"))
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(Some(250), None),
            Ok(in_only)
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(None, Some(750)),
            Ok(out_only)
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(None, None),
            Ok(PlaybackSelection::Empty)
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(Some(750), Some(250)),
            Err(PlaybackSelectionError::EmptyRange {
                start_us: 750,
                end_us_exclusive: 250,
            })
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(Some(250), Some(250)),
            Err(PlaybackSelectionError::EmptyRange {
                start_us: 250,
                end_us_exclusive: 250,
            })
        );
        assert!(SensorTimeRange::new(250, (1_u128 << 64) + 1).is_err());
        assert_eq!(
            SensorTimeRange::new(250, 1_u128 << 64)
                .expect("replay selection test operation")
                .end_us_exclusive,
            1_u128 << 64
        );
    }

    #[test]
    fn restart_preserves_the_loaded_path_and_loop_preference() {
        let root = TemporaryDirectory::new("restart");
        let path = root.mcap("restart.mcap");
        let request =
            ReplayRequest::validate(path.clone()).expect("replay selection test operation");
        let mut selection = ReplaySelection::Empty;
        selection.load(request.clone());
        selection.set_looping(true);
        selection.load(request.clone());
        assert!(selection.looping());
        assert_eq!(
            selection
                .restart_request()
                .expect("replay selection test operation")
                .path(),
            path
        );
        selection.set_looping(false);
        assert!(selection.is_loaded());
    }

    #[test]
    fn only_single_regular_mcap_files_with_mcap_signature_are_admitted() {
        let root = TemporaryDirectory::new("admission");
        let valid = root.mcap("capture.MCAP");
        let request = ReplayRequest::from_external_paths(std::slice::from_ref(&valid))
            .expect("replay selection test operation");
        assert_eq!(request.path(), valid);
        assert_eq!(request.source_kind(), ReplaySourceKind::Mcap);
        assert_eq!(request.evidence_path(), None);
        assert_eq!(
            ReplayRequest::from_external_paths(&[]),
            Err(ReplaySelectionError::NoFiles)
        );
        assert_eq!(
            ReplayRequest::from_external_paths(&[valid.clone(), valid.clone()]),
            Err(ReplaySelectionError::MultipleFiles(2))
        );
        assert_eq!(
            ReplayRequest::validate(root.0.clone()),
            Err(ReplaySelectionError::UnsupportedFile(root.0.clone()))
        );
        assert_eq!(
            ReplayRequest::validate(root.0.join("capture.csv")),
            Err(ReplaySelectionError::UnsupportedFile(
                root.0.join("capture.csv")
            ))
        );
        assert_eq!(
            ReplayRequest::validate(root.0.join("missing.mcap")),
            Err(ReplaySelectionError::MissingFile(
                root.0.join("missing.mcap")
            ))
        );
        let directory = root.0.join("folder.mcap");
        fs::create_dir(&directory).expect("replay selection test operation");
        assert_eq!(
            ReplayRequest::validate(directory.clone()),
            Err(ReplaySelectionError::NotRegularFile(directory))
        );
        let invalid = root.0.join("not-mcap.mcap");
        fs::write(&invalid, b"not an MCAP").expect("replay selection test operation");
        assert_eq!(
            ReplayRequest::validate(invalid.clone()),
            Err(ReplaySelectionError::InvalidMcap(invalid))
        );
    }

    #[test]
    fn opening_a_complete_raw_evt3_recording_derives_a_replayable_mcap() {
        let root = TemporaryDirectory::new("raw-evt3");
        let raw = root.raw_evt3("trial.evt3", true);
        let sibling = root.0.join("trial.mcap");
        fs::write(&sibling, MCAP_MAGIC).expect("replay selection test operation");
        let PickerOutcome::Selected(request) = classify_prompt_selection(Some(vec![raw.clone()]))
        else {
            panic!("complete raw EVT3 was not admitted")
        };
        let derived = request.path().to_path_buf();
        assert_ne!(derived, sibling, "unrelated sibling MCAP was reused");
        assert!(derived.is_file());
        assert_eq!(request.source_kind(), ReplaySourceKind::RawEvt3);
        assert_eq!(request.evidence_path(), Some(raw.as_path()));
        assert_eq!(request.display_path(), raw.as_path());
        assert_ne!(request.path(), raw.as_path());
        assert_eq!(
            &fs::read(request.path()).expect("replay selection test operation")[..MCAP_MAGIC.len()],
            MCAP_MAGIC
        );
        assert!(raw.is_file());

        let PickerOutcome::Selected(again) = classify_prompt_selection(Some(vec![raw.clone()]))
        else {
            panic!("existing derived MCAP was not reused")
        };
        assert_eq!(again.path(), request.path());
        assert_eq!(again.evidence_path(), Some(raw.as_path()));

        let sidecar = prophesee_events::raw_evt3::checkpoint_sidecar_path(&derived);
        let marker = prophesee_events::raw_evt3::incomplete_marker_path(&derived);
        fs::write(&marker, b"incomplete").expect("replay selection test operation");
        assert!(ReplayRequest::from_derived(derived.clone(), raw.clone()).is_err());
        fs::remove_file(&marker).expect("replay selection test operation");
        if let Err(error) = fs::remove_file(&derived) {
            eprintln!("could not remove derived replay selection fixture: {error}");
        }
        if let Err(error) = fs::remove_file(sidecar) {
            eprintln!("could not remove replay selection checkpoint fixture: {error}");
        }
    }

    #[test]
    fn raw_evidence_relocation_preserves_the_replay_cache_path() {
        let root = TemporaryDirectory::new("relocate-evidence");
        let derived = root.mcap("cache.mcap");
        let evidence = root.0.join("trial.evt3");
        let renamed = root.0.join("renamed.evt3");
        let mut request = ReplayRequest::from_derived(derived.clone(), evidence)
            .expect("replay selection test operation");
        request
            .relocate_evidence(renamed.clone())
            .expect("replay selection test operation");
        assert_eq!(request.path(), derived);
        assert_eq!(request.display_path(), renamed);
        assert_eq!(request.evidence_path(), Some(renamed.as_path()));

        let normal = root.mcap("normal.mcap");
        let mut normal = ReplayRequest::validate(normal).expect("replay selection test operation");
        let normal_path = normal.display_path().to_path_buf();
        assert_eq!(
            normal.relocate_evidence(renamed.clone()),
            Err(ReplaySelectionError::NotRawEvidence(normal_path))
        );
    }

    #[test]
    fn opening_an_incomplete_raw_evt3_recording_is_rejected() {
        let root = TemporaryDirectory::new("raw-evt3-incomplete");
        let raw = root.raw_evt3("incomplete.evt3", false);
        let PickerOutcome::Rejected(ReplaySelectionError::RawEvt3Derivation { path, source }) =
            classify_prompt_selection(Some(vec![raw.clone()]))
        else {
            panic!("incomplete raw EVT3 was not rejected")
        };
        assert_eq!(path, raw);
        assert!(source.to_string().contains("incomplete"));
        assert!(!root.0.join("incomplete.mcap").exists());
    }
}
