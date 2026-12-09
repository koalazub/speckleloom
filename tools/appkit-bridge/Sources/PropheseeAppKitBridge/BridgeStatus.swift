import PropheseeAppKitContract

enum TerminationInstallStatus: Equatable {
    case installed
    case alreadyInstalled
    case notMainThread
    case missingDelegate
    case delegateConflict
    case unexpectedFailure

    var code: Int32 {
        switch self {
        case .installed:
            PROPHESEE_APPKIT_INSTALL_INSTALLED
        case .alreadyInstalled:
            PROPHESEE_APPKIT_INSTALL_ALREADY_INSTALLED
        case .notMainThread:
            PROPHESEE_APPKIT_INSTALL_NOT_MAIN_THREAD
        case .missingDelegate:
            PROPHESEE_APPKIT_INSTALL_MISSING_DELEGATE
        case .delegateConflict:
            PROPHESEE_APPKIT_INSTALL_DELEGATE_CONFLICT
        case .unexpectedFailure:
            PROPHESEE_APPKIT_INSTALL_UNEXPECTED_FAILURE
        }
    }
}

enum TerminationReplyStatus: Equatable {
    case replied
    case noBridge
    case notMainThread
    case noDeferredRequest

    var code: Int32 {
        switch self {
        case .replied:
            PROPHESEE_APPKIT_REPLY_REPLIED
        case .noBridge:
            PROPHESEE_APPKIT_REPLY_NO_BRIDGE
        case .notMainThread:
            PROPHESEE_APPKIT_REPLY_NOT_MAIN_THREAD
        case .noDeferredRequest:
            PROPHESEE_APPKIT_REPLY_NO_DEFERRED_REQUEST
        }
    }
}

enum TerminationWakeStatus: Equatable {
    case scheduled
    case noBridge

    var code: Int32 {
        switch self {
        case .scheduled:
            PROPHESEE_APPKIT_WAKE_SCHEDULED
        case .noBridge:
            PROPHESEE_APPKIT_WAKE_NO_BRIDGE
        }
    }
}

enum UsbInstallStatus: Equatable {
    case installed
    case alreadyInstalled
    case notMainThread
    case notificationPortFailure
    case notificationFailure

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
        }
    }
}

enum UsbRemoveStatus: Equatable {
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

enum DisplayQueryStatus: Equatable {
    case ok
    case unavailable
    case notMainThread

    var code: Int32 {
        switch self {
        case .ok:
            PROPHESEE_APPKIT_DISPLAY_OK
        case .unavailable:
            PROPHESEE_APPKIT_DISPLAY_UNAVAILABLE
        case .notMainThread:
            PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD
        }
    }
}
