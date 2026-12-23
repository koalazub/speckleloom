import PropheseeAppKitContract

enum UsbInstallStatus: Equatable, Sendable {
    case installed
    case alreadyInstalled
    case notMainThread
    case notificationPortFailure
    case notificationFailure
    case hotplugPipeFailure

    var code: Int32 {
        switch self {
        case .installed:
            PROPHESEE_APPKIT_USB_INSTALL_INSTALLED
        case .alreadyInstalled:
            PROPHESEE_APPKIT_USB_INSTALL_ALREADY_INSTALLED
        case .notMainThread:
            PROPHESEE_APPKIT_USB_INSTALL_NOT_MAIN_THREAD
        case .notificationPortFailure:
            PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_PORT_FAILURE
        case .notificationFailure:
            PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_FAILURE
        case .hotplugPipeFailure:
            PROPHESEE_APPKIT_USB_INSTALL_HOTPLUG_PIPE_FAILURE
        }
    }
}

enum UsbRemoveStatus: Equatable, Sendable {
    case removed
    case noWatcher
    case notMainThread

    var code: Int32 {
        switch self {
        case .removed:
            PROPHESEE_APPKIT_USB_REMOVE_REMOVED
        case .noWatcher:
            PROPHESEE_APPKIT_USB_REMOVE_NO_WATCHER
        case .notMainThread:
            PROPHESEE_APPKIT_USB_REMOVE_NOT_MAIN_THREAD
        }
    }
}

enum UsbHotplugStatus: Equatable, Sendable {
    case ok
    case noWatcher
    case notMainThread
    case invalidArgument
    case pipeFailure

    var code: Int32 {
        switch self {
        case .ok:
            PROPHESEE_APPKIT_USB_HOTPLUG_OK
        case .noWatcher:
            PROPHESEE_APPKIT_USB_HOTPLUG_NO_WATCHER
        case .notMainThread:
            PROPHESEE_APPKIT_USB_HOTPLUG_NOT_MAIN_THREAD
        case .invalidArgument:
            PROPHESEE_APPKIT_USB_HOTPLUG_INVALID_ARGUMENT
        case .pipeFailure:
            PROPHESEE_APPKIT_USB_HOTPLUG_PIPE_FAILURE
        }
    }
}

enum DisplayQueryStatus: Equatable, Sendable {
    case ok
    case unavailable
    case notMainThread
    case invalidArgument
    case noDisplayTarget

    var code: Int32 {
        switch self {
        case .ok:
            PROPHESEE_APPKIT_DISPLAY_OK
        case .unavailable:
            PROPHESEE_APPKIT_DISPLAY_UNAVAILABLE
        case .notMainThread:
            PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD
        case .invalidArgument:
            PROPHESEE_APPKIT_DISPLAY_INVALID_ARGUMENT
        case .noDisplayTarget:
            PROPHESEE_APPKIT_DISPLAY_NO_TARGET
        }
    }
}

enum SystemPreferencesQueryStatus: Equatable, Sendable {
    case ok
    case unavailable
    case notMainThread
    case invalidArgument

    var code: Int32 {
        switch self {
        case .ok:
            PROPHESEE_APPKIT_PREFERENCES_OK
        case .unavailable:
            PROPHESEE_APPKIT_PREFERENCES_UNAVAILABLE
        case .notMainThread:
            PROPHESEE_APPKIT_PREFERENCES_NOT_MAIN_THREAD
        case .invalidArgument:
            PROPHESEE_APPKIT_PREFERENCES_INVALID_ARGUMENT
        }
    }
}

enum SystemPreferencesInstallStatus: Equatable, Sendable {
    case installed
    case alreadyInstalled
    case notMainThread

    var code: Int32 {
        switch self {
        case .installed:
            PROPHESEE_APPKIT_PREFERENCES_OBSERVER_INSTALLED
        case .alreadyInstalled:
            PROPHESEE_APPKIT_PREFERENCES_OBSERVER_ALREADY_INSTALLED
        case .notMainThread:
            PROPHESEE_APPKIT_PREFERENCES_OBSERVER_NOT_MAIN_THREAD
        }
    }
}

enum SystemPreferencesRemoveStatus: Equatable, Sendable {
    case removed
    case noObserver
    case notMainThread

    var code: Int32 {
        switch self {
        case .removed:
            PROPHESEE_APPKIT_PREFERENCES_OBSERVER_REMOVED
        case .noObserver:
            PROPHESEE_APPKIT_PREFERENCES_OBSERVER_NO_OBSERVER
        case .notMainThread:
            PROPHESEE_APPKIT_PREFERENCES_OBSERVER_REMOVE_NOT_MAIN_THREAD
        }
    }
}

enum KeepAwakeAcquireStatus: Equatable, Sendable {
    case acquired
    case alreadyHeld
    case notMainThread
    case invalidReason
    case assertionFailure

    var code: Int32 {
        switch self {
        case .acquired:
            PROPHESEE_APPKIT_KEEP_AWAKE_ACQUIRED
        case .alreadyHeld:
            PROPHESEE_APPKIT_KEEP_AWAKE_ALREADY_HELD
        case .notMainThread:
            PROPHESEE_APPKIT_KEEP_AWAKE_NOT_MAIN_THREAD
        case .invalidReason:
            PROPHESEE_APPKIT_KEEP_AWAKE_INVALID_REASON
        case .assertionFailure:
            PROPHESEE_APPKIT_KEEP_AWAKE_ASSERTION_FAILURE
        }
    }
}

enum KeepAwakeReleaseStatus: Equatable, Sendable {
    case released
    case notHeld
    case notMainThread
    case releaseFailure

    var code: Int32 {
        switch self {
        case .released:
            PROPHESEE_APPKIT_KEEP_AWAKE_RELEASED
        case .notHeld:
            PROPHESEE_APPKIT_KEEP_AWAKE_NOT_HELD
        case .notMainThread:
            PROPHESEE_APPKIT_KEEP_AWAKE_RELEASE_NOT_MAIN_THREAD
        case .releaseFailure:
            PROPHESEE_APPKIT_KEEP_AWAKE_RELEASE_FAILURE
        }
    }
}

enum PanelPresentationStatus: Equatable, Sendable {
    case presented
    case notMainThread
    case noWindow
    case invalidRequest
    case presentationFailure

    var code: Int32 {
        switch self {
        case .presented:
            PROPHESEE_APPKIT_PANEL_PRESENTED
        case .notMainThread:
            PROPHESEE_APPKIT_PANEL_NOT_MAIN_THREAD
        case .noWindow:
            PROPHESEE_APPKIT_PANEL_NO_WINDOW
        case .invalidRequest:
            PROPHESEE_APPKIT_PANEL_INVALID_REQUEST
        case .presentationFailure:
            PROPHESEE_APPKIT_PANEL_PRESENTATION_FAILURE
        }
    }
}

enum PanelCompletionStatus: Equatable, Sendable {
    case selected
    case cancelled
    case selectionMissing

    var code: Int32 {
        switch self {
        case .selected:
            PROPHESEE_APPKIT_PANEL_SELECTED
        case .cancelled:
            PROPHESEE_APPKIT_PANEL_CANCELLED
        case .selectionMissing:
            PROPHESEE_APPKIT_PANEL_SELECTION_MISSING
        }
    }
}

enum MenuStatus: Equatable, Sendable {
    case ok
    case alreadyActive
    case notActive
    case notMainThread
    case invalidArgument
    case invalidRoot
    case actionFailure

    var code: Int32 {
        switch self {
        case .ok:
            PROPHESEE_APPKIT_MENU_OK
        case .alreadyActive:
            PROPHESEE_APPKIT_MENU_ALREADY_ACTIVE
        case .notActive:
            PROPHESEE_APPKIT_MENU_NOT_ACTIVE
        case .notMainThread:
            PROPHESEE_APPKIT_MENU_NOT_MAIN_THREAD
        case .invalidArgument:
            PROPHESEE_APPKIT_MENU_INVALID_ARGUMENT
        case .invalidRoot:
            PROPHESEE_APPKIT_MENU_INVALID_ROOT
        case .actionFailure:
            PROPHESEE_APPKIT_MENU_ACTION_FAILURE
        }
    }
}
