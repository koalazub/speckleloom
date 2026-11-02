import PropheseeAppKitContract

enum TerminationDecision: Equatable {
    case cancel
    case approve
    case deferred

    init(reply: Int32) {
        switch reply {
        case PROPHESEE_APPKIT_TERMINATION_CANCEL:
            self = .cancel
        case PROPHESEE_APPKIT_TERMINATION_APPROVE:
            self = .approve
        case PROPHESEE_APPKIT_TERMINATION_DEFER:
            self = .deferred
        default:
            self = .cancel
        }
    }

    var code: Int32 {
        switch self {
        case .cancel:
            PROPHESEE_APPKIT_TERMINATION_CANCEL
        case .approve:
            PROPHESEE_APPKIT_TERMINATION_APPROVE
        case .deferred:
            PROPHESEE_APPKIT_TERMINATION_DEFER
        }
    }
}
