import SwiftUI
#if !ISKRA_X_STANDALONE
import IskraCore
#endif
import IskraDesign

/// The window that writes a poll: a question, two answers to start with and more as they are
/// typed, and two switches.
///
/// A new empty answer appears under the last one as soon as that one has words in it, the way
/// Telegram's does — so there is no "Add" button to find for the common case, and the button that
/// remains is for the reader who wants to add one before typing.
struct PollComposer: View {
    let onSend: (PollDraft) async throws -> Void
    let onBack: () -> Void

    @State private var draft = PollDraft()
    @State private var isSending = false
    @State private var failed = false
    @FocusState private var focus: Field?

    private enum Field: Hashable {
        case question
        case answer(Int)
    }

    var body: some View {
        AttachPanelChrome(onBack: onBack) {
            VStack(spacing: 0) {
                Text(Strings.Poll.newTitle)
                    .font(.headline)
                    .padding(.top, Theme.Spacing.roomy)
                    .padding(.bottom, Theme.Spacing.close)

                Form {
                    Section {
                        TextField(String(app: Strings.Poll.questionPlaceholder), text: $draft.question, axis: .vertical)
                            .focused($focus, equals: .question)
                    } header: {
                        Text(Strings.Poll.question)
                    }
                    .sheetRowBackground()

                    Section {
                        ForEach(draft.answers.indices, id: \.self) { index in
                            HStack {
                                TextField(String(app: Strings.Poll.answerPlaceholder),
                                          text: answer(at: index))
                                    .focused($focus, equals: .answer(index))
                                    .submitLabel(.next)
                                    .onSubmit { focus = index + 1 < draft.answers.count ? .answer(index + 1) : nil }
                                if draft.answers.count > 2 {
                                    Button {
                                        remove(at: index)
                                    } label: {
                                        Image(systemName: "minus.circle.fill")
                                            .foregroundStyle(.secondary)
                                    }
                                    .buttonStyle(.plain)
                                    .accessibilityLabel(Text(Strings.Poll.removeAnswer))
                                }
                            }
                        }
                        if draft.answers.count < PollDraft.maxAnswers {
                            Button {
                                draft.answers.append("")
                                focus = .answer(draft.answers.count - 1)
                            } label: {
                                Label { Text(Strings.Poll.addAnswer) } icon: { Image(systemName: "plus") }
                            }
                        }
                    } header: {
                        Text(Strings.Poll.answers)
                    }
                    .sheetRowBackground()

                    Section {
                        Toggle(String(app: Strings.Poll.allowMultiple), isOn: $draft.isMultipleChoice)
                        Toggle(String(app: Strings.Poll.anonymous), isOn: $draft.isAnonymous)
                    } header: {
                        Text(Strings.Poll.settings)
                    } footer: {
                        if draft.isAnonymous { Text(Strings.Poll.anonymousFooter) }
                    }
                    .sheetRowBackground()
                }
                .formStyle(.groupedRows)
                .scrollContentBackground(.hidden)
                .scrollDismissesKeyboard(.interactively)
                // So that the last switch can be scrolled clear of the buttons floating over it.
                .contentMargins(.bottom, AttachPanelChrome<EmptyView, EmptyView, EmptyView>.buttonClearance, for: .scrollContent)
                .environment(\.formPage, Color.sheetPage)
            }
            // The ground of the "New chat" and QR sheets: this window is the same kind of thing as
            // them, a form standing on its own over the room.
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color.sheetPage)
        } action: {
            AttachPanelAction(label: Strings.Poll.send,
                              isPrimary: true,
                              isEnabled: draft.canSend && !isSending) {
                Task { await send() }
            }
        }
        .alert(String(app: Strings.Problem.title), isPresented: $failed) {
            Button(String(app: Strings.Problem.ok), role: .cancel) {}
        }
    }

    /// A binding to one answer that grows the list: typing into the last one brings a fresh empty
    /// one under it, up to the limit.
    private func answer(at index: Int) -> Binding<String> {
        Binding {
            draft.answers.indices.contains(index) ? draft.answers[index] : ""
        } set: { text in
            guard draft.answers.indices.contains(index) else { return }
            draft.answers[index] = text
            if index == draft.answers.count - 1, !text.isEmpty, draft.answers.count < PollDraft.maxAnswers {
                draft.answers.append("")
            }
        }
    }

    private func remove(at index: Int) {
        guard draft.answers.indices.contains(index), draft.answers.count > 2 else { return }
        draft.answers.remove(at: index)
        focus = nil
    }

    private func send() async {
        guard draft.canSend, !isSending else { return }
        isSending = true
        defer { isSending = false }
        do { try await onSend(draft) }
        catch is CancellationError {}
        catch { failed = true }
    }
}

private extension View {
    /// The rows a sheet's form draws. A form in the room draws the room's, which on the sheet's
    /// ground are the same colour as the ground, and the rows disappear into it. A Mac form draws
    /// its rows from `formPage`, and has no such thing to ask for.
    @ViewBuilder
    func sheetRowBackground() -> some View {
        #if os(iOS)
        listRowBackground(Color.sheetRow)
        #else
        self
        #endif
    }
}
