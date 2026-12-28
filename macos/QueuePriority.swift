import Foundation

extension TaskAttention {
    func orderedQueue(_ entries: [QueueEntry]) -> [QueueEntry] {
        let groups = Dictionary(grouping: entries.enumerated(), by: { $0.element.group })
        return QueueGroup.allCases.flatMap { group -> [QueueEntry] in
            let rows = groups[group] ?? []
            switch group {
            case .needsYou:
                let ranked = rows.map { (offset: $0.offset, row: $0.element, rank: queueRank($0.element)) }
                let counts = rows.reduce(into: [String: Int]()) { $0[$1.element.taskID, default: 0] += 1 }
                var positions = [String: Int]()
                return ranked.sorted {
                    $0.rank == $1.rank ? $0.offset < $1.offset : $0.rank < $1.rank
                }.map { entry in
                    var row = entry.row
                    if entry.rank.requested != .distantFuture { row.requestDate = entry.rank.requested }
                    if !row.taskID.isEmpty, (counts[row.taskID] ?? 0) > 1 {
                        positions[row.taskID, default: 0] += 1
                        row.requestNumber = positions[row.taskID]
                    }
                    return row
                }
            case .running, .waiting:
                return rows.sorted {
                    let lhs = $0.element.ticket?.task["priority"].number ?? 0
                    let rhs = $1.element.ticket?.task["priority"].number ?? 0
                    return lhs == rhs ? $0.offset < $1.offset : lhs > rhs
                }.map { $0.element }
            case .done:
                return rows.sorted {
                    let lhs = $0.element.ticket?.lastActivity ?? .distantPast
                    let rhs = $1.element.ticket?.lastActivity ?? .distantPast
                    return lhs == rhs ? $0.offset < $1.offset : lhs > rhs
                }.map { $0.element }
            }
        }
    }

    private func queueRank(_ row: QueueEntry) -> TaskAttentionRank {
        let category: TaskAttentionRank.Category
        let requested: Date?
        switch row.focus {
        case .request:
            return rank(row.item, ticket: row.ticket)
        case .prompt:
            category = .decision
            requested = row.item["native_prompt"]["observed_at"].timestampDate
        case .serviceCheck, .reviewer:
            category = .decision
            requested = nil
        case .providerCheck:
            category = .recovery
            requested = nil
        case .folder:
            category = .compatibility
            requested = nil
        case .task, .list, .live:
            category = .blocked
            requested = row.ticket?.task["progress"]["waiting_since"].timestampDate
        }
        // Synthetic rows have no host target. A different request's wait on this task is not their age.
        let task = rank(.null, ticket: row.ticket)
        return TaskAttentionRank(category: category, serviceHold: false, priority: task.priority,
                                 dependents: task.dependents, requested: requested ?? .distantFuture)
    }
}
