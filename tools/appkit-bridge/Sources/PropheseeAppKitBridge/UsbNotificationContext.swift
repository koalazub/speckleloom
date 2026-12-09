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
    private let lifecycle = Mutex<Lifecycle>(.active)

    init(event: UsbWatcherEvent, callback: @escaping @convention(c) (Int32) -> Void) {
        self.event = event
        self.callback = callback
    }

    func stop() {
        lifecycle.withLock { $0 = .stopped }
    }

    func receive(_ iterator: io_iterator_t) {
        drainUsbNotificationIterator(iterator)
        guard isActive else {
            return
        }
        Task { @MainActor [weak self] in
            guard let self, self.isActive else {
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

func drainUsbNotificationIterator(_ iterator: io_iterator_t) {
    var service = IOIteratorNext(iterator)
    while service != 0 {
        _ = IOObjectRelease(service)
        service = IOIteratorNext(iterator)
    }
}
