import Foundation

@MainActor
final class InstalledBridges {
    private var usbWatcher: UsbWatcher?
    private var systemPreferencesObserver: SystemPreferencesObserver?

    let keepAwake = KeepAwakeController()
    let menuController = NativeMenuController()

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
            case .hotplugPipe:
                return .hotplugPipeFailure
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

    func usbHotplugDescriptor() -> (status: UsbHotplugStatus, descriptor: Int32?) {
        guard let usbWatcher else {
            return (.noWatcher, nil)
        }
        return usbWatcher.hotplugDescriptor()
    }

    func drainUsbHotplug() -> (status: UsbHotplugStatus, drained: UInt32) {
        guard let usbWatcher else {
            return (.noWatcher, 0)
        }
        return usbWatcher.drainHotplug()
    }

    func installSystemPreferencesObserver(
        callbacks: SystemPreferencesCallbacks
    ) -> SystemPreferencesInstallStatus {
        guard systemPreferencesObserver == nil else {
            return .alreadyInstalled
        }
        systemPreferencesObserver = SystemPreferencesObserver(callbacks: callbacks)
        return .installed
    }

    func removeSystemPreferencesObserver() -> SystemPreferencesRemoveStatus {
        guard let observer = systemPreferencesObserver else {
            return .noObserver
        }
        observer.stop()
        systemPreferencesObserver = nil
        return .removed
    }
}
