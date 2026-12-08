#if DEBUG
import Foundation
import IskraCore

struct IskraXNativeSearchState {
    typealias Hit = IskraXNativeConversationClient.Snapshot.SearchHit

    struct Request: Equatable {
        let query: String
        fileprivate let generation: UInt64
    }

    enum Result: Equatable {
        case matches([Hit])
        case failure
    }

    var text = "" {
        didSet {
            if oldValue != text { invalidate() }
        }
    }
    private(set) var result: Result?
    private var generation: UInt64 = 0

    var request: Request? {
        let query = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !query.isEmpty else { return nil }
        return Request(query: query, generation: generation)
    }

    mutating func invalidate() {
        generation &+= 1
        result = nil
    }

    mutating func finish(_ result: Result, for request: Request) {
        guard self.request == request else { return }
        self.result = result
    }
}
#endif
