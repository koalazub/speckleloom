pub(crate) fn raw_evidence_path(recording_path: &str) -> String {
    std::path::Path::new(recording_path)
        .with_extension("evt3")
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn recording_destination_matches(
    diagnostic_path: Option<&str>,
    requested: &str,
) -> bool {
    let Some(diagnostic_path) = diagnostic_path else {
        return false;
    };
    diagnostic_path == requested || diagnostic_path == raw_evidence_path(requested)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_evidence_and_recorded_destination_matching() {
        assert_eq!(
            raw_evidence_path("/scratch/trial.mcap"),
            "/scratch/trial.evt3"
        );
        assert!(recording_destination_matches(
            Some("/scratch/trial.mcap"),
            "/scratch/trial.mcap"
        ));
        assert!(recording_destination_matches(
            Some("/scratch/trial.evt3"),
            "/scratch/trial.mcap"
        ));
        assert!(!recording_destination_matches(
            Some("/scratch/other.mcap"),
            "/scratch/trial.mcap"
        ));
        assert!(!recording_destination_matches(None, "/scratch/trial.mcap"));
    }
}
