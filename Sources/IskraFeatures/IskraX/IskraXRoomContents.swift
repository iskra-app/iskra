#if DEBUG || ISKRA_X_STANDALONE
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import IskraDesign
import SwiftUI
import UniformTypeIdentifiers

struct IskraXRoomContents {
    struct File: Identifiable {
        let id: String
        let name: String
        let sender: String
        let timestamp: Date?
    }

    var files: [RoomContentTab: [File]] = [:]
    var links: [LinkItem] = []

    init(lines: [IskraXGroupWire.Line], showsFiles: Bool) {
        for line in lines.reversed() where !line.deleted {
            let timestamp = line.timestampMs.map { Date(timeIntervalSince1970: Double($0) / 1_000) }
            if showsFiles, let attachment = line.attachment, attachment.sticker != true {
                let name = attachment.filename
                let type = UTType(filenameExtension: (name as NSString).pathExtension)
                let tab: RoomContentTab
                if type?.conforms(to: .audio) == true { tab = .voice }
                else if type?.conforms(to: .image) == true || type?.conforms(to: .movie) == true { tab = .media }
                else { tab = .files }
                files[tab, default: []].append(.init(id: line.id, name: name, sender: line.displayName,
                                                      timestamp: timestamp))
            }
            if let text = line.text {
                for url in MessageLinks.links(in: text) where ["http", "https"].contains(url.scheme?.lowercased()) {
                    links.append(LinkItem(id: line.id + "|" + url.absoluteString, url: url,
                                          context: text, timestamp: timestamp))
                }
            }
        }
    }

    func tabs(includesMembers: Bool) -> [RoomContentTab] {
        RoomContentTab.allCases.filter { tab in
            switch tab {
            case .members: includesMembers
            case .links: !links.isEmpty
            default: files[tab] != nil
            }
        }
    }
}

struct IskraXRoomContentSections<Members: View>: View {
    let contents: IskraXRoomContents
    let includesMembers: Bool
    let onOpenFile: (String) -> Void
    @ViewBuilder let members: Members

    @State private var selection = RoomContentTab.members

    var body: some View {
        let tabs = contents.tabs(includesMembers: includesMembers)
        if let tab = tabs.contains(selection) ? selection : tabs.first {
            Section {
                RoomContentPicker(tabs: tabs, selection: Binding(get: { tab }, set: { selection = $0 }))
                    .profileHeaderRow()
            }
            if tab == .members {
                members
            } else if tab == .links {
                Section { RoomLinkList(items: contents.links) }
            } else {
                Section {
                    ForEach(contents.files[tab] ?? []) { file in
                        Button { onOpenFile(file.id) } label: {
                            HStack(spacing: Theme.Spacing.normal) {
                                FileTypeTile(filename: file.name)
                                RoomContentRow.Labels(title: Text(verbatim: file.name),
                                    detail: Text(verbatim: file.sender), timestamp: file.timestamp)
                            }
                            .padding(.vertical, Theme.Spacing.tight)
                            .contentShape(.rect)
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
        }
    }
}
#endif
