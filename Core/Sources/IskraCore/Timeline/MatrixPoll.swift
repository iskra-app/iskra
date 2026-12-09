import MatrixRustSDK

extension Poll {
    /// Builds one out of the SDK's tally. `votes` is answer ID → the people who chose it.
    init(question: String,
         kind: PollKind,
         maxSelections: UInt64,
         answers: [PollAnswer],
         votes: [String: [String]],
         isEnded: Bool,
         ownUserID: String) {
        let known = Set(answers.map(\.id))
        let counted = votes.filter { known.contains($0.key) }
        let voters = Set(counted.values.flatMap { $0 }).count
        let most = isEnded ? (counted.values.map(\.count).max() ?? 0) : 0

        self.init(question: question,
                  answers: answers.map { answer in
                      let people = counted[answer.id] ?? []
                      return Answer(id: answer.id,
                                    text: answer.text,
                                    votes: people.count,
                                    isChosen: people.contains(ownUserID),
                                    isWinner: most > 0 && people.count == most)
                  },
                  maxSelections: Int(clamping: maxSelections),
                  isDisclosed: kind == .disclosed,
                  isEnded: isEnded,
                  voters: voters)
    }
}
