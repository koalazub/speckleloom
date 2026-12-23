import Foundation
import IOKit
import PropheseeAppKitContract

enum UsbWatcherEvent: Equatable, Sendable {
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

enum UsbDeviceClass: String, CaseIterable, Sendable {
    case host = "IOUSBHostDevice"
    case legacy = "IOUSBDevice"
}

enum UsbWatcherInstallationError: Error, Equatable, Sendable {
    case notificationPort
    case notification
    case hotplugPipe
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

    private static let attachNotification = kIOFirstMatchNotification
    private static let detachNotification = kIOTerminatedNotification

    private let notificationPort: IONotificationPortRef
    private let queue: DispatchQueue
    private let contexts: [UsbNotificationContext]
    private let hotplugPipe: UsbHotplugPipe
    private var lifecycle: Lifecycle = .running
    private var attachIterators: [io_iterator_t] = []
    private var detachIterators: [io_iterator_t] = []

    init(callbacks: UsbWatcherCallbacks) throws(UsbWatcherInstallationError) {
        let pipe: UsbHotplugPipe
        do {
            pipe = try UsbHotplugPipe()
        } catch {
            throw UsbWatcherInstallationError.hotplugPipe
        }
        guard let port = IONotificationPortCreate(kIOMainPortDefault) else {
            pipe.close()
            throw UsbWatcherInstallationError.notificationPort
        }
        notificationPort = port
        hotplugPipe = pipe
        queue = DispatchQueue(
            label: "dev.prophesee.capture.usb-notifications",
            qos: .utility
        )
        let attachContext = UsbNotificationContext(
            event: .attached,
            callback: callbacks.event,
            hotplugPipe: pipe
        )
        let detachContext = UsbNotificationContext(
            event: .detached,
            callback: callbacks.event,
            hotplugPipe: pipe
        )
        contexts = [attachContext, detachContext]
        IONotificationPortSetDispatchQueue(port, queue)
        guard let attachedExisting = installNotifications(
            notification: Self.attachNotification,
            context: attachContext,
            iterators: &attachIterators
        ) else {
            transitionToStopped()
            throw UsbWatcherInstallationError.notification
        }
        guard installNotifications(
            notification: Self.detachNotification,
            context: detachContext,
            iterators: &detachIterators
        ) != nil else {
            transitionToStopped()
            throw UsbWatcherInstallationError.notification
        }
        attachContext.announceExistingDevices(count: attachedExisting)
    }

    isolated deinit {
        stop()
    }

    func stop() {
        transitionToStopped()
    }

    func hotplugDescriptor() -> (status: UsbHotplugStatus, descriptor: Int32?) {
        switch hotplugPipe.descriptor() {
        case .success(let descriptor):
            return (.ok, descriptor)
        case .failure:
            return (.pipeFailure, nil)
        }
    }

    func drainHotplug() -> (status: UsbHotplugStatus, drained: UInt32) {
        switch hotplugPipe.drain() {
        case .success(let drained):
            return (.ok, drained)
        case .failure:
            return (.pipeFailure, 0)
        }
    }

    var installedSubscriptionCount: Int {
        attachIterators.count + detachIterators.count
    }

    private func transitionToStopped() {
        guard lifecycle == .running else {
            return
        }
        lifecycle = .stopped
        contexts.forEach { $0.stop() }
        IONotificationPortSetDispatchQueue(notificationPort, nil)
        queue.sync {}
        releaseIterators(&attachIterators)
        releaseIterators(&detachIterators)
        hotplugPipe.close()
        IONotificationPortDestroy(notificationPort)
    }

    private func releaseIterators(_ iterators: inout [io_iterator_t]) {
        for iterator in iterators where iterator != 0 {
            _ = IOObjectRelease(iterator)
        }
        iterators.removeAll()
    }

    private func installNotifications(
        notification: String,
        context: UsbNotificationContext,
        iterators: inout [io_iterator_t]
    ) -> Int? {
        let refcon = Unmanaged.passUnretained(context).toOpaque()
        var existingCount = 0
        for deviceClass in UsbDeviceClass.allCases {
            guard let matching = IOServiceMatching(deviceClass.rawValue) else {
                return nil
            }
            var iterator: io_iterator_t = 0
            let result = IOServiceAddMatchingNotification(
                notificationPort,
                notification,
                matching,
                usbNotificationCallback,
                refcon,
                &iterator
            )
            guard result == KERN_SUCCESS, iterator != 0 else {
                if iterator != 0 {
                    _ = IOObjectRelease(iterator)
                }
                return nil
            }
            iterators.append(iterator)
            existingCount += drainUsbNotificationIterator(iterator)
        }
        return existingCount
    }
}
