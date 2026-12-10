#if DEBUG && os(macOS)
import AppKit
import IskraCore

/// `Iskra --probe-resize`: opens the first chat and drags the window's width back and forth, the
/// way a hand on its edge would, then puts the window back and quits — "survived" on the console,
/// or a crash report if it did not.
///
/// It exists because the layout loops that end a Mac app (`_postWindowNeedsUpdateConstraints`)
/// only happen with a real conversation on screen and a window being resized, and nobody can be
/// asked to drag a window fifty times to see whether a change fixed one.
@MainActor
enum ResizeProbe {
    static var isRequested: Bool { CommandLine.arguments.contains("--probe-resize") }

    /// Steps of the drag, how far each goes, and how long each frame is given.
    private static let passes = 4
    private static let step: CGFloat = 12
    private static let reach: CGFloat = 600

    static func run(rooms: () -> [RoomSummary], open: (String) -> Void, column: InfoColumn) async {
        // Unbuffered: piped, stdout is held back in a buffer, and a crash takes the buffer with it —
        // which is exactly when knowing how far it got matters.
        setvbuf(stdout, nil, _IONBF, 0)
        // `light` / `dark`: the app in that appearance, whatever the system's is.
        if CommandLine.arguments.contains("light") { NSApp.appearance = NSAppearance(named: .aqua) }
        if CommandLine.arguments.contains("dark") { NSApp.appearance = NSAppearance(named: .darkAqua) }
        // `closed` measures with the info column shut, `open` with it open; whatever the user left
        // is put back before every way out — `exit` runs no `defer`.
        let wasOpen = column.isOpen
        if CommandLine.arguments.contains("open") { column.isOpen = true }
        func leave(_ code: Int32) -> Never {
            column.isOpen = wasOpen
            // Written to disk before the process goes, or the user's choice is lost with it.
            UserDefaults.standard.synchronize()
            fflush(stdout)
            exit(code)
        }
        print("resize probe: waiting for the room list")
        for _ in 0..<60 where rooms().isEmpty {
            try? await Task.sleep(for: .milliseconds(250))
        }
        // Not an invitation, which comes first in the list and does not open a chat.
        guard let first = rooms().first(where: { !$0.isInvitation }) else {
            print("resize probe: no rooms")
            leave(1)
        }
        guard let window = NSApp.windows.first(where: { $0.isVisible && $0.canBecomeMain }) else {
            print("resize probe: no window")
            leave(1)
        }
        // `heights`: every view taller than 300 points with its fitting height, from the window's
        // content down — which is where the title band was found counted three times
        // (`Theme.Size.columnMinimumHeight`).
        if CommandLine.arguments.contains("heights") {
            func walk(_ v: NSView, _ depth: Int) {
                guard depth < 14 else { return }
                let f = v.fittingSize
                if f.height > 300 { print("heights probe: \(String(repeating: " ", count: depth))\(type(of: v)) fitting \(Int(f.width))×\(Int(f.height)) frame \(Int(v.frame.height))") }
                v.subviews.forEach { walk($0, depth + 1) }
            }
            walk(window.contentView!, 0)
        }
        print("resize probe: empty, least \(Int(window.minSize.width))×\(Int(window.minSize.height)), content \(Int(window.contentMinSize.width))×\(Int(window.contentMinSize.height))")
        // Wide enough for anything before a chat opens, so that measuring the column cannot start the
        // very loop that is being measured.
        // `narrow`: the opposite — as narrow as the window goes before the chat opens, which is
        // what opening the column into a small window looks like.
        var wide = window.frame
        wide.size.width = CommandLine.arguments.contains("narrow") ? 0 : max(wide.width, 2000)
        window.setFrame(wide, display: true)
        try? await Task.sleep(for: .milliseconds(500))
        // `empty` leaves the column with no chat in it.
        if !CommandLine.arguments.contains("empty") {
            open(first.id)
            try? await Task.sleep(for: .seconds(3))
            if CommandLine.arguments.contains("closed") { column.isOpen = false }
            try? await Task.sleep(for: .seconds(1))
            print("resize probe: chat, least \(Int(window.minSize.width))×\(Int(window.minSize.height)), content \(Int(window.contentMinSize.width))×\(Int(window.contentMinSize.height))")
        }
        // `toggle`: shut the open column and open it again, and say what the window's width did —
        // it must not move.
        if CommandLine.arguments.contains("toggle") {
            try? await Task.sleep(for: .seconds(1))
            print("toggle probe: open, window \(Int(window.frame.width)), presented \(column.isPresented)")
            column.isOpen = false
            try? await Task.sleep(for: .seconds(2))
            print("toggle probe: closed, window \(Int(window.frame.width))")
            column.open()
            try? await Task.sleep(for: .seconds(2))
            print("toggle probe: reopened, window \(Int(window.frame.width)), presented \(column.isPresented)")
            leave(0)
        }
        // `settings`: the room list opens settings by itself a moment after launch (`RoomListView`);
        // say where it went and what the window's least size is with it there.
        if CommandLine.arguments.contains("settings") {
            try? await Task.sleep(for: .seconds(6))
            for split in splitViews(in: window.contentView) {
                print("settings probe: columns \(split.arrangedSubviews.map { Int($0.frame.width) })")
            }
            print("settings probe: least \(Int(window.minSize.width))×\(Int(window.minSize.height)), content \(Int(window.contentMinSize.width))×\(Int(window.contentMinSize.height))")
            snapshot(window)
            leave(0)
        }
        // `switch`: with the column open, go to the second chat and say whether the column stayed
        // open and whose info it holds now — it must be the second chat's.
        if CommandLine.arguments.contains("switch") {
            let firstOwner = column.owner
            print("switch probe: first, open \(column.isOpen), presented \(column.isPresented)")
            guard rooms().count > 1 else {
                print("switch probe: only one room")
                leave(1)
            }
            open(rooms().filter { !$0.isInvitation }[1].id)
            try? await Task.sleep(for: .seconds(2))
            let moved = column.owner != nil && column.owner != firstOwner
            print("switch probe: second, open \(column.isOpen), presented \(column.isPresented), new info \(moved)")
            if CommandLine.arguments.contains("cache") { snapshot(window) }
            leave(column.isPresented && moved ? 0 : 1)
        }
        if CommandLine.arguments.contains("snapshot") {
            try? await Task.sleep(for: .seconds(2))
            snapshot(window)
            leave(0)
        }
        if CommandLine.arguments.contains("toolbar") {
            try? await Task.sleep(for: .seconds(2))
            reportToolbar(of: window)
            leave(0)
        }
        let original = window.frame
        // At its narrowest, how wide each column is — which of them holds the window open.
        resize(window, to: 0, from: original)
        try? await Task.sleep(for: .milliseconds(500))
        for split in splitViews(in: window.contentView) {
            let widths = split.arrangedSubviews.map { Int($0.frame.width) }
            print("resize probe: at narrowest \(Int(window.frame.width)), columns \(widths)")
        }
        window.setFrame(original, display: true)
        await frame()
        let narrowest = window.minSize.width
        var steps = 0
        var samples: [Double] = []
        let clock = ContinuousClock()
        // Said the way a hand on the edge says it, so what listens for a live resize hears one.
        NotificationCenter.default.post(name: NSWindow.willStartLiveResizeNotification, object: window)
        for pass in 0..<passes {
            print("resize probe: pass \(pass + 1)")
            var width = original.width
            // Narrower to the least the window allows, then wider, then back.
            while width > narrowest {
                width -= step
                let stepStart = clock.now
                resize(window, to: width, from: original); steps += 1
                window.displayIfNeeded()
                samples.append((clock.now - stepStart) / .milliseconds(1))
                await frame()
            }
            while width < original.width + reach {
                width += step
                let stepStart = clock.now
                resize(window, to: width, from: original); steps += 1
                window.displayIfNeeded()
                samples.append((clock.now - stepStart) / .milliseconds(1))
                await frame()
            }
        }
        window.setFrame(original, display: true)
        try? await Task.sleep(for: .milliseconds(500))
        NotificationCenter.default.post(name: NSWindow.didEndLiveResizeNotification, object: window)
        let sorted = samples.sorted()
        if let worst = sorted.last {
            let p95 = sorted[Int(ceil(Double(sorted.count) * 0.95)) - 1]
            print(String(format: "resize probe: layout p50 %.2f ms, p95 %.2f ms, worst %.2f ms",
                         sorted[(sorted.count - 1) / 2], p95, worst))
        }
        print("resize probe: survived \(steps) steps")
        leave(0)
    }

    private static func resize(_ window: NSWindow, to width: CGFloat, from original: NSRect) {
        var frame = window.frame
        frame.size.width = width
        frame.origin.x = original.origin.x
        window.setFrame(frame, display: true)
    }

    /// `toolbar`: where each toolbar button stands, against where the columns are — whether the
    /// info column's buttons are over the column or over the conversation.
    private static func reportToolbar(of window: NSWindow) {
        for split in splitViews(in: window.contentView) {
            let edges = split.arrangedSubviews.map { view in
                let frame = view.convert(view.bounds, to: nil)
                return "\(Int(frame.minX))…\(Int(frame.maxX))"
            }
            print("toolbar probe: columns \(edges)")
        }
        print("toolbar probe: window \(Int(window.frame.width)), \(splitViews(in: window.contentView).count) split views")
        for item in window.toolbar?.items ?? [] {
            var place = "no view"
            if let view = item.view, view.window != nil {
                let frame = view.convert(view.bounds, to: nil)
                place = "\(Int(frame.minX))…\(Int(frame.maxX))"
            }
            print("toolbar probe: item \(item.itemIdentifier.rawValue) [\(item.label)] \(place)")
        }
        guard let frameView = window.contentView?.superview else { return }
        for button in buttons(in: frameView) {
            let frame = button.convert(button.bounds, to: nil)
            let name = button.accessibilityLabel() ?? button.toolTip ?? (button as? NSButton)?.title ?? "?"
            print("toolbar probe: button \(name) at \(Int(frame.minX))…\(Int(frame.maxX)), y \(Int(frame.minY))")
        }
    }

    private static func buttons(in view: NSView) -> [NSView] {
        let own: [NSView] = (view is NSButton || view.accessibilityRole() == .button) && view.frame.height < 60 ? [view] : []
        return own + view.subviews.flatMap { buttons(in: $0) }
    }

    /// `snapshot`: the window as drawn, to a PNG in the temporary directory — a picture of the
    /// screen for whoever cannot see it, and nothing a screen-recording permission is needed for.
    private static func snapshot(_ window: NSWindow) {
        guard let view = window.contentView?.superview ?? window.contentView, let layer = view.layer else {
            print("snapshot probe: no layer")
            return
        }
        // `cache`: AppKit's own drawing of the view tree, which reaches the lists that a layer
        // render leaves blank.
        if CommandLine.arguments.contains("cache"),
           let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) {
            view.cacheDisplay(in: view.bounds, to: rep)
            if let jpeg = rep.representation(using: .jpeg, properties: [.compressionFactor: 0.6]) {
                print("snapshot probe: BEGIN")
                print(jpeg.base64EncodedString())
                print("snapshot probe: END")
            }
            return
        }
        let scale = window.backingScaleFactor
        let size = view.bounds.size
        guard let context = CGContext(data: nil, width: Int(size.width * scale), height: Int(size.height * scale),
                                      bitsPerComponent: 8, bytesPerRow: 0,
                                      space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return }
        context.scaleBy(x: scale, y: scale)
        layer.presentation()?.render(in: context) ?? layer.render(in: context)
        guard let image = context.makeImage() else { return }
        // Out through the console, as base64: the sandbox keeps the app's own files from whoever
        // is reading the console.
        let rep = NSBitmapImageRep(cgImage: image)
        guard let jpeg = rep.representation(using: .jpeg, properties: [.compressionFactor: 0.6]) else { return }
        print("snapshot probe: BEGIN")
        print(jpeg.base64EncodedString())
        print("snapshot probe: END")
    }

    private static func splitViews(in view: NSView?) -> [NSSplitView] {
        guard let view else { return [] }
        let own = (view as? NSSplitView).map { [$0] } ?? []
        return own + view.subviews.flatMap { splitViews(in: $0) }
    }

    private static func frame() async {
        try? await Task.sleep(for: .milliseconds(16))
    }
}
#endif
