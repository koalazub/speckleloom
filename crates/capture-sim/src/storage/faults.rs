use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::Digest;

use super::vfs::VfsPath;

pub const MAX_FAULT_RULES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VfsOperation {
    Inspect,
    CreateDir,
    CreateFile,
    OpenFile,
    Write,
    Flush,
    SyncFile,
    SyncDir,
    Truncate,
    Rename,
    HardLink,
    Symlink,
    RemoveFile,
    RemoveDir,
    Read,
    Close,
}

impl VfsOperation {
    pub const ALL: &'static [VfsOperation] = &[
        Self::Inspect,
        Self::CreateDir,
        Self::CreateFile,
        Self::OpenFile,
        Self::Write,
        Self::Flush,
        Self::SyncFile,
        Self::SyncDir,
        Self::Truncate,
        Self::Rename,
        Self::HardLink,
        Self::Symlink,
        Self::RemoveFile,
        Self::RemoveDir,
        Self::Read,
        Self::Close,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Inspect => "inspect",
            Self::CreateDir => "create_dir",
            Self::CreateFile => "create_file",
            Self::OpenFile => "open_file",
            Self::Write => "write",
            Self::Flush => "flush",
            Self::SyncFile => "sync_file",
            Self::SyncDir => "sync_dir",
            Self::Truncate => "truncate",
            Self::Rename => "rename",
            Self::HardLink => "hard_link",
            Self::Symlink => "symlink",
            Self::RemoveFile => "remove_file",
            Self::RemoveDir => "remove_dir",
            Self::Read => "read",
            Self::Close => "close",
        }
    }

    const fn code(self) -> u64 {
        match self {
            Self::Inspect => 1,
            Self::CreateDir => 2,
            Self::CreateFile => 3,
            Self::OpenFile => 4,
            Self::Write => 5,
            Self::Flush => 6,
            Self::SyncFile => 7,
            Self::SyncDir => 8,
            Self::Truncate => 9,
            Self::Rename => 10,
            Self::HardLink => 11,
            Self::Symlink => 12,
            Self::RemoveFile => 13,
            Self::RemoveDir => 14,
            Self::Read => 15,
            Self::Close => 16,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IoErrorClass {
    Uncategorized,
    AlreadyExists,
    NotFound,
    PermissionDenied,
    InvalidInput,
}

impl IoErrorClass {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Uncategorized => "uncategorized",
            Self::AlreadyExists => "already_exists",
            Self::NotFound => "not_found",
            Self::PermissionDenied => "permission_denied",
            Self::InvalidInput => "invalid_input",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FaultTrigger {
    Operation {
        operation: VfsOperation,
        path: Option<VfsPath>,
        occurrence: u32,
    },
    GlobalOrdinal {
        ordinal: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FaultOutcome {
    IoError { class: IoErrorClass },
    ShortWrite { accepted_bytes: u32 },
    CrashBefore,
    CrashAfter,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultRule {
    pub trigger: FaultTrigger,
    pub outcome: FaultOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FaultPlanError {
    TooManyRules { count: usize, limit: usize },
    ZeroOccurrence,
    ZeroOrdinal,
    DuplicateTrigger { trigger: FaultTrigger },
    ShortWriteRequiresWriteOperation,
}

impl fmt::Display for FaultPlanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyRules { count, limit } => {
                write!(formatter, "{count} fault rules exceed limit {limit}")
            }
            Self::ZeroOccurrence => write!(formatter, "fault occurrence must be nonzero"),
            Self::ZeroOrdinal => write!(formatter, "fault global ordinal must be nonzero"),
            Self::DuplicateTrigger { trigger } => {
                write!(formatter, "duplicate fault trigger {trigger:?}")
            }
            Self::ShortWriteRequiresWriteOperation => {
                write!(
                    formatter,
                    "short write faults require a write operation trigger"
                )
            }
        }
    }
}

impl std::error::Error for FaultPlanError {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FaultPlan {
    rules: Vec<FaultRule>,
}

impl FaultPlan {
    pub fn new(rules: Vec<FaultRule>) -> Result<Self, FaultPlanError> {
        if rules.len() > MAX_FAULT_RULES {
            return Err(FaultPlanError::TooManyRules {
                count: rules.len(),
                limit: MAX_FAULT_RULES,
            });
        }
        let mut triggers = Vec::with_capacity(rules.len());
        for rule in &rules {
            match &rule.trigger {
                FaultTrigger::Operation {
                    operation,
                    occurrence,
                    ..
                } => {
                    if *occurrence == 0 {
                        return Err(FaultPlanError::ZeroOccurrence);
                    }
                    if matches!(rule.outcome, FaultOutcome::ShortWrite { .. })
                        && *operation != VfsOperation::Write
                    {
                        return Err(FaultPlanError::ShortWriteRequiresWriteOperation);
                    }
                }
                FaultTrigger::GlobalOrdinal { ordinal } => {
                    if *ordinal == 0 {
                        return Err(FaultPlanError::ZeroOrdinal);
                    }
                    if matches!(rule.outcome, FaultOutcome::ShortWrite { .. }) {
                        return Err(FaultPlanError::ShortWriteRequiresWriteOperation);
                    }
                }
            }
            if triggers.contains(&rule.trigger) {
                return Err(FaultPlanError::DuplicateTrigger {
                    trigger: rule.trigger.clone(),
                });
            }
            triggers.push(rule.trigger.clone());
        }
        Ok(Self { rules })
    }

    pub fn empty() -> Self {
        Self { rules: Vec::new() }
    }

    pub fn rules(&self) -> &[FaultRule] {
        &self.rules
    }

    pub const fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rules.len()
    }
}

#[derive(Clone, Debug)]
struct FaultRuleState {
    rule: FaultRule,
    seen: u32,
    consumed: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct FaultRuntime {
    rules: Vec<FaultRuleState>,
}

impl FaultRuntime {
    pub(crate) fn new(plan: &FaultPlan) -> Self {
        Self {
            rules: plan
                .rules
                .iter()
                .cloned()
                .map(|rule| FaultRuleState {
                    rule,
                    seen: 0,
                    consumed: false,
                })
                .collect(),
        }
    }

    pub(crate) fn take(
        &mut self,
        operation: VfsOperation,
        path: &VfsPath,
        ordinal: u64,
    ) -> Option<FaultOutcome> {
        for state in &mut self.rules {
            if state.consumed {
                continue;
            }
            let trigger_match = match &state.rule.trigger {
                FaultTrigger::Operation {
                    operation: target_operation,
                    path: target_path,
                    occurrence,
                } => {
                    if *target_operation == operation
                        && target_path
                            .as_ref()
                            .is_none_or(|candidate| candidate == path)
                    {
                        Some(Some(*occurrence))
                    } else {
                        None
                    }
                }
                FaultTrigger::GlobalOrdinal {
                    ordinal: target_ordinal,
                } => {
                    if *target_ordinal == ordinal {
                        Some(None)
                    } else {
                        None
                    }
                }
            };
            let Some(occurrence) = trigger_match else {
                continue;
            };
            let hit = match occurrence {
                Some(occurrence) => {
                    state.seen = state.seen.saturating_add(1);
                    state.seen == occurrence
                }
                None => true,
            };
            if hit {
                state.consumed = true;
                return Some(state.rule.outcome);
            }
        }
        None
    }

    pub(crate) fn consumed_count(&self) -> u64 {
        self.rules.iter().filter(|state| state.consumed).count() as u64
    }

    pub(crate) fn update_state_hash<D: Digest>(&self, hasher: &mut D) {
        hasher.update((self.rules.len() as u64).to_le_bytes());
        for state in &self.rules {
            encode_trigger(&state.rule.trigger, hasher);
            encode_outcome(&state.rule.outcome, hasher);
            hasher.update(state.seen.to_le_bytes());
            hasher.update([u8::from(state.consumed)]);
        }
    }
}

fn encode_trigger<D: Digest>(trigger: &FaultTrigger, hasher: &mut D) {
    match trigger {
        FaultTrigger::Operation {
            operation,
            path,
            occurrence,
        } => {
            hasher.update([1_u8]);
            hasher.update(operation.code().to_le_bytes());
            match path {
                Some(path) => {
                    hasher.update([1_u8]);
                    let bytes = path.as_str().as_bytes();
                    hasher.update((bytes.len() as u64).to_le_bytes());
                    hasher.update(bytes);
                }
                None => hasher.update([0_u8]),
            }
            hasher.update(occurrence.to_le_bytes());
        }
        FaultTrigger::GlobalOrdinal { ordinal } => {
            hasher.update([2_u8]);
            hasher.update(ordinal.to_le_bytes());
        }
    }
}

fn encode_outcome<D: Digest>(outcome: &FaultOutcome, hasher: &mut D) {
    match outcome {
        FaultOutcome::IoError { class } => {
            hasher.update([1_u8]);
            hasher.update([match class {
                IoErrorClass::Uncategorized => 1,
                IoErrorClass::AlreadyExists => 2,
                IoErrorClass::NotFound => 3,
                IoErrorClass::PermissionDenied => 4,
                IoErrorClass::InvalidInput => 5,
            }]);
        }
        FaultOutcome::ShortWrite { accepted_bytes } => {
            hasher.update([2_u8]);
            hasher.update(accepted_bytes.to_le_bytes());
        }
        FaultOutcome::CrashBefore => hasher.update([3_u8]),
        FaultOutcome::CrashAfter => hasher.update([4_u8]),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FaultOutcome, FaultPlan, FaultPlanError, FaultRule, FaultTrigger, IoErrorClass,
        VfsOperation,
    };
    use crate::storage::vfs::VfsPath;

    fn path(input: &str) -> VfsPath {
        VfsPath::parse(input).unwrap()
    }

    #[test]
    fn fault_plan_rejects_duplicate_and_invalid_triggers() {
        let duplicate = FaultRule {
            trigger: FaultTrigger::Operation {
                operation: VfsOperation::Write,
                path: Some(path("recording.evt3")),
                occurrence: 1,
            },
            outcome: FaultOutcome::IoError {
                class: IoErrorClass::Uncategorized,
            },
        };
        assert_eq!(
            FaultPlan::new(vec![duplicate.clone(), duplicate]),
            Err(FaultPlanError::DuplicateTrigger {
                trigger: FaultTrigger::Operation {
                    operation: VfsOperation::Write,
                    path: Some(path("recording.evt3")),
                    occurrence: 1,
                },
            })
        );
        let zero_occurrence = FaultRule {
            trigger: FaultTrigger::Operation {
                operation: VfsOperation::RemoveFile,
                path: None,
                occurrence: 0,
            },
            outcome: FaultOutcome::CrashBefore,
        };
        assert_eq!(
            FaultPlan::new(vec![zero_occurrence]),
            Err(FaultPlanError::ZeroOccurrence)
        );
        let short_non_write = FaultRule {
            trigger: FaultTrigger::Operation {
                operation: VfsOperation::SyncFile,
                path: None,
                occurrence: 1,
            },
            outcome: FaultOutcome::ShortWrite { accepted_bytes: 1 },
        };
        assert_eq!(
            FaultPlan::new(vec![short_non_write]),
            Err(FaultPlanError::ShortWriteRequiresWriteOperation)
        );
    }

    #[test]
    fn runtime_matches_operation_path_occurrence_and_global_ordinal() {
        let plan = FaultPlan::new(vec![
            FaultRule {
                trigger: FaultTrigger::Operation {
                    operation: VfsOperation::Write,
                    path: Some(path("a")),
                    occurrence: 2,
                },
                outcome: FaultOutcome::ShortWrite { accepted_bytes: 3 },
            },
            FaultRule {
                trigger: FaultTrigger::GlobalOrdinal { ordinal: 4 },
                outcome: FaultOutcome::CrashBefore,
            },
        ])
        .unwrap();
        let mut runtime = super::FaultRuntime::new(&plan);
        assert_eq!(runtime.take(VfsOperation::Write, &path("a"), 1), None);
        assert_eq!(
            runtime.take(VfsOperation::Write, &path("a"), 2),
            Some(FaultOutcome::ShortWrite { accepted_bytes: 3 })
        );
        assert_eq!(runtime.take(VfsOperation::Write, &path("a"), 3), None);
        assert_eq!(
            runtime.take(VfsOperation::SyncFile, &path("a"), 4),
            Some(FaultOutcome::CrashBefore)
        );
        assert_eq!(runtime.consumed_count(), 2);
        assert_eq!(runtime.take(VfsOperation::SyncFile, &path("a"), 5), None);
    }
}
