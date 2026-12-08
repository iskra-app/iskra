#if DEBUG
import IskraCore

struct IskraXNativeDraft {
    typealias Stored = IskraXNativeConversationClient.RoomPreferences

    struct Input {
        let text: String
        fileprivate let generation: UInt64
    }

    struct Save {
        let base: Stored
        let text: String?
        fileprivate let generation: UInt64
    }

    private(set) var text = ""
    private var generation: UInt64 = 0
    private var blockedGeneration: UInt64?
    private(set) var stored: Stored?

    var isLoaded: Bool { stored != nil }
    var input: Input { Input(text: text, generation: generation) }

    var pendingSave: Save? {
        guard let stored, blockedGeneration != generation, !sameText(text, stored.draft ?? "") else { return nil }
        return Save(base: stored, text: text.isEmpty ? nil : text, generation: generation)
    }

    mutating func restore(_ stored: Stored) {
        guard self.stored == nil else { return }
        self.stored = stored
        if generation == 0 { text = stored.draft ?? "" }
    }

    mutating func replace(with value: String) {
        guard !sameText(text, value) else { return }
        text = value
        generation &+= 1
    }

    func isCurrent(_ input: Input) -> Bool {
        input.generation == generation && sameText(input.text, text)
    }

    mutating func clearAfterSend(_ sent: Input) {
        guard isCurrent(sent) else { return }
        if blockedGeneration == generation, let stored {
            replace(with: stored.draft ?? "")
        } else {
            replace(with: "")
        }
    }

    mutating func saved(_ result: Stored) {
        guard result.revision >= (stored?.revision ?? 0) else { return }
        stored = result
    }

    mutating func observePreferences(_ result: Stored) {
        guard let stored, result.revision > stored.revision else { return }
        let previous = stored.draft ?? ""
        let incoming = result.draft ?? ""
        if sameText(text, previous) {
            replace(with: incoming)
        } else if !sameText(previous, incoming) && !sameText(text, incoming) {
            block()
        }
        self.stored = result
    }

    @discardableResult
    mutating func reconcile(_ result: Stored, for save: Save, mayRetry: Bool) -> Bool {
        guard result.revision >= (stored?.revision ?? 0) else { return false }
        stored = result
        // A non-draft preference may advance the revision. An actual draft change
        // belongs to the other writer, so retain it and wait for fresh local input.
        guard !mayRetry || !sameText(save.base.draft ?? "", result.draft ?? "") else { return false }
        block()
        return !sameText(text, result.draft ?? "")
    }

    mutating func block() {
        blockedGeneration = generation
    }

    mutating func block(_ save: Save) {
        blockedGeneration = save.generation
    }

    private func sameText(_ left: String, _ right: String) -> Bool {
        left.utf8.elementsEqual(right.utf8)
    }
}
#endif
