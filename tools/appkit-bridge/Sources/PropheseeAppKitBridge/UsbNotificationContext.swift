import Foundation
import IOKit
import Synchronization

final class UsbNotificationContext: Sendable {
    private enum Lifecycle: Equatable, Sendable {
        case active
        case stopped
    }

    private let event: UsbWatcherEvent
    private let callback: @convention(c) (Int32) -> Void
    private let hotplugPipe: UsbHotplugPipe?
    private let lifecycle = Mutex<Lifecycle>(.active)
    private let deliveryPending = Mutex<Bool>(false)

    init(
        event: UsbWatcherEvent,
        callback: @escaping @convention(c) (Int32) -> Void,
        hotplugPipe: UsbHotplugPipe? = nil
    ) {
        self.event = event
        self.callback = callback
        self.hotplugPipe = hotplugPipe
    }

    func stop() {
        lifecycle.withLock { $0 = .stopped }
    }

    func receive(_ iterator: io_iterator_t) {
        _ = drainUsbNotificationIterator(iterator)
        if isActive {
            hotplugPipe?.signal()
        }
        deliver()
    }

    func announceExistingDevices(count: Int) {
        guard count > 0 else {
            return
        }
        if isActive {
            hotplugPipe?.signal()
        }
        deliver()
    }

    private func deliver() {
        guard isActive else {
            return
        }
        let shouldSchedule = deliveryPending.withLock { pending in
            guard isActive, !pending else {
                return false
            }
            pending = true
            return true
        }
        guard shouldSchedule else {
            return
        }
        Task { @MainActor [weak self] in
            guard let self else {
                return
            }
            let active = self.deliveryPending.withLock { pending in
                pending = false
                return self.isActive
            }
            guard active else {
                return
            }
            self.callback(self.event.code)
        }
    }

    private var isActive: Bool {
        lifecycle.withLock { $0 == .active }
    }
}

func usbNotificationCallback(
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

@discardableResult
func drainUsbNotificationIterator(_ iterator: io_iterator_t) -> Int {
    var count = 0
    var service = IOIteratorNext(iterator)
    while service != 0 {
        count += 1
        _ = IOObjectRelease(service)
        service = IOIteratorNext(iterator)
    }
    return count
}
