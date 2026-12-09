import AppKit
import Foundation

struct DisplaySize: Equatable, Sendable {
    let width: UInt32
    let height: UInt32
}

@MainActor
enum MainDisplay {
    static var maximumFramesPerSecond: UInt32 {
        guard let screen = NSScreen.main else {
            return 0
        }
        return UInt32(screen.maximumFramesPerSecond)
    }

    static func nativeSize() -> DisplaySize? {
        guard let screen = NSScreen.main else {
            return nil
        }
        let scale = screen.backingScaleFactor
        let size = screen.frame.size
        return DisplaySize(
            width: UInt32((size.width * scale).rounded()),
            height: UInt32((size.height * scale).rounded())
        )
    }

    static func visiblePointsSize() -> DisplaySize? {
        guard let screen = NSScreen.main else {
            return nil
        }
        let size = screen.visibleFrame.size
        return DisplaySize(
            width: UInt32(size.width.rounded()),
            height: UInt32(size.height.rounded())
        )
    }
}
