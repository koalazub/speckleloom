import PropheseeAppKitContract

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
