use std::{
    ops::Range,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RecordingFileNameError {
    Empty,
    Separator,
    Nul,
    ParentTraversal,
    Collision(PathBuf),
}

impl RecordingFileNameError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Empty => "Enter a recording file name.".into(),
            Self::Separator => "Use one file name without / or \\.".into(),
            Self::Nul => "Remove the unsupported character from the file name.".into(),
            Self::ParentTraversal => "Remove '..' from the file name.".into(),
            Self::Collision(path) => format!(
                "A file already exists at {}. Choose another name.",
                path.display()
            ),
        }
    }
}

impl std::fmt::Display for RecordingFileNameError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for RecordingFileNameError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordingFileName(String);

impl RecordingFileName {
    pub(crate) fn parse(input: &str) -> Result<Self, RecordingFileNameError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(RecordingFileNameError::Empty);
        }
        if trimmed.contains('\0') {
            return Err(RecordingFileNameError::Nul);
        }
        if trimmed.contains("..") {
            return Err(RecordingFileNameError::ParentTraversal);
        }
        if trimmed.contains('/') || trimmed.contains('\\') {
            return Err(RecordingFileNameError::Separator);
        }
        let lower = trimmed.to_ascii_lowercase();
        let stem = if lower.ends_with(".mcap") {
            let stem_len = trimmed
                .len()
                .checked_sub(".mcap".len())
                .ok_or(RecordingFileNameError::Empty)?;
            trimmed
                .get(..stem_len)
                .ok_or(RecordingFileNameError::Separator)?
        } else {
            trimmed
        };
        let stem = stem.trim_end_matches(['.', ' ']);
        if stem.is_empty() {
            return Err(RecordingFileNameError::Empty);
        }
        Ok(Self(format!("{stem}.mcap")))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

pub(crate) fn stem_byte_range(name: &str) -> Range<usize> {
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

pub(crate) fn display_file_name(path: &Path) -> String {
    let mut display = path.to_path_buf();
    display.set_extension("mcap");
    display
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "recording.mcap".into())
}

pub(crate) fn same_file(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

pub(crate) fn resolve_rename_destination(
    current: &Path,
    typed: &str,
) -> Result<PathBuf, RecordingFileNameError> {
    let name = RecordingFileName::parse(typed)?;
    let directory = current.parent().unwrap_or_else(|| Path::new("."));
    let destination = directory.join(name.as_str());
    let current_is_raw = current
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("evt3"));
    if current_is_raw {
        let destination_raw = destination.with_extension("evt3");
        if !same_file(&destination_raw, current) && destination_raw.exists() {
            return Err(RecordingFileNameError::Collision(destination_raw));
        }
    } else if !same_file(&destination, current) && destination.exists() {
        return Err(RecordingFileNameError::Collision(destination));
    }
    Ok(destination)
}

pub(crate) fn resolve_pending_destination(
    output_dir: &Path,
    typed: &str,
    pending: Option<&Path>,
) -> Result<PathBuf, RecordingFileNameError> {
    let name = RecordingFileName::parse(typed)?;
    let destination = output_dir.join(name.as_str());
    let already_pending = pending.is_some_and(|pending| same_file(pending, &destination));
    if !already_pending && destination.exists() {
        return Err(RecordingFileNameError::Collision(destination));
    }
    Ok(destination)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InlineNameTarget {
    LoadedRecording,
    NextRecording,
}

impl InlineNameTarget {
    pub(crate) fn input_label(self) -> &'static str {
        match self {
            Self::LoadedRecording => "Loaded recording file name",
            Self::NextRecording => "Next recording file name",
        }
    }

    pub(crate) fn cancel_hint(self) -> &'static str {
        match self {
            Self::LoadedRecording => "Enter renames the recording · Escape keeps the current name",
            Self::NextRecording => {
                "Enter sets the next recording name · Escape keeps the suggestion"
            }
        }
    }
}

enum InlineNameValidation {
    Clear,
    Reported(String),
}

impl InlineNameValidation {
    fn message(&self) -> Option<&str> {
        match self {
            Self::Clear => None,
            Self::Reported(message) => Some(message),
        }
    }
}

pub(crate) struct InlineNameEditor<T> {
    target: InlineNameTarget,
    payload: T,
    validation: InlineNameValidation,
}

impl<T> InlineNameEditor<T> {
    pub(crate) fn target(&self) -> InlineNameTarget {
        self.target
    }

    pub(crate) fn payload(&self) -> &T {
        &self.payload
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.validation.message()
    }
}

#[derive(Default)]
pub(crate) enum InlineNameEditState<T> {
    #[default]
    Idle,
    Editing(InlineNameEditor<T>),
}

impl<T> InlineNameEditState<T> {
    pub(crate) fn begin(target: InlineNameTarget, payload: T) -> Self {
        Self::Editing(InlineNameEditor {
            target,
            payload,
            validation: InlineNameValidation::Clear,
        })
    }

    fn editor(&self) -> Option<&InlineNameEditor<T>> {
        match self {
            Self::Idle => None,
            Self::Editing(editor) => Some(editor),
        }
    }

    pub(crate) fn target(&self) -> Option<InlineNameTarget> {
        self.editor().map(InlineNameEditor::target)
    }

    pub(crate) fn payload(&self) -> Option<&T> {
        self.editor().map(InlineNameEditor::payload)
    }

    pub(crate) fn is_editing(&self, target: InlineNameTarget) -> bool {
        self.target() == Some(target)
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.editor().and_then(InlineNameEditor::error)
    }

    pub(crate) fn set_error(&mut self, message: impl Into<String>) -> bool {
        match self {
            Self::Idle => false,
            Self::Editing(editor) => {
                editor.validation = InlineNameValidation::Reported(message.into());
                true
            }
        }
    }

    pub(crate) fn clear_error(&mut self) {
        if let Self::Editing(editor) = self {
            editor.validation = InlineNameValidation::Clear;
        }
    }

    pub(crate) fn finish(&mut self) -> Option<(InlineNameTarget, T)> {
        match std::mem::take(self) {
            Self::Idle => None,
            Self::Editing(editor) => Some((editor.target, editor.payload)),
        }
    }

    pub(crate) fn cancel(&mut self) -> Option<InlineNameTarget> {
        self.finish().map(|(target, _)| target)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        InlineNameEditState, InlineNameTarget, RecordingFileName, RecordingFileNameError,
        display_file_name, resolve_pending_destination, resolve_rename_destination,
        stem_byte_range,
    };
    use std::fs;
    use std::path::{Path, PathBuf};

    fn name(text: &str) -> String {
        RecordingFileName::parse(text)
            .expect("valid recording name")
            .as_str()
            .to_owned()
    }

    #[test]
    fn names_are_trimmed_and_receive_one_lowercase_mcap_extension() {
        assert_eq!(name("trial"), "trial.mcap");
        assert_eq!(name("trial.mcap"), "trial.mcap");
        assert_eq!(name("trial.MCAP"), "trial.mcap");
        assert_eq!(name("my.trial"), "my.trial.mcap");
        assert_eq!(name("  trial.mcap  "), "trial.mcap");
        assert_eq!(name("trial."), "trial.mcap");
    }

    #[test]
    fn empty_relative_and_separator_names_are_rejected() {
        for (typed, expected) in [
            ("", RecordingFileNameError::Empty),
            ("   ", RecordingFileNameError::Empty),
            (".", RecordingFileNameError::Empty),
            (".mcap", RecordingFileNameError::Empty),
            ("nested/trial", RecordingFileNameError::Separator),
            ("nested\\trial", RecordingFileNameError::Separator),
            ("trial\0name", RecordingFileNameError::Nul),
            ("..", RecordingFileNameError::ParentTraversal),
            ("../trial", RecordingFileNameError::ParentTraversal),
            ("trial..mcap", RecordingFileNameError::ParentTraversal),
        ] {
            assert_eq!(
                RecordingFileName::parse(typed),
                Err(expected),
                "input {typed:?}"
            );
        }
    }

    #[test]
    fn stem_selection_stops_before_the_extension() {
        assert_eq!(stem_byte_range("trial.mcap"), 0..5);
        assert_eq!(stem_byte_range("my.trial.mcap"), 0..8);
        assert_eq!(stem_byte_range("trial.MCAP"), 0..5);
        assert_eq!(stem_byte_range("trial"), 0..5);
    }

    #[test]
    fn display_name_always_uses_the_mcap_extension() {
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
    fn rename_and_pending_destinations_reject_existing_files() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let current = directory.path().join("current.mcap");
        fs::write(&current, b"current").expect("current file");
        let taken = directory.path().join("taken.mcap");
        fs::write(&taken, b"taken").expect("taken file");

        assert_eq!(
            resolve_rename_destination(&current, "taken"),
            Err(RecordingFileNameError::Collision(taken.clone()))
        );
        assert_eq!(
            resolve_rename_destination(&current, "current"),
            Ok(current.clone())
        );
        assert_eq!(
            resolve_rename_destination(&current, "next"),
            Ok(directory.path().join("next.mcap"))
        );
        assert_eq!(
            resolve_pending_destination(directory.path(), "taken", None),
            Err(RecordingFileNameError::Collision(taken.clone()))
        );
        assert_eq!(
            resolve_pending_destination(directory.path(), "taken", Some(&taken)),
            Ok(taken.clone())
        );

        let raw = directory.path().join("current.evt3");
        fs::write(&raw, b"raw").expect("raw file");
        let raw_taken = directory.path().join("taken.evt3");
        fs::write(&raw_taken, b"raw taken").expect("raw taken file");
        assert_eq!(
            resolve_rename_destination(&raw, "taken"),
            Err(RecordingFileNameError::Collision(raw_taken))
        );
        assert_eq!(
            resolve_rename_destination(&raw, "current"),
            Ok(directory.path().join("current.mcap"))
        );
    }

    #[test]
    fn inline_state_opens_rejects_finishes_and_cancels() {
        let mut state: InlineNameEditState<&'static str> = InlineNameEditState::Idle;
        assert_eq!(state.target(), None);
        assert_eq!(state.cancel(), None);

        state = InlineNameEditState::begin(InlineNameTarget::LoadedRecording, "session");
        assert_eq!(state.target(), Some(InlineNameTarget::LoadedRecording));
        assert!(state.is_editing(InlineNameTarget::LoadedRecording));
        assert!(!state.is_editing(InlineNameTarget::NextRecording));
        assert_eq!(state.payload(), Some(&"session"));
        assert!(state.set_error("taken"));
        assert_eq!(state.error(), Some("taken"));
        state.clear_error();
        assert_eq!(state.error(), None);
        assert_eq!(
            state.finish(),
            Some((InlineNameTarget::LoadedRecording, "session"))
        );
        assert_eq!(state.target(), None);

        state = InlineNameEditState::begin(InlineNameTarget::NextRecording, "next");
        assert_eq!(state.cancel(), Some(InlineNameTarget::NextRecording));
        assert_eq!(state.target(), None);
        assert!(!state.set_error("idle"));
    }

    #[test]
    fn collision_messages_name_the_existing_file() {
        let path = PathBuf::from("/records/taken.mcap");
        let message = RecordingFileNameError::Collision(path).message();
        assert!(message.contains("/records/taken.mcap"));
        assert!(RecordingFileNameError::Empty.message().contains("Enter"));
        assert!(RecordingFileNameError::Separator.message().contains('/'));
    }
}
