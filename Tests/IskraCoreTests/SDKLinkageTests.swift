import Testing
@testable import IskraCore

/// Check the revision returned by the linked binary, independently of the SwiftPM tag.
@Test func rustSDKIsLinkedAndCallable() {
    let revision = Iskra.sdkVersion
    let published = "9d1a09c7908597a9f5180804d3ebe147d0a7f0b3"
    #expect(revision.count >= 7 && published.hasPrefix(revision), "Loaded Matrix SDK \(revision)")
}
