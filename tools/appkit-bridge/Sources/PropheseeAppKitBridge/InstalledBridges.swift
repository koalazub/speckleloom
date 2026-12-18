import Foundation

@MainActor
final class InstalledBridges {
    private var usbWatcher: UsbWatcher?

    func installUsbWatcher(callbacks: UsbWatcherCallbacks) -> UsbInstallStatus {
        guard usbWatcher == nil else {
            return .alreadyInstalled
        }
        do {
            usbWatcher = try UsbWatcher(callbacks: callbacks)
            return .installed
        } catch {
            switch error {
            case .notificationPort:
                return .notificationPortFailure
            case .notification:
                return .notificationFailure
            }
        }
    }

    func removeUsbWatcher() -> UsbRemoveStatus {
        guard let usbWatcher else {
            return .noWatcher
        }
        usbWatcher.stop()
        self.usbWatcher = nil
        return .removed
    }
}
