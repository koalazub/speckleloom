use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use rune::TextEdit;
use thiserror::Error;

use super::commands::RecordingRenameTarget;

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum RenameFileNameError {
    #[error("Enter a recording file name.")]
    Empty,
    #[error("Use one file name without / or \\.")]
    Separator,
    #[error("Remove the unsupported character from the file name.")]
    Nul,
    #[error("Remove '..' from the file name.")]
    ParentTraversal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingFileName(String);

impl RecordingFileName {
    pub fn parse(input: &str) -> Result<Self, RenameFileNameError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(RenameFileNameError::Empty);
        }
        if trimmed.contains('\0') {
            return Err(RenameFileNameError::Nul);
        }
        if trimmed.contains("..") {
            return Err(RenameFileNameError::ParentTraversal);
        }
        if trimmed.contains('/') || trimmed.contains('\\') {
            return Err(RenameFileNameError::Separator);
        }
        let lower = trimmed.to_ascii_lowercase();
        let stem = if lower.ends_with(".mcap") {
            let stem_len = trimmed
                .len()
                .checked_sub(".mcap".len())
                .ok_or(RenameFileNameError::Empty)?;
            trimmed
                .get(..stem_len)
                .ok_or(RenameFileNameError::Separator)?
        } else {
            trimmed
        };
        let stem = stem.trim_end_matches(['.', ' ']);
        if stem.is_empty() {
            return Err(RenameFileNameError::Empty);
        }
        Ok(Self(format!("{stem}.mcap")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenameOutcome {
    Applied,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenameResult {
    Applied { destination: PathBuf },
    Rejected { message: String },
}

pub fn stem_byte_range(name: &str) -> Range<usize> {
    let lower = name.to_ascii_lowercase();
    let stem = if lower.ends_with(".mcap") {
        let stem_len = name.len().saturating_sub(".mcap".len());
        match name.get(..stem_len) {
            Some(stem) => stem,
            None => name,
        }
    } else {
        name
    };
    0..stem.trim_end_matches(['.', ' ']).len()
}

pub fn display_file_name(path: &Path) -> String {
    let mut display = path.to_path_buf();
    display.set_extension("mcap");
    display
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "recording.mcap".into())
}

pub fn normalize_mcap_destination(mut path: PathBuf) -> PathBuf {
    if !path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
    {
        path.set_extension("mcap");
    }
    path
}

pub fn resolve_rename_destination(
    current: &Path,
    typed: &str,
) -> Result<PathBuf, RenameFileNameError> {
    let name = RecordingFileName::parse(typed)?;
    let directory = current.parent().unwrap_or_else(|| Path::new("."));
    Ok(directory.join(name.as_str()))
}

pub fn resolve_pending_destination(
    output_dir: &Path,
    typed: &str,
) -> Result<PathBuf, RenameFileNameError> {
    let name = RecordingFileName::parse(typed)?;
    Ok(output_dir.join(name.as_str()))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InlineRecordingRename {
    pub target: Option<RecordingRenameTarget>,
    pub edit: TextEdit,
    pub original: String,
    pub error: Option<String>,
}

impl InlineRecordingRename {
    pub fn target(&self) -> Option<RecordingRenameTarget> {
        self.target
    }

    pub fn is_active(&self) -> bool {
        self.target.is_some()
    }

    pub fn is_editing(&self, target: RecordingRenameTarget) -> bool {
        self.target == Some(target)
    }

    pub fn begin(&mut self, target: RecordingRenameTarget, initial: &str) {
        self.target = Some(target);
        self.original = initial.to_owned();
        self.edit = TextEdit::new(initial);
        let range = stem_byte_range(initial);
        self.edit.set_selection(range.start, range.end);
        self.error = None;
    }

    pub fn clear_error(&mut self) {
        self.error = None;
    }

    pub fn set_error(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
    }

    pub fn cancel(&mut self) -> Option<RecordingRenameTarget> {
        self.error = None;
        self.target.take()
    }

    pub fn finish(&mut self) -> Option<RecordingRenameTarget> {
        self.error = None;
        self.target.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> Result<String, RenameFileNameError> {
        RecordingFileName::parse(text).map(RecordingFileName::into_string)
    }

    #[test]
    fn names_are_trimmed_and_receive_one_lowercase_mcap_extension() -> Result<(), String> {
        let cases = [
            ("trial", "trial.mcap"),
            ("trial.mcap", "trial.mcap"),
            ("trial.MCAP", "trial.mcap"),
            ("my.trial", "my.trial.mcap"),
            ("  trial.mcap  ", "trial.mcap"),
            ("trial.", "trial.mcap"),
        ];
        for (input, expected) in cases {
            let actual = match parsed(input) {
                Ok(actual) => actual,
                Err(error) => return Err(format!("{input:?} was rejected: {error}")),
            };
            if actual != expected {
                return Err(format!(
                    "{input:?} became {actual:?}, expected {expected:?}"
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn invalid_names_return_typed_errors() {
        assert_eq!(parsed(""), Err(RenameFileNameError::Empty));
        assert_eq!(parsed("   "), Err(RenameFileNameError::Empty));
        assert_eq!(parsed("."), Err(RenameFileNameError::Empty));
        assert_eq!(parsed(".mcap"), Err(RenameFileNameError::Empty));
        assert_eq!(parsed("nested/trial"), Err(RenameFileNameError::Separator));
        assert_eq!(parsed("nested\\trial"), Err(RenameFileNameError::Separator));
        assert_eq!(parsed("trial\0name"), Err(RenameFileNameError::Nul));
        assert_eq!(parsed(".."), Err(RenameFileNameError::ParentTraversal));
        assert_eq!(
            parsed("../trial"),
            Err(RenameFileNameError::ParentTraversal)
        );
        assert_eq!(
            parsed("trial..mcap"),
            Err(RenameFileNameError::ParentTraversal)
        );
    }

    #[test]
    fn stem_range_and_display_name_stop_before_the_extension() {
        assert_eq!(stem_byte_range("trial.mcap"), 0..5);
        assert_eq!(stem_byte_range("my.trial.mcap"), 0..8);
        assert_eq!(stem_byte_range("trial.MCAP"), 0..5);
        assert_eq!(stem_byte_range("trial"), 0..5);
        assert_eq!(
            display_file_name(Path::new("/records/trial.evt3")),
            "trial.mcap"
        );
        assert_eq!(
            display_file_name(Path::new("/records/archive")),
            "archive.mcap"
        );
    }

    #[test]
    fn destinations_keep_the_current_parent_and_output_folder() -> Result<(), String> {
        let current = Path::new("/captures/current.mcap");
        let renamed = match resolve_rename_destination(current, "next") {
            Ok(path) => path,
            Err(error) => return Err(format!("rename destination rejected: {error}")),
        };
        if renamed != PathBuf::from("/captures/next.mcap") {
            return Err(format!("unexpected rename destination {renamed:?}"));
        }
        let pending = match resolve_pending_destination(Path::new("/captures"), "trial.MCAP") {
            Ok(path) => path,
            Err(error) => return Err(format!("pending destination rejected: {error}")),
        };
        if pending != PathBuf::from("/captures/trial.mcap") {
            return Err(format!("unexpected pending destination {pending:?}"));
        }
        if !resolve_rename_destination(current, "bad/name").is_err() {
            return Err("separator must be rejected".into());
        }
        Ok(())
    }

    #[test]
    fn inline_state_opens_selects_stem_reports_errors_and_cancels() {
        let mut rename = InlineRecordingRename::default();
        assert!(!rename.is_active());
        rename.begin(RecordingRenameTarget::NextRecording, "trial.mcap");
        assert!(rename.is_active());
        assert!(rename.is_editing(RecordingRenameTarget::NextRecording));
        assert!(!rename.is_editing(RecordingRenameTarget::LoadedRecording));
        assert_eq!(rename.edit.text, "trial.mcap");
        assert_eq!(rename.edit.anchor, 0);
        assert_eq!(rename.edit.focus, 5);
        rename.set_error("taken");
        assert_eq!(rename.error.as_deref(), Some("taken"));
        rename.clear_error();
        assert!(rename.error.is_none());
        assert_eq!(rename.cancel(), Some(RecordingRenameTarget::NextRecording));
        assert!(!rename.is_active());
        rename.begin(RecordingRenameTarget::LoadedRecording, "clip.mcap");
        rename.set_error("bad");
        assert_eq!(
            rename.finish(),
            Some(RecordingRenameTarget::LoadedRecording)
        );
        assert!(rename.error.is_none());
        assert!(!rename.is_active());
    }
}
