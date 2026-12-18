use std::path::PathBuf;

use rune::{FileDialogError, FileDialogOptions, FileDialogResult, Tx};

use crate::rune_app::state::AppState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogPurpose {
    OpenRecording,
    InspectProvenance,
    SaveRecording,
    ChooseOutputFolder,
}

impl DialogPurpose {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenRecording => "Open Recording",
            Self::InspectProvenance => "Inspect Recording File",
            Self::SaveRecording => "Save Recording",
            Self::ChooseOutputFolder => "Choose Recordings Folder",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogError {
    FileDialog(FileDialogError),
}

impl std::fmt::Display for DialogError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FileDialog(error) => write!(formatter, "file dialog failed: {error}"),
        }
    }
}

impl std::error::Error for DialogError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::FileDialog(error) => Some(error),
        }
    }
}

impl From<FileDialogError> for DialogError {
    fn from(error: FileDialogError) -> Self {
        Self::FileDialog(error)
    }
}

pub fn default_directory() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub fn recording_open_options(directory: Option<PathBuf>) -> FileDialogOptions {
    FileDialogOptions {
        title: DialogPurpose::OpenRecording.label().to_owned(),
        directory,
        allow_directories: false,
        ..FileDialogOptions::default()
    }
    .filter("MCAP Recording", &["mcap"])
    .filter("Raw EVT3 Evidence", &["evt3"])
}

pub fn provenance_open_options(directory: Option<PathBuf>) -> FileDialogOptions {
    FileDialogOptions {
        title: DialogPurpose::InspectProvenance.label().to_owned(),
        directory,
        confirm_label: Some("Inspect".to_owned()),
        ..FileDialogOptions::default()
    }
    .filter("MCAP Recording", &["mcap"])
}

pub fn save_recording_options(
    directory: Option<PathBuf>,
    suggested_name: Option<String>,
) -> FileDialogOptions {
    FileDialogOptions {
        title: DialogPurpose::SaveRecording.label().to_owned(),
        directory,
        file_name: suggested_name,
        confirm_label: Some("Save".to_owned()),
        name_field_label: Some("Save As:".to_owned()),
        ..FileDialogOptions::default()
    }
    .filter("MCAP Recording", &["mcap"])
}

pub fn folder_choice_options(title: &str, directory: Option<PathBuf>) -> FileDialogOptions {
    FileDialogOptions {
        title: title.to_owned(),
        directory,
        confirm_label: Some("Choose".to_owned()),
        ..FileDialogOptions::default()
    }
}

fn route_dialog_result(state: &mut AppState, purpose: DialogPurpose, path: PathBuf) {
    if let Err(error) = state.windows.route_dialog_selection(purpose, path) {
        state.windows.note_command_overflow(error);
    }
}

pub fn open_recording_dialog(_state: &mut AppState, tx: &mut Tx) {
    let options = recording_open_options(default_directory());
    tx.open_file(
        options,
        |state: &mut AppState, result: FileDialogResult, _tx: &mut Tx| match result {
            Ok(Some(path)) => route_dialog_result(state, DialogPurpose::OpenRecording, path),
            Ok(None) => state
                .windows
                .note_dialog_cancelled(DialogPurpose::OpenRecording),
            Err(error) => state.windows.note_dialog_failed(
                DialogPurpose::OpenRecording,
                DialogError::FileDialog(error),
            ),
        },
    );
}

pub fn inspect_provenance_dialog(_state: &mut AppState, tx: &mut Tx) {
    let options = provenance_open_options(default_directory());
    tx.open_file(
        options,
        |state: &mut AppState, result: FileDialogResult, _tx: &mut Tx| match result {
            Ok(Some(path)) => route_dialog_result(state, DialogPurpose::InspectProvenance, path),
            Ok(None) => state
                .windows
                .note_dialog_cancelled(DialogPurpose::InspectProvenance),
            Err(error) => state.windows.note_dialog_failed(
                DialogPurpose::InspectProvenance,
                DialogError::FileDialog(error),
            ),
        },
    );
}

pub fn save_recording_dialog(
    _state: &mut AppState,
    tx: &mut Tx,
    suggested_name: Option<String>,
) {
    let options = save_recording_options(default_directory(), suggested_name);
    tx.save_file(
        options,
        |state: &mut AppState, result: FileDialogResult, _tx: &mut Tx| match result {
            Ok(Some(path)) => route_dialog_result(state, DialogPurpose::SaveRecording, path),
            Ok(None) => state
                .windows
                .note_dialog_cancelled(DialogPurpose::SaveRecording),
            Err(error) => state.windows.note_dialog_failed(
                DialogPurpose::SaveRecording,
                DialogError::FileDialog(error),
            ),
        },
    );
}

pub fn choose_output_folder_dialog(_state: &mut AppState, tx: &mut Tx) {
    let options = folder_choice_options(
        DialogPurpose::ChooseOutputFolder.label(),
        default_directory(),
    );
    tx.open_folder(
        options,
        |state: &mut AppState, result: FileDialogResult, _tx: &mut Tx| match result {
            Ok(Some(path)) => route_dialog_result(state, DialogPurpose::ChooseOutputFolder, path),
            Ok(None) => state
                .windows
                .note_dialog_cancelled(DialogPurpose::ChooseOutputFolder),
            Err(error) => state.windows.note_dialog_failed(
                DialogPurpose::ChooseOutputFolder,
                DialogError::FileDialog(error),
            ),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::{
        DialogError, DialogPurpose, folder_choice_options, provenance_open_options,
        recording_open_options, save_recording_options,
    };
    use rune::FileDialogError;
    use std::path::PathBuf;

    #[test]
    fn recording_open_options_filter_mcap_and_evt3() -> Result<(), Box<dyn std::error::Error>> {
        let options = recording_open_options(Some(PathBuf::from("/tmp")));
        assert_eq!(options.title, "Open Recording");
        assert_eq!(options.directory, Some(PathBuf::from("/tmp")));
        assert!(!options.allow_directories);
        assert!(options.add_to_recent);
        assert_eq!(options.filters.len(), 2);
        let first = options.filters.first().ok_or("missing mcap filter")?;
        assert_eq!(first.0, "MCAP Recording");
        assert_eq!(first.1, vec!["mcap".to_owned()]);
        let second = options.filters.get(1).ok_or("missing evt3 filter")?;
        assert_eq!(second.0, "Raw EVT3 Evidence");
        assert_eq!(second.1, vec!["evt3".to_owned()]);
        Ok(())
    }

    #[test]
    fn provenance_and_save_options_keep_expected_titles_and_filters()
    -> Result<(), Box<dyn std::error::Error>> {
        let provenance = provenance_open_options(None);
        assert_eq!(provenance.title, "Inspect Recording File");
        assert_eq!(provenance.confirm_label.as_deref(), Some("Inspect"));
        assert_eq!(provenance.filters.len(), 1);
        let filter = provenance.filters.first().ok_or("missing provenance filter")?;
        assert_eq!(filter.1, vec!["mcap".to_owned()]);

        let save = save_recording_options(
            Some(PathBuf::from("/tmp")),
            Some("trial.mcap".to_owned()),
        );
        assert_eq!(save.title, "Save Recording");
        assert_eq!(save.file_name.as_deref(), Some("trial.mcap"));
        assert_eq!(save.name_field_label.as_deref(), Some("Save As:"));
        assert_eq!(save.confirm_label.as_deref(), Some("Save"));
        assert_eq!(save.filters.len(), 1);
        Ok(())
    }

    #[test]
    fn folder_options_carry_title_directory_and_confirm_label() {
        let options = folder_choice_options("Choose Recordings Folder", Some(PathBuf::from("/data")));
        assert_eq!(options.title, "Choose Recordings Folder");
        assert_eq!(options.directory, Some(PathBuf::from("/data")));
        assert_eq!(options.confirm_label.as_deref(), Some("Choose"));
        assert_eq!(options.filters.len(), 0);
    }

    #[test]
    fn dialog_error_preserves_source_and_display() {
        let source = FileDialogError("dialog unavailable".to_owned());
        let error = DialogError::FileDialog(source.clone());
        assert!(error.to_string().contains("dialog unavailable"));
        let chained = std::error::Error::source(&error);
        assert!(chained.is_some());
        assert_eq!(DialogError::from(source), error);
        assert_eq!(DialogPurpose::OpenRecording.label(), "Open Recording");
    }
}
