import AppKit
import Foundation

struct DisplaySize: Equatable, Sendable {
    let width: UInt32
    let height: UInt32
}

struct DisplayCapabilities: Equatable, Sendable {
    let maximumFramesPerSecond: UInt32
    let nativeSize: DisplaySize
    let visiblePoints: DisplaySize
}

enum DisplayQueryError: Error, Equatable, Sendable {
    case notMainThread
    case unavailable
    case invalidArgument
    case noDisplayTarget
}

extension DisplayQueryStatus {
    init(displayError: DisplayQueryError) {
        switch displayError {
        case .notMainThread:
            self = .notMainThread
        case .unavailable:
            self = .unavailable
        case .invalidArgument:
            self = .invalidArgument
        case .noDisplayTarget:
            self = .noDisplayTarget
        }
    }
}

enum DisplayNumeric {
    static let maximumFramesPerSecond: UInt32 = 240
    static let maximumDimension = Double(UInt32.max)

    static func clampedFramesPerSecond(_ raw: Int) -> UInt32? {
        guard raw > 0 else {
            return nil
        }
        let bounded = min(raw, Int(maximumFramesPerSecond))
        guard bounded > 0 else {
            return nil
        }
        return UInt32(bounded)
    }

    static func clampedDimension(_ raw: Double) -> UInt32? {
        guard raw.isFinite, raw > 0 else {
            return nil
        }
        let rounded = raw.rounded()
        guard rounded.isFinite, rounded > 0 else {
            return nil
        }
        if rounded >= maximumDimension {
            return UInt32.max
        }
        let value = UInt32(rounded)
        return value > 0 ? value : nil
    }

    static func scaledPixels(points: Double, scale: Double) -> UInt32? {
        guard points.isFinite, scale.isFinite, points > 0, scale > 0 else {
            return nil
        }
        let pixels = points * scale
        guard pixels.isFinite else {
            return nil
        }
        return clampedDimension(pixels)
    }
}

extension DisplayCapabilities {
    static func resolve(
        rawFramesPerSecond: Int,
        backingScale: Double,
        frameWidthPoints: Double,
        frameHeightPoints: Double,
        visibleWidthPoints: Double,
        visibleHeightPoints: Double
    ) -> Result<DisplayCapabilities, DisplayQueryError> {
        guard let framesPerSecond = DisplayNumeric.clampedFramesPerSecond(rawFramesPerSecond) else {
            return .failure(.unavailable)
        }
        guard let nativeWidth = DisplayNumeric.scaledPixels(
            points: frameWidthPoints,
            scale: backingScale
        ),
        let nativeHeight = DisplayNumeric.scaledPixels(
            points: frameHeightPoints,
            scale: backingScale
        ),
        let visibleWidth = DisplayNumeric.clampedDimension(visibleWidthPoints),
        let visibleHeight = DisplayNumeric.clampedDimension(visibleHeightPoints) else {
            return .failure(.unavailable)
        }
        return .success(
            DisplayCapabilities(
                maximumFramesPerSecond: framesPerSecond,
                nativeSize: DisplaySize(width: nativeWidth, height: nativeHeight),
                visiblePoints: DisplaySize(width: visibleWidth, height: visibleHeight)
            )
        )
    }
}

@MainActor
enum DisplayQuery {
    static func primaryCapabilities() -> Result<DisplayCapabilities, DisplayQueryError> {
        guard let screen = NSScreen.screens.first else {
            return .failure(.noDisplayTarget)
        }
        return capabilities(for: screen)
    }

    static func capabilities(for screen: NSScreen) -> Result<DisplayCapabilities, DisplayQueryError> {
        let frame = screen.frame.size
        let visible = screen.visibleFrame.size
        return DisplayCapabilities.resolve(
            rawFramesPerSecond: screen.maximumFramesPerSecond,
            backingScale: Double(screen.backingScaleFactor),
            frameWidthPoints: Double(frame.width),
            frameHeightPoints: Double(frame.height),
            visibleWidthPoints: Double(visible.width),
            visibleHeightPoints: Double(visible.height)
        )
    }

    static func capabilities(for window: NSWindow) -> Result<DisplayCapabilities, DisplayQueryError> {
        guard let screen = window.screen else {
            return .failure(.noDisplayTarget)
        }
        return capabilities(for: screen)
    }

    static func capabilities(
        forDisplayIdentifier identifier: UInt32
    ) -> Result<DisplayCapabilities, DisplayQueryError> {
        guard identifier != 0 else {
            return .failure(.invalidArgument)
        }
        guard let screen = NSScreen.screens.first(where: {
            displayIdentifier(for: $0) == identifier
        }) else {
            return .failure(.noDisplayTarget)
        }
        return capabilities(for: screen)
    }

    static func capabilities(
        forWindowNumber number: Int64
    ) -> Result<DisplayCapabilities, DisplayQueryError> {
        guard number > 0 else {
            return .failure(.invalidArgument)
        }
        guard let application = NSApp else {
            return .failure(.noDisplayTarget)
        }
        guard let window = application.window(withWindowNumber: Int(number)) else {
            return .failure(.noDisplayTarget)
        }
        return capabilities(for: window)
    }

    private static func displayIdentifier(for screen: NSScreen) -> UInt32? {
        guard let number = screen.deviceDescription[
            NSDeviceDescriptionKey("NSScreenNumber")
        ] as? NSNumber else {
            return nil
        }
        let raw = number.int64Value
        guard raw > 0, raw <= Int64(UInt32.max) else {
            return nil
        }
        return UInt32(raw)
    }
}
