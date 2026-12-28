import Foundation

struct ReviewLineCounts: Sendable {
    let additions, deletions: Int
    let grouped: Bool

    var label: String {
        (grouped ? "Grouped replacement · " : "") + "+\(additions) −\(deletions)"
    }
}

struct ReviewExcerpt: Sendable {
    struct Line: Sendable {
        let before, after: Int?
        let text, ending: String
    }

    let index: Int64
    let lines: [Line]
}

struct ReviewSummary {
    private(set) var counts: [Int64: ReviewLineCounts] = [:]
    private(set) var excerpt: ReviewExcerpt?

    mutating func record(_ result: (ReviewLineCounts, ReviewExcerpt?), at index: Int64) {
        counts[index] = result.0
        if excerpt == nil { excerpt = result.1 }
    }

    func total(changed: Int) -> String {
        guard changed > 0 else { return "No changed lines" }
        guard !counts.isEmpty else { return "Line counts unavailable" }
        let exact = counts.values.filter { !$0.grouped }
        let grouped = counts.count - exact.count
        let added = exact.reduce(0) { $0 + $1.additions }
        let deleted = exact.reduce(0) { $0 + $1.deletions }
        let totals = "Lines · \(added) added · \(deleted) deleted"
        if exact.count == changed { return totals }
        let scope = exact.isEmpty ? "No exact line counts" : "Partial · \(totals) for \(exact.count) of \(changed) files"
        return grouped == 0 ? scope : scope + " · \(grouped) with grouped edits"
    }
}

struct ReviewChecks {
    enum Outcome: String, CaseIterable {
        case failed, incomplete, unavailable, passed
    }

    let rows: [(name: String, outcome: Outcome)]
    let empty: String

    var summary: String {
        guard !rows.isEmpty else { return empty }
        return Outcome.allCases.compactMap { outcome in
            let count = rows.filter { $0.outcome == outcome }.count
            return count == 0 ? nil : "\(count) \(outcome.rawValue)"
        }.joined(separator: " · ")
    }

    @MainActor init(_ context: DecisionContext) {
        if context.single {
            let run = context.run
            guard context.boundResult, case .array(let ids) = run["selected_check_ids"],
                  case .array(let checks) = run["checks"], ids.allSatisfy(\.present),
                  Set(ids.map(\.text)).count == ids.count, checks.allSatisfy({ ids.contains($0["check_id"]) }) else {
                rows = []
                empty = "Check evidence unavailable"
                return
            }
            empty = "No checks selected"
            rows = ids.map { id in
                let matches = checks.filter { $0["check_id"] == id }
                guard matches.count == 1, let check = matches.first else { return (id.text, .unavailable) }
                let name = check["check_key"].present ? check["check_key"].text : id.text
                return (name, Self.singleOutcome(check, context: context))
            }
        } else {
            empty = "Required check evidence unavailable"
            let checks = context.state["trip_checks"].items.filter { $0["project_id"] == context.project["id"] }
            let selected = context.matching("trip_task_verification")
            let groups = Dictionary(grouping: selected) { $0["check_id"].text }
            rows = selected.map { selection in
                let id = selection["check_id"]
                let label = checks.first { $0["id"] == id }?["check_key"].text ?? ""
                let name = label.isEmpty ? (id.present ? id.text : "Selected check") : label
                guard id.present, groups[id.text]?.count == 1 else { return (name, .unavailable) }
                return (name, Self.tripOutcome(selection, context: context))
            }
        }
    }

    @MainActor private static func singleOutcome(_ check: J, context: DecisionContext) -> Outcome {
        let status = check["latest_run_status"]
        if status.oneOf("running", "launch_reserved", "not_started", "reconciled_interrupted") ||
            (check.fields["latest_run_status"] == J.null && check["latest_run_id"].isNull) {
            return .incomplete
        }
        guard status == "finished", check["latest_run_id"].present else { return .unavailable }
        // The service binds this result to the selection even when the recent run list has rolled off.
        let receipt = context.state.row("checks", check["latest_run_id"].text)
        if !receipt.isNull {
            guard receipt["attempt_id"] == context.attempt["id"], receipt["check_id"] == check["check_id"],
                  receipt["candidate_hash"] == context.attempt["candidate_hash"],
                  receipt["selected_check_revision"] == context.run["result"]["selected_check_revision"],
                  receipt["status"] == "finished" else { return .unavailable }
        }
        if context.singlePass(check) {
            return receipt.isNull || passedCheck(receipt, context.attempt["candidate_hash"]) ? .passed : .unavailable
        }
        if check["latest_run_passed"] == false, receipt.isNull || (receipt["exit_code"].number ?? 0) != 0 {
            return .failed
        }
        return .unavailable
    }

    @MainActor private static func tripOutcome(_ selection: J, context: DecisionContext) -> Outcome {
        guard selection["candidate_hash"] == context.attempt["candidate_hash"],
              selection["selected_revision"].number != nil,
              selection["selected_revision"] == context.attempt["selected_checks_revision"] else { return .unavailable }
        if selection.fields["latest_run"] == J.null { return .incomplete }
        let run = context.selectedRun(selection)
        guard run["candidate_hash"] == selection["candidate_hash"],
              run.fields["attempt_id"] == nil || run["attempt_id"] == context.attempt["id"],
              run.fields["check_id"] == nil || run["check_id"] == selection["check_id"],
              run.fields["selected_check_revision"] == nil || run["selected_check_revision"] == selection["selected_revision"]
        else { return .unavailable }
        if run["id"].present, run["settled"].flag, run["passed"].flag, run["inputs_hash"].present,
           context.currentPass(selection) { return .passed }
        if run["status"] == "finished", run["settled"].flag, run["freshness_state"] == "failed",
           let code = run["exit_code"].number, code != 0 { return .failed }
        if run["never_started"].flag || run["status"].oneOf("running", "launch_reserved", "reconciled_interrupted") {
            return .incomplete
        }
        return .unavailable
    }
}
