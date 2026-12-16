pub const PREFIX: &str = "PCAP_EVENT_PROGRESS";
pub const ENVIRONMENT: &str = "PROPHESEE_EVENTS_PROGRESS";
pub const SOURCE_VIEWER_PREFIX: &str = "PCAP_EVENT_SOURCE_VIEWER\t";
pub const VIEWER_READY_PREFIX: &str = "PCAP_EVENT_VIEWER_READY\t";
pub const LIVE_DATA_LINE: &str = "PCAP_EVENT_LIVE_DATA";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressStage {
    Validate,
    Export,
    Analyze,
    Spatial,
    Finalize,
}

impl ProgressStage {
    pub const ALL: [Self; 5] = [
        Self::Validate,
        Self::Export,
        Self::Analyze,
        Self::Spatial,
        Self::Finalize,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Validate => "validate",
            Self::Export => "export",
            Self::Analyze => "analyze",
            Self::Spatial => "spatial",
            Self::Finalize => "finalize",
        }
    }

    pub fn parse(token: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|stage| stage.as_str() == token)
    }
}

pub fn progress_line(stage: ProgressStage, completed_bytes: u64, total_bytes: u64) -> String {
    format!(
        "{PREFIX}\t{}\t{completed_bytes}\t{total_bytes}",
        stage.as_str()
    )
}

pub fn parse_progress_line(line: &str) -> Option<(ProgressStage, u64, u64)> {
    let mut fields = line.split('\t');
    if fields.next()? != PREFIX {
        return None;
    }
    let stage = ProgressStage::parse(fields.next()?)?;
    let completed_bytes = fields.next()?.parse().ok()?;
    let total_bytes = fields.next()?.parse().ok()?;
    if fields.next().is_some() {
        return None;
    }
    Some((stage, completed_bytes, total_bytes))
}

#[cfg(test)]
mod tests {
    use super::{ProgressStage, parse_progress_line, progress_line};

    #[test]
    fn child_progress_stage_vocabulary_round_trips_through_the_wire_line() {
        for stage in ProgressStage::ALL {
            let line = progress_line(stage, 42, 100);
            assert_eq!(
                line,
                format!("PCAP_EVENT_PROGRESS\t{}\t42\t100", stage.as_str())
            );
            assert_eq!(parse_progress_line(&line), Some((stage, 42, 100)));
            assert_eq!(ProgressStage::parse(stage.as_str()), Some(stage));
        }
    }

    #[test]
    fn child_progress_rejects_unknown_truncated_and_overlong_lines() {
        assert_eq!(
            parse_progress_line("PCAP_EVENT_PROGRESS\tunknown\t1\t2"),
            None
        );
        assert_eq!(parse_progress_line("PCAP_EVENT_PROGRESS\tanalyze\t1"), None);
        assert_eq!(
            parse_progress_line("PCAP_EVENT_PROGRESS\tanalyze\t1\t2\t3"),
            None
        );
        assert_eq!(
            parse_progress_line("PCAP_EVENT_PROGRESS\tanalyze\tx\t2"),
            None
        );
        assert_eq!(
            parse_progress_line("PCAP_EVENT_PROGRESS\tANALYZE\t1\t2"),
            None
        );
    }
}
