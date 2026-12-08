#if DEBUG
import Foundation
import Testing
import IskraCore
@testable import IskraFeatures

struct IskraXNativeSearchStateTests {
    @Test("A response to an earlier search cannot repopulate the same text after it was cleared")
    func rejectsOldQuery() throws {
        var state = IskraXNativeSearchState()
        state.text = "  sample  "
        let earlier = try #require(state.request)
        #expect(earlier.query == "sample")
        state.text = ""
        #expect(state.request == nil)
        state.text = "  sample  "
        let current = try #require(state.request)
        state.finish(.failure, for: earlier)
        #expect(state.result == nil)
        state.finish(.matches([]), for: current)
        #expect(state.result == .matches([]))
    }

    @Test("A message change clears old search results and requires a new projection")
    func invalidatesAfterMutation() throws {
        var state = IskraXNativeSearchState()
        state.text = "removed"
        let request = try #require(state.request)
        let hit = try JSONDecoder().decode(IskraXNativeSearchState.Hit.self, from: Data("""
        {"room":"conversation","message":"old-event","text":"removed"}
        """.utf8))
        state.finish(.matches([hit]), for: request)
        #expect(state.result == .matches([hit]))
        state.invalidate()
        #expect(state.result == nil)
        state.finish(.matches([hit]), for: request)
        #expect(state.result == nil)
    }
}
#endif
