import Foundation
import IOKit
import PropheseeAppKitContract

enum UsbWatcherEvent: Equatable {
    case attached
    case detached

    var code: Int32 {
        switch self {
        case .attached:
            PROPHESEE_APPKIT_USB_EVENT_ATTACHED
        case .detached:
            PROPHESEE_APPKIT_USB_EVENT_DETACHED
        }
    }
}

enum UsbWatcherInstallationError: Error, Equatable {
    case notificationPort
    case notification
}

struct UsbWatcherCallbacks: Sendable {
    let event: @convention(c) (Int32) -> Void
}

@MainActor
final class UsbWatcher {
    private enum Lifecycle: Equatable {
        case running
        case stopped
    }

    private static let deviceClassNames = ["IOUSBHostDevice", "IOUSBDevice"]
    private static let attachNotification = kIOFirstMatchNotification
    private static let detachNotification = kIOTerminatedNotification

    private let notificationPort: IONotificationPortRef
    private let queue: DispatchQueue
    private let contexts: [UsbNotificationContext]
    private var lifecycle: Lifecycle = .running
    private var attachIterator: io_iterator_t = 0
    private var detachIterator: io_iterator_t = 0

    init(callbacks: UsbWatcherCallbacks) throws(UsbWatcherInstallationError) {
        guard let port = IONotificationPortCreate(kIOMainPortDefault) else {
            throw UsbWatcherInstallationError.notificationPort
        }
        notificationPort = port
        queue = DispatchQueue(
            label: "dev.prophesee.capture.usb-notifications",
            qos: .utility
        )
        let attachContext = UsbNotificationContext(event: .attached, callback: callbacks.event)
        let detachContext = UsbNotificationContext(event: .detached, callback: callbacks.event)
        contexts = [attachContext, detachContext]
        IONotificationPortSetDispatchQueue(port, queue)
        guard install(
            notification: Self.attachNotification,
            context: attachContext,
            iterator: &attachIterator
        ) else {
            transitionToStopped()
            throw UsbWatcherInstallationError.notification
        }
        let existingAttached = drainUsbNotificationIterator(attachIterator)
        guard install(
            notification: Self.detachNotification,
            context: detachContext,
            iterator: &detachIterator
        ) else {
            transitionToStopped()
            throw UsbWatcherInstallationError.notification
        }
        _ = drainUsbNotificationIterator(detachIterator)
        attachContext.announceExistingDevices(count: existingAttached)
    }

    isolated deinit {
        stop()
    }

    func stop() {
        transitionToStopped()
    }

    private func transitionToStopped() {
        guard lifecycle == .running else {
            return
        }
        lifecycle = .stopped
        contexts.forEach { $0.stop() }
        IONotificationPortSetDispatchQueue(notificationPort, nil)
        queue.sync {}
        if attachIterator != 0 {
            _ = IOObjectRelease(attachIterator)
            attachIterator = 0
        }
        if detachIterator != 0 {
            _ = IOObjectRelease(detachIterator)
            detachIterator = 0
        }
        IONotificationPortDestroy(notificationPort)
    }

    private func install(
        notification: String,
        context: UsbNotificationContext,
        iterator: inout io_iterator_t
    ) -> Bool {
        let refcon = Unmanaged.passUnretained(context).toOpaque()
        for className in Self.deviceClassNames {
            guard let matching = IOServiceMatching(className) else {
                continue
            }
            var candidate: io_iterator_t = 0
            let result = IOServiceAddMatchingNotification(
                notificationPort,
                notification,
                matching,
                usbNotificationCallback,
                refcon,
                &candidate
            )
            if result == KERN_SUCCESS {
                iterator = candidate
                return true
            }
            if candidate != 0 {
                _ = IOObjectRelease(candidate)
            }
        }
        return false
    }
}
