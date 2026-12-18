use crate::capture_protocol::Source;
use crate::process_supervisor::{Phase, Snapshot};
use crate::ui_design::ShellActions;
use gpui::{KeyBinding, Menu, MenuItem, OsAction, SystemMenuType, actions};

mod state;

use state::{MenuCommand, MenuItemModel, MenuModel, MenuState as MenuStateModel};
pub(crate) use state::{
    MenuViewState, PreviewToggle, PreviewVisibility, RerunAvailability, WindowMode,
};

actions!(
    app_menu,
    [
        About,
        OpenSettings,
        OpenRecording,
        OpenRecordingContext,
        InspectRecordingProvenance,
        OpenRerun,
        OpenOutputFolder,
        CloseWindow,
        CopyDiagnostics,
        ToggleCommandPalette,
        ToggleEventView,
        TogglePreview,
        FitPreview,
        ZoomInPreview,
        ZoomOutPreview,
        ToggleFullScreen,
        MinimizeWindow,
        ZoomWindow,
        BringAllToFront,
        EditUndo,
        EditRedo,
        EditCut,
        EditCopy,
        EditPaste,
        EditSelectAll,
        QuitApp,
        HideApp,
        HideOthers,
        ShowAll,
    ]
);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MenuState {
    model: MenuStateModel,
}

impl MenuState {
    pub(crate) fn new(snapshot: &Snapshot, shell: ShellActions, view: MenuViewState) -> Self {
        let rerun = if matches!(snapshot.phase, Phase::Running)
            && snapshot.source == Some(Source::Camera)
            && view.rerun == RerunAvailability::Available
        {
            RerunAvailability::Available
        } else {
            RerunAvailability::Unavailable
        };
        Self {
            model: MenuStateModel::from_capabilities(
                shell.open_recording.is_enabled(),
                shell.focus.is_visible(),
                rerun,
                view.preview_visibility,
                view.preview_toggle,
                view.window_mode,
            ),
        }
    }
}

fn render_item(item: &MenuItemModel) -> MenuItem {
    match item {
        MenuItemModel::Separator => MenuItem::separator(),
        MenuItemModel::ServicesSubmenu => {
            MenuItem::os_submenu("Services", SystemMenuType::Services)
        }
        MenuItemModel::Action {
            label,
            command,
            enabled,
            checked,
        } => {
            let rendered = match command {
                MenuCommand::About => MenuItem::action(*label, About),
                MenuCommand::OpenSettings => MenuItem::action(*label, OpenSettings),
                MenuCommand::HideApp => MenuItem::action(*label, HideApp),
                MenuCommand::HideOthers => MenuItem::action(*label, HideOthers),
                MenuCommand::ShowAll => MenuItem::action(*label, ShowAll),
                MenuCommand::QuitApp => MenuItem::action(*label, QuitApp),
                MenuCommand::OpenRecording => MenuItem::action(*label, OpenRecording),
                MenuCommand::OpenRerun => MenuItem::action(*label, OpenRerun),
                MenuCommand::OpenOutputFolder => MenuItem::action(*label, OpenOutputFolder),
                MenuCommand::OpenRecordingContext => MenuItem::action(*label, OpenRecordingContext),
                MenuCommand::InspectRecordingProvenance => {
                    MenuItem::action(*label, InspectRecordingProvenance)
                }
                MenuCommand::CloseWindow => MenuItem::action(*label, CloseWindow),
                MenuCommand::EditUndo => MenuItem::os_action(*label, EditUndo, OsAction::Undo),
                MenuCommand::EditRedo => MenuItem::os_action(*label, EditRedo, OsAction::Redo),
                MenuCommand::EditCut => MenuItem::os_action(*label, EditCut, OsAction::Cut),
                MenuCommand::EditCopy => MenuItem::os_action(*label, EditCopy, OsAction::Copy),
                MenuCommand::EditPaste => MenuItem::os_action(*label, EditPaste, OsAction::Paste),
                MenuCommand::EditSelectAll => {
                    MenuItem::os_action(*label, EditSelectAll, OsAction::SelectAll)
                }
                MenuCommand::CopyDiagnostics => MenuItem::action(*label, CopyDiagnostics),
                MenuCommand::ToggleCommandPalette => MenuItem::action(*label, ToggleCommandPalette),
                MenuCommand::ToggleEventView => MenuItem::action(*label, ToggleEventView),
                MenuCommand::TogglePreview => MenuItem::action(*label, TogglePreview),
                MenuCommand::FitPreview => MenuItem::action(*label, FitPreview),
                MenuCommand::ZoomInPreview => MenuItem::action(*label, ZoomInPreview),
                MenuCommand::ZoomOutPreview => MenuItem::action(*label, ZoomOutPreview),
                MenuCommand::ToggleFullScreen => MenuItem::action(*label, ToggleFullScreen),
                MenuCommand::MinimizeWindow => MenuItem::action(*label, MinimizeWindow),
                MenuCommand::ZoomWindow => MenuItem::action(*label, ZoomWindow),
                MenuCommand::BringAllToFront => MenuItem::action(*label, BringAllToFront),
            };
            let rendered = if *enabled {
                rendered
            } else {
                rendered.disabled(true)
            };
            if *checked {
                rendered.checked(true)
            } else {
                rendered
            }
        }
    }
}

fn render_menu(model: &MenuModel) -> Menu {
    Menu::new(model.title).items(model.items.iter().map(render_item))
}

pub(crate) fn menus(state: &MenuState) -> Vec<Menu> {
    state::menus(&state.model).iter().map(render_menu).collect()
}

pub(crate) fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-k", ToggleCommandPalette, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-o", OpenRecording, None),
        KeyBinding::new("cmd-shift-c", OpenRecordingContext, None),
        KeyBinding::new("cmd-shift-i", InspectRecordingProvenance, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-0", FitPreview, None),
        KeyBinding::new("cmd-+", ZoomInPreview, None),
        KeyBinding::new("cmd--", ZoomOutPreview, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
        KeyBinding::new("cmd-m", MinimizeWindow, None),
        KeyBinding::new("cmd-q", QuitApp, None),
        KeyBinding::new("cmd-h", HideApp, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
        KeyBinding::new("cmd-z", EditUndo, Some("Editor")),
        KeyBinding::new("shift-cmd-z", EditRedo, Some("Editor")),
        KeyBinding::new("cmd-x", EditCut, Some("Editor")),
        KeyBinding::new("cmd-c", EditCopy, Some("Editor")),
        KeyBinding::new("cmd-v", EditPaste, Some("Editor")),
        KeyBinding::new("cmd-a", EditSelectAll, Some("Editor")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_design::{ReplayStage, ShellContext};
    use gpui::{Action, KeyContext, Keymap, Keystroke, OperatingSystem};
    use std::collections::HashSet;

    fn menu_state(
        source: Source,
        phase: Phase,
        has_image: bool,
        closing: bool,
        replay_loaded: bool,
        replay_looping: bool,
        view: MenuViewState,
    ) -> MenuState {
        let context = if source == Source::Replay {
            ShellContext::Replay {
                stage: ReplayStage::from_phase(&phase),
                loaded: replay_loaded,
                looping: replay_looping,
                closing,
                has_image,
            }
        } else {
            ShellContext::Live {
                source,
                phase: phase.clone(),
                has_image,
                closing,
                recording_active: false,
            }
        };
        let shell = ShellActions::from_context(&context);
        let snapshot = Snapshot {
            phase,
            source: Some(source),
            ..Snapshot::default()
        };
        MenuState::new(&snapshot, shell, view)
    }

    fn menu<'a>(menus: &'a [Menu], name: &str) -> Result<&'a Menu, String> {
        menus
            .iter()
            .find(|menu| menu.name == name)
            .ok_or_else(|| format!("missing menu {name}"))
    }

    fn item<'a>(menu: &'a Menu, action: &dyn Action) -> Result<&'a MenuItem, String> {
        menu.items
            .iter()
            .find(|item| {
                matches!(item, MenuItem::Action { action: candidate, .. } if candidate.name() == action.name())
            })
            .ok_or_else(|| format!("missing menu item {}", action.name()))
    }

    fn disabled(menu: &Menu, action: &dyn Action) -> Result<bool, String> {
        item(menu, action).map(MenuItem::is_disabled)
    }

    fn checked(menu: &Menu, action: &dyn Action) -> Result<bool, String> {
        item(menu, action).map(MenuItem::is_checked)
    }

    fn os_action(menu: &Menu, action: &dyn Action) -> Result<Option<OsAction>, String> {
        match item(menu, action)? {
            MenuItem::Action {
                os_action: binding, ..
            } => Ok(*binding),
            _ => Err(format!("{} is not an action menu item", action.name())),
        }
    }

    fn label<'a>(menu: &'a Menu, action: &dyn Action) -> Result<&'a str, String> {
        match item(menu, action)? {
            MenuItem::Action { name, .. } => Ok(name.as_ref()),
            _ => Err(format!("{} is not an action menu item", action.name())),
        }
    }

    fn action_names(menu: &Menu) -> Vec<&'static str> {
        menu.items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action { action, .. } => Some(action.name()),
                _ => None,
            })
            .collect()
    }

    fn assert_binding<A: Action>(
        keymap: &Keymap,
        action: A,
        expected: &'static str,
    ) -> Result<(), String> {
        let bindings: Vec<_> = keymap.bindings_for_action(&action).collect();
        assert_eq!(bindings.len(), 1, "{}", action.name());
        let binding = bindings
            .first()
            .ok_or_else(|| format!("missing binding for {}", action.name()))?;
        let keystrokes = binding.keystrokes();
        assert_eq!(keystrokes.len(), 1, "{}", action.name());
        let keystroke = keystrokes
            .first()
            .ok_or_else(|| format!("missing keystroke for {}", action.name()))?;
        let parsed = match Keystroke::parse(expected) {
            Ok(parsed) => parsed,
            Err(error) => return Err(format!("invalid keystroke {expected}: {error}")),
        };
        assert_eq!(keystroke.inner(), &parsed, "{}", action.name());
        Ok(())
    }

    fn menu_display_context() -> Vec<KeyContext> {
        let mut workspace = KeyContext::new_with_defaults(OperatingSystem::Mac);
        workspace.add("Workspace");
        let mut pane = KeyContext::new_with_defaults(OperatingSystem::Mac);
        pane.add("Pane");
        let mut editor = KeyContext::new_with_defaults(OperatingSystem::Mac);
        editor.add("Editor");
        pane.extend(&editor);
        workspace.extend(&pane);
        vec![workspace]
    }

    #[test]
    fn application_menu_exposes_standard_items_and_services()
    -> Result<(), Box<dyn std::error::Error>> {
        let menus = menus(&MenuState::default());
        let app = menu(&menus, "Prophesee Capture")?;
        assert_eq!(
            action_names(app),
            [
                "app_menu::About",
                "app_menu::OpenSettings",
                "app_menu::HideApp",
                "app_menu::HideOthers",
                "app_menu::ShowAll",
                "app_menu::QuitApp"
            ]
        );
        assert!(app.items.iter().any(|item| matches!(
            item,
            MenuItem::SystemMenu(menu) if menu.menu_type == SystemMenuType::Services
        )));
        Ok(())
    }

    #[test]
    fn file_menu_tracks_open_recording_and_camera_only_rerun()
    -> Result<(), Box<dyn std::error::Error>> {
        let idle = menus(&menu_state(
            Source::Camera,
            Phase::Idle,
            false,
            false,
            false,
            false,
            MenuViewState::default(),
        ));
        let file = menu(&idle, "File")?;
        assert!(!disabled(file, &OpenRecording)?);
        assert!(disabled(file, &OpenRerun)?);
        assert_eq!(label(file, &OpenRerun)?, "Open Live Preview in Rerun");
        assert_eq!(
            action_names(file),
            [
                "app_menu::OpenRecording",
                "app_menu::OpenRerun",
                "app_menu::OpenOutputFolder",
                "app_menu::OpenRecordingContext",
                "app_menu::InspectRecordingProvenance",
                "app_menu::CloseWindow"
            ]
        );

        let camera_running = menus(&menu_state(
            Source::Camera,
            Phase::Running,
            true,
            false,
            false,
            false,
            MenuViewState {
                rerun: RerunAvailability::Available,
                ..MenuViewState::default()
            },
        ));
        let file = menu(&camera_running, "File")?;
        assert!(!disabled(file, &OpenRecording)?);
        assert!(!disabled(file, &OpenRerun)?);

        let replay_running = menus(&menu_state(
            Source::Replay,
            Phase::Running,
            true,
            false,
            true,
            false,
            MenuViewState {
                rerun: RerunAvailability::Available,
                ..MenuViewState::default()
            },
        ));
        let file = menu(&replay_running, "File")?;
        assert!(!disabled(file, &OpenRecording)?);
        assert!(disabled(file, &OpenRerun)?);

        let closing = menus(&menu_state(
            Source::Camera,
            Phase::Idle,
            false,
            true,
            false,
            false,
            MenuViewState::default(),
        ));
        let file = menu(&closing, "File")?;
        assert!(disabled(file, &OpenRecording)?);
        Ok(())
    }

    #[test]
    fn edit_menu_uses_native_os_actions_and_copy_diagnostics()
    -> Result<(), Box<dyn std::error::Error>> {
        let menus = menus(&MenuState::default());
        let edit = menu(&menus, "Edit")?;
        assert!(os_action(edit, &EditUndo)? == Some(OsAction::Undo));
        assert!(os_action(edit, &EditRedo)? == Some(OsAction::Redo));
        assert!(os_action(edit, &EditCut)? == Some(OsAction::Cut));
        assert!(os_action(edit, &EditCopy)? == Some(OsAction::Copy));
        assert!(os_action(edit, &EditPaste)? == Some(OsAction::Paste));
        assert!(os_action(edit, &EditSelectAll)? == Some(OsAction::SelectAll));
        assert!(os_action(edit, &CopyDiagnostics)?.is_none());
        assert!(action_names(edit).contains(&CopyDiagnostics.name()));
        Ok(())
    }

    #[test]
    fn edit_undo_and_redo_are_disabled_without_handlers()
    -> Result<(), Box<dyn std::error::Error>> {
        let menus = menus(&MenuState::default());
        let edit = menu(&menus, "Edit")?;
        assert!(disabled(edit, &EditUndo)?);
        assert!(disabled(edit, &EditRedo)?);
        assert!(!disabled(edit, &EditCut)?);
        assert!(!disabled(edit, &EditCopy)?);
        assert!(!disabled(edit, &EditPaste)?);
        assert!(!disabled(edit, &EditSelectAll)?);
        Ok(())
    }

    #[test]
    fn view_menu_tracks_preview_visibility_pause_and_full_screen()
    -> Result<(), Box<dyn std::error::Error>> {
        let idle = menus(&MenuState::default());
        let view = menu(&idle, "View")?;
        assert!(checked(view, &ToggleEventView)?);
        assert!(disabled(view, &TogglePreview)?);
        assert!(disabled(view, &FitPreview)?);
        assert!(disabled(view, &ZoomInPreview)?);
        assert!(disabled(view, &ZoomOutPreview)?);
        assert_eq!(label(view, &ToggleFullScreen)?, "Enter Full Screen");

        let running = menus(&menu_state(
            Source::Camera,
            Phase::Running,
            true,
            false,
            false,
            false,
            MenuViewState {
                preview_visibility: PreviewVisibility::Visible,
                preview_toggle: PreviewToggle::Resume,
                window_mode: WindowMode::FullScreen,
                ..MenuViewState::default()
            },
        ));
        let view = menu(&running, "View")?;
        assert!(checked(view, &ToggleEventView)?);
        assert!(!disabled(view, &TogglePreview)?);
        assert!(!disabled(view, &FitPreview)?);
        assert!(!disabled(view, &ZoomInPreview)?);
        assert!(!disabled(view, &ZoomOutPreview)?);
        assert_eq!(label(view, &TogglePreview)?, "Resume Preview");
        assert_eq!(label(view, &ToggleFullScreen)?, "Exit Full Screen");

        let hidden = menus(&menu_state(
            Source::Camera,
            Phase::Running,
            true,
            false,
            false,
            false,
            MenuViewState {
                preview_visibility: PreviewVisibility::Hidden,
                preview_toggle: PreviewToggle::Pause,
                ..MenuViewState::default()
            },
        ));
        let view = menu(&hidden, "View")?;
        assert!(!checked(view, &ToggleEventView)?);
        assert!(disabled(view, &FitPreview)?);
        assert!(disabled(view, &ZoomInPreview)?);
        assert!(disabled(view, &ZoomOutPreview)?);
        Ok(())
    }

    #[test]
    fn window_menu_exposes_expected_actions_and_copy_diagnostics_appears_once()
    -> Result<(), Box<dyn std::error::Error>> {
        let menus = menus(&MenuState::default());
        let window = menu(&menus, "Window")?;
        assert_eq!(
            action_names(window),
            [
                "app_menu::MinimizeWindow",
                "app_menu::ZoomWindow",
                "app_menu::BringAllToFront"
            ]
        );
        let copy_diagnostics_count = menus
            .iter()
            .flat_map(|menu| action_names(menu))
            .filter(|name| *name == CopyDiagnostics.name())
            .count();
        assert_eq!(copy_diagnostics_count, 1);
        Ok(())
    }

    #[test]
    fn every_shortcut_action_has_exactly_one_visible_binding()
    -> Result<(), Box<dyn std::error::Error>> {
        let bindings = key_bindings();
        let keymap = Keymap::new(bindings);
        assert_binding(&keymap, OpenSettings, "cmd-,")?;
        assert_binding(&keymap, OpenRecording, "cmd-o")?;
        assert_binding(&keymap, CloseWindow, "cmd-w")?;
        assert_binding(&keymap, FitPreview, "cmd-0")?;
        assert_binding(&keymap, ZoomInPreview, "cmd-+")?;
        assert_binding(&keymap, ZoomOutPreview, "cmd--")?;
        assert_binding(&keymap, ToggleFullScreen, "ctrl-cmd-f")?;
        assert_binding(&keymap, MinimizeWindow, "cmd-m")?;
        assert_binding(&keymap, QuitApp, "cmd-q")?;
        assert_binding(&keymap, HideApp, "cmd-h")?;
        assert_binding(&keymap, HideOthers, "cmd-alt-h")?;
        assert_binding(&keymap, EditUndo, "cmd-z")?;
        assert_binding(&keymap, EditRedo, "shift-cmd-z")?;
        assert_binding(&keymap, EditCut, "cmd-x")?;
        assert_binding(&keymap, EditCopy, "cmd-c")?;
        assert_binding(&keymap, EditPaste, "cmd-v")?;
        assert_binding(&keymap, EditSelectAll, "cmd-a")?;
        assert!(
            keymap.bindings_for_action(&TogglePreview).next().is_none(),
            "Space belongs to focused control activation and the preview pane"
        );

        let mut actions = HashSet::new();
        let mut keystrokes = HashSet::new();
        for binding in keymap.bindings() {
            assert!(
                actions.insert(binding.action().name()),
                "duplicate binding for {}",
                binding.action().name()
            );
            let stroke = binding
                .keystrokes()
                .iter()
                .map(|keystroke| keystroke.display(OperatingSystem::Mac).to_string())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                keystrokes.insert(stroke.clone()),
                "duplicate keystroke {stroke}"
            );
        }
        Ok(())
    }

    #[test]
    fn every_bound_non_edit_action_appears_in_a_menu() {
        let menus = menus(&MenuState::default());
        let menu_actions: HashSet<_> = menus
            .iter()
            .flat_map(|menu| menu.items.iter())
            .filter_map(|item| match item {
                MenuItem::Action { action, .. } => Some(action.name()),
                _ => None,
            })
            .collect();
        let edit_actions = [
            EditUndo.name(),
            EditRedo.name(),
            EditCut.name(),
            EditCopy.name(),
            EditPaste.name(),
            EditSelectAll.name(),
        ];
        for binding in key_bindings() {
            let name = binding.action().name();
            if edit_actions.contains(&name) {
                continue;
            }
            assert!(
                menu_actions.contains(name),
                "{name} is bound but absent from every menu"
            );
        }
    }

    #[test]
    fn menu_shortcut_bindings_survive_the_macos_menu_context() {
        let keymap = Keymap::new(key_bindings());
        let context = menu_display_context();
        let menus = menus(&MenuState::default());
        for menu in &menus {
            for item in &menu.items {
                let MenuItem::Action { action, .. } = item else {
                    continue;
                };
                let Some(binding) = keymap.bindings_for_action(action.as_ref()).next() else {
                    continue;
                };
                let visible = binding
                    .predicate()
                    .is_none_or(|predicate| predicate.eval(&context));
                assert!(
                    visible,
                    "{} has no visible shortcut in the macOS menu context",
                    action.name()
                );
            }
        }
    }
}
