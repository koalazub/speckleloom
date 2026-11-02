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
    case notification(kern_return_t)
}

struct UsbWatcherCallbacks: Sendable {
    let event: @convention(c) (Int32) -> Void
}

final class UsbWatcher: @unchecked Sendable {
    private static let deviceClassNames = ["IOUSBHostDevice", "IOUSBDevice"]
    private static let attachNotification = kIOFirstMatchNotification
    private static let detachNotification = kIOTerminatedNotification

    private let notificationPort: IONotificationPortRef
    private let queue: DispatchQueue
    private let contexts: [UsbNotificationContext]
    private let lock = NSLock()
    private var stopped = false
    private var attachIterator: io_iterator_t = 0
    private var detachIterator: io_iterator_t = 0

    init(callbacks: UsbWatcherCallbacks) throws {
        guard let port = IONotificationPortCreate(kIOMainPortDefault) else {
            throw UsbWatcherInstallationError.notificationPort
        }
        notificationPort = port
        queue = DispatchQueue(
            label: "dev.prophesee.capture.usb-notifications",
            qos: .utility
        )
        let attachContext = UsbNotificationContext(
            eventCode: UsbWatcherEvent.attached.code,
            callback: callbacks.event
        )
        let detachContext = UsbNotificationContext(
            eventCode: UsbWatcherEvent.detached.code,
            callback: callbacks.event
        )
        contexts = [attachContext, detachContext]
        IONotificationPortSetDispatchQueue(port, queue)
        guard install(
            notification: Self.attachNotification,
            context: attachContext,
            iterator: &attachIterator
        ) else {
            stop()
            throw UsbWatcherInstallationError.notification(KERN_FAILURE)
        }
        drain(attachIterator)
        guard install(
            notification: Self.detachNotification,
            context: detachContext,
            iterator: &detachIterator
        ) else {
            stop()
            throw UsbWatcherInstallationError.notification(KERN_FAILURE)
        }
        drain(detachIterator)
    }

    deinit {
        stop()
    }

    func stop() {
        lock.lock()
        guard !stopped else {
            lock.unlock()
            return
        }
        stopped = true
        lock.unlock()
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

private final class UsbNotificationContext: @unchecked Sendable {
    let eventCode: Int32
    let callback: @convention(c) (Int32) -> Void
    private let lock = NSLock()
    private var active = true

    init(eventCode: Int32, callback: @escaping @convention(c) (Int32) -> Void) {
        self.eventCode = eventCode
        self.callback = callback
    }

    func stop() {
        lock.lock()
        active = false
        lock.unlock()
    }

    func receive(_ iterator: io_iterator_t) {
        drain(iterator)
        guard isActive else {
            return
        }
        DispatchQueue.main.async { [weak self] in
            guard let self, self.isActive else {
                return
            }
            self.callback(self.eventCode)
        }
    }

    private var isActive: Bool {
        lock.lock()
        defer { lock.unlock() }
        return active
    }
}

private func usbNotificationCallback(
    _ refcon: UnsafeMutableRawPointer?,
    _ iterator: io_iterator_t
) {
    guard let refcon else {
        return
    }
    let context = Unmanaged<UsbNotificationContext>
        .fromOpaque(refcon)
        .takeUnretainedValue()
    context.receive(iterator)
}

private func drain(_ iterator: io_iterator_t) {
    var service = IOIteratorNext(iterator)
    while service != 0 {
        _ = IOObjectRelease(service)
        service = IOIteratorNext(iterator)
    }
}
