enum ApplicationCommand: Equatable, Sendable {
    case lookup(BundleIdentifier)
    case quit(BundleIdentifier)
    case waitExit([Int32])

    init(arguments: [String]) throws(ApplicationControlError) {
        guard let head = arguments.first else {
            throw .invalidCommandShape
        }
        switch head {
        case "lookup":
            guard arguments.count == 2 else {
                throw .invalidCommandShape
            }
            self = .lookup(try BundleIdentifier(validating: arguments[1]))
        case "quit":
            guard arguments.count == 2 else {
                throw .invalidCommandShape
            }
            self = .quit(try BundleIdentifier(validating: arguments[1]))
        case "wait-exit":
            guard arguments.count >= 2 else {
                throw .invalidCommandShape
            }
            var pids: [Int32] = []
            for argument in arguments.dropFirst() {
                guard let pid = Int32(argument), pid > 0 else {
                    throw .invalidCommandShape
                }
                pids.append(pid)
            }
            self = .waitExit(pids)
        default:
            throw .invalidCommandShape
        }
    }
}
