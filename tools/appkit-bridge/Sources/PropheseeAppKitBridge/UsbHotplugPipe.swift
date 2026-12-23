import Darwin
import Foundation
import Synchronization

enum UsbHotplugPipeError: Error, Equatable, Sendable {
    case creationFailure(code: Int32)
    case configurationFailure(code: Int32)
    case writeFailure(code: Int32)
    case readFailure(code: Int32)
    case closeFailure(code: Int32)
    case closed
}

final class UsbHotplugPipe: Sendable {
    private struct State: Sendable {
        var readDescriptor: Int32?
        var writeDescriptor: Int32?
        var failure: UsbHotplugPipeError?
        var signalPending: Bool = false
    }

    private let state: Mutex<State>

    init() throws(UsbHotplugPipeError) {
        var descriptors: [Int32] = [-1, -1]
        let result = descriptors.withUnsafeMutableBufferPointer { buffer -> Int32 in
            guard let base = buffer.baseAddress else {
                return -1
            }
            return Darwin.pipe(base)
        }
        guard result == 0 else {
            throw .creationFailure(code: errno)
        }
        guard let readDescriptor = descriptors.first,
              let writeDescriptor = descriptors.dropFirst().first else {
            for descriptor in descriptors where descriptor >= 0 {
                _ = Darwin.close(descriptor)
            }
            throw .creationFailure(code: EIO)
        }
        guard Self.configure(readDescriptor) == 0,
              Self.configure(writeDescriptor) == 0 else {
            let code = errno
            _ = Darwin.close(readDescriptor)
            _ = Darwin.close(writeDescriptor)
            throw .configurationFailure(code: code)
        }
        state = Mutex(
            State(
                readDescriptor: readDescriptor,
                writeDescriptor: writeDescriptor,
                failure: nil
            )
        )
    }

    deinit {
        close()
    }

    func descriptor() -> Result<Int32, UsbHotplugPipeError> {
        state.withLock { state in
            if let failure = state.failure {
                return .failure(failure)
            }
            guard let readDescriptor = state.readDescriptor else {
                return .failure(.closed)
            }
            return .success(readDescriptor)
        }
    }

    func signal() {
        state.withLock { state in
            guard let writeDescriptor = state.writeDescriptor,
                  state.failure == nil,
                  !state.signalPending else {
                return
            }
            state.signalPending = true
            var byte: UInt8 = 1
            var attempts = 0
            while attempts < 2 {
                attempts += 1
                let result = withUnsafeBytes(of: &byte) { buffer -> Int32 in
                    guard let base = buffer.baseAddress else {
                        return -1
                    }
                    return Int32(clamping: Darwin.write(writeDescriptor, base, buffer.count))
                }
                if result == 1 {
                    return
                }
                if result < 0 {
                    let code = errno
                    if code == EINTR {
                        if attempts < 2 {
                            continue
                        }
                        state.failure = .writeFailure(code: code)
                        state.signalPending = false
                        return
                    }
                    if code == EAGAIN || code == EWOULDBLOCK {
                        return
                    }
                    state.failure = .writeFailure(code: code)
                    state.signalPending = false
                    return
                }
                state.failure = .writeFailure(code: EIO)
                state.signalPending = false
                return
            }
        }
    }

    func drain() -> Result<UInt32, UsbHotplugPipeError> {
        state.withLock { state in
            if let failure = state.failure {
                return .failure(failure)
            }
            guard let readDescriptor = state.readDescriptor else {
                return .failure(.closed)
            }
            var total: UInt32 = 0
            var interruptedReads = 0
            var buffer = [UInt8](repeating: 0, count: 64)
            while total < 4096 {
                let count = buffer.withUnsafeMutableBytes { rawBuffer -> Int in
                    guard let base = rawBuffer.baseAddress else {
                        return 0
                    }
                    return Darwin.read(readDescriptor, base, rawBuffer.count)
                }
                if count > 0 {
                    total += UInt32(count)
                    continue
                }
                if count == 0 {
                    break
                }
                let code = errno
                if code == EINTR {
                    interruptedReads += 1
                    if interruptedReads >= 8 {
                        state.failure = .readFailure(code: code)
                        return .failure(.readFailure(code: code))
                    }
                    continue
                }
                if code == EAGAIN || code == EWOULDBLOCK {
                    break
                }
                state.failure = .readFailure(code: code)
                return .failure(.readFailure(code: code))
            }
            state.signalPending = false
            return .success(total)
        }
    }

    func close() {
        state.withLock { state in
            if let readDescriptor = state.readDescriptor {
                if Darwin.close(readDescriptor) != 0, state.failure == nil {
                    state.failure = .closeFailure(code: errno)
                }
                state.readDescriptor = nil
            }
            if let writeDescriptor = state.writeDescriptor {
                if Darwin.close(writeDescriptor) != 0, state.failure == nil {
                    state.failure = .closeFailure(code: errno)
                }
                state.writeDescriptor = nil
            }
        }
    }

    private static func configure(_ descriptor: Int32) -> Int32 {
        let flags = fcntl(descriptor, F_GETFL, 0)
        guard flags >= 0 else {
            return -1
        }
        guard fcntl(descriptor, F_SETFL, flags | O_NONBLOCK) == 0 else {
            return -1
        }
        guard fcntl(descriptor, F_SETFD, FD_CLOEXEC) == 0 else {
            return -1
        }
        return 0
    }
}
