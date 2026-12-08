#if DEBUG
import Foundation
import IskraCore
import Testing
@testable import IskraFeatures

struct IskraXNativeDraftTests {
    private func stored(_ revision: UInt32, _ text: String?) throws -> IskraXNativeDraft.Stored {
        let values: [String: Any] = ["room": "room", "revision": revision, "draft": text.map { $0 as Any } ?? NSNull(),
                                     "archived": false, "marked_unread": false]
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try decoder.decode(IskraXNativeDraft.Stored.self, from: JSONSerialization.data(withJSONObject: values))
    }

    @Test("Restoring a stored draft never replaces live input")
    func restore() throws {
        var restored = IskraXNativeDraft()
        restored.restore(try stored(3, "   Draft\n"))
        #expect(restored.text == "   Draft\n")
        #expect(restored.pendingSave == nil)

        var typed = IskraXNativeDraft()
        typed.replace(with: "local typing")
        typed.restore(try stored(3, "previous saved draft"))
        #expect(typed.text == "local typing")
        #expect(typed.pendingSave?.base.revision == 3)
        #expect(typed.pendingSave?.text == "local typing")
    }

    @Test("Completion of an older write and send preserves newer input")
    func completionPreservesNewInput() throws {
        var draft = IskraXNativeDraft()
        draft.restore(try stored(0, nil))
        draft.replace(with: "Café")
        let sent = draft.input
        draft.replace(with: "Cafe\u{301}")
        draft.saved(try stored(1, "Café"))
        draft.clearAfterSend(sent)
        #expect(!draft.isCurrent(sent))
        #expect(draft.pendingSave?.text?.utf8.elementsEqual("Cafe\u{301}".utf8) == true)
        #expect(draft.pendingSave?.base.revision == 1)

        draft.replace(with: "Café")
        draft.clearAfterSend(sent)
        #expect(draft.text == "Café")

        draft.clearAfterSend(draft.input)
        let clear = try #require(draft.pendingSave)
        #expect(clear.text == nil)
        #expect(clear.base.revision == 1)
    }

    @Test("A conflict preserves both inputs and rebases only when stored draft bytes stayed the same")
    func conflicts() throws {
        var draft = IskraXNativeDraft()
        draft.restore(try stored(1, "saved"))
        draft.replace(with: "typing")
        let first = try #require(draft.pendingSave)
        let canRebase = draft.reconcile(try stored(2, "saved"), for: first, mayRetry: true)
        #expect(!canRebase)
        let retry = try #require(draft.pendingSave)
        #expect(retry.base.revision == 2)

        let conflicted = draft.reconcile(try stored(3, "other writer"), for: retry, mayRetry: true)
        #expect(conflicted)
        #expect(draft.text == "typing")
        #expect(draft.pendingSave == nil)
        draft.clearAfterSend(draft.input)
        #expect(draft.text == "other writer")
        #expect(draft.pendingSave == nil)
    }
}
#endif
