import Foundation

struct EvidenceResult: Identifiable, Equatable {
    let identity: DesktopIdentity
    let projectID, repository, taskID, attemptID, snapshotID, resultID, candidate: String
    let version, revision: Int64
    let publishedAt: Date?
    let criteria: [String]
    let requestOnly: Bool

    // A service restart changes the incarnation and acceptance changes the task
    // version. Keep both in the live selection, outside the saved result key.
    var id: String {
        let fields = [identity.instanceKey, projectID, repository, taskID, attemptID, snapshotID, resultID, candidate,
                      String(revision), requestOnly ? "request" : "criteria"] + criteria
        return desktopDigest(fields.map { "\($0.utf8.count):\($0)" }.joined())
    }

    @MainActor static func current(_ context: DecisionContext) -> Self? {
        let task = context.task, attempt = context.attempt
        guard let identity = context.identity, context.current, context.targetMatches,
              !context.model.readOnly, context.project.has("id", "repository_identity"), task["project_id"] == context.project["id"],
              !task.id.isEmpty, let version = context.version.number, !attempt.id.isEmpty, context.exactSnapshot,
              case .array(let criteria) = task["acceptance_criteria"], criteria.allSatisfy(\.present) else { return nil }
        // TRIP creates a separate accepted copy of the same frozen candidate.
        let snapshots = task["snapshots"].items.filter {
            $0["attempt_id"] == attempt["id"] && $0["kind"] == "candidate" &&
                $0["manifest_hash"] == attempt["candidate_hash"] && ($0["complete"] == 1 || $0["complete"].flag)
        }
        guard snapshots.count == 1, let snapshot = snapshots.first, !snapshot.id.isEmpty else { return nil }
        let result = context.run["result"]
        let publication = attempt["candidate_publication"]
        if context.single {
            guard context.boundResult, context.snapshot.id == snapshot.id,
                  result["acceptance_rows"].items.map({ Data($0["criterion"].text.utf8) }) == criteria.map({ Data($0.text.utf8) })
            else { return nil }
        } else {
            guard context.snapshot.id == snapshot.id || context.snapshot["kind"] == "accepted",
                  !publication.id.isEmpty, publication["snapshot_id"] == snapshot["id"] else { return nil }
        }
        let selection = context.single ? result["selected_check_revision"] : attempt["selected_checks_revision"]
        guard let revision = selection.number, revision >= 0 else { return nil }
        let request = task["description"].present ? task["description"].text : task["title"].text
        return Self(identity: identity, projectID: context.project.id, repository: context.project["repository_identity"].text,
                    taskID: task.id, attemptID: attempt.id,
                    snapshotID: snapshot.id, resultID: context.single ? result.id : publication.id,
                    candidate: attempt["candidate_hash"].text, version: version, revision: revision,
                    publishedAt: publication["completed_at"].timestampDate,
                    criteria: criteria.isEmpty ? [request] : criteria.map(\.text), requestOnly: criteria.isEmpty)
    }

    func regressionRequest(at index: Int, check: String?) -> String {
        let focus = check.map { "Review the project check “\($0)” for this behavior." }
            ?? "Identify the smallest check that exercises this behavior."
        return """
        Check for a regression after the fix. \(focus)
        Confirm the fix is in this workspace. Report the steps, expected and actual results. If the fix or required access is missing, stop and explain what’s needed.

        \(requestOnly ? "Request" : "Requirement \(index + 1)")
        \(criteria[index])

        Source task \(taskID) · Result \(resultID.prefix(12)) · Files \(candidate.prefix(12))
        """
    }

    @MainActor func checks(_ context: DecisionContext) -> [RequirementCheck] {
        let recent = context.state["checks"].items.filter {
            $0["attempt_id"].text == attemptID ||
                ($0["attempt_id"].present && $0["attempt_id"] == context.attempt["parent_attempt_id"])
        }
        if context.single {
            let run = context.run
            let project = context.state["workflow_execution"].items.first { $0["project_id"].text == projectID }
            let config = project?.row("configurations", run["execution_config_revision_id"].text) ?? .null
            var seen = Set<String>()
            return run["selected_check_ids"].items.compactMap { id in
                guard id.present, seen.insert(id.text).inserted else { return nil }
                let check = run["checks"].items.first { $0["check_id"] == id } ?? .null
                let definition = config.row("checks", id.text)
                let receipt = context.state.row("checks", check["latest_run_id"].text)
                // Older accepted receipts can fall outside the recent history window.
                // The host still verifies the receipt against the frozen selection.
                let valid = receipt.isNull || matches(receipt, check: id.text)
                let pass = valid && context.singlePass(check) && (receipt.isNull || passedCheck(receipt, .string(candidate)))
                return RequirementCheck(result: self, id: id.text, name: definition["check_key"].text,
                                        receiptID: valid ? check["latest_run_id"].text : "", receipt: valid ? receipt : .null,
                                        status: valid ? check["latest_run_status"].text : "unavailable",
                                        passed: pass, definition: definition, recent: recent)
            }
        }
        return context.matching("trip_task_verification").compactMap { selection in
            let id = selection["check_id"]
            guard id.present, selection["selected_revision"].number == revision,
                  selection["candidate_hash"].text == candidate else { return nil }
            let definition = context.state["trip_checks"].items.first {
                $0["project_id"].text == projectID && $0["id"] == id
            } ?? .null
            let latest = context.selectedRun(selection)
            let receipt = latest["candidate_hash"].text == candidate ? latest : J.null
            return RequirementCheck(result: self, id: id.text, name: definition["check_key"].text,
                                    receiptID: receipt.id, receipt: receipt, status: receipt["status"].text,
                                    passed: context.currentPass(selection), definition: definition, recent: recent)
        }
    }

    func matches(_ receipt: J, check: String) -> Bool {
        receipt["attempt_id"].text == attemptID && receipt["candidate_hash"].text == candidate &&
            receipt["selected_check_revision"].number == revision && receipt["check_id"].text == check
    }
}

struct RequirementCheck: Identifiable {
    let id, name, receiptID, outcome, history, date: String
    let requirements: [Int]
    let passed: Bool

    init(result: EvidenceResult, id: String, name: String, receiptID: String, receipt: J,
         status: String, passed: Bool, definition: J, recent: [J]) {
        self.id = id
        self.name = name.isEmpty ? "Selected check · " + id : name
        self.receiptID = receiptID
        self.passed = passed && !receiptID.isEmpty && status == "finished"
        date = receipt["created_at"].localTime
        if self.passed { outcome = "Passed" }
        else if status == "finished" && (receipt["exit_code"].number ?? 0) != 0 { outcome = "Failed" }
        else if status == "finished" { outcome = "No current pass" }
        else { outcome = status.isEmpty ? "No run for this result" : desktopWords(status).capitalized }

        let rows = receipt.isNull ? definition["acceptance_rows"] : receipt["acceptance_coverage"]
        let criteria = result.criteria.map { Data($0.utf8) }
        let coverage = Set(rows.items.filter(\.present).map { Data($0.text.utf8) })
        // Never infer coverage from a check name, a substring or an ambiguous duplicate.
        requirements = result.requestOnly ? [] : criteria.indices.filter { index in
            coverage.contains(criteria[index]) && criteria.firstIndex(of: criteria[index]) == criteria.lastIndex(of: criteria[index])
        }

        let previous = recent.first { row in
            guard row["check_id"].text == id, !row.id.isEmpty, row.id != receiptID else { return false }
            if receiptID.isEmpty { return !result.matches(row, check: id) }
            guard let current = receipt["created_at"].timestampDate, let earlier = row["created_at"].timestampDate else { return false }
            return earlier < current
        }
        if self.passed, let start = receipt["created_at"].timestampDate, let published = result.publishedAt,
           start < published {
            history = "Reused pass. The same files and check selection were saved again after this run."
        } else if let previous {
            let prefix = receiptID.isEmpty ? "Earlier run excluded. " : "Repeated check. "
            if previous["attempt_id"].text != result.attemptID {
                history = prefix + "The earlier run belongs to the previous attempt."
            } else if previous["candidate_hash"].text != result.candidate {
                history = prefix + "The result changed."
            } else if previous["selected_check_revision"].number != result.revision {
                history = prefix + "The check selection changed."
            } else if receipt["inputs_hash"].present && previous["inputs_hash"].present &&
                        receipt["inputs_hash"] != previous["inputs_hash"] {
                history = prefix + "The recorded inputs changed."
            } else if !passedCheck(previous, .string(result.candidate)) {
                history = prefix + "The earlier run has no current pass."
            } else {
                history = prefix + "The earlier run also passed. The reason for repeating it is unknown."
            }
        } else if self.passed {
            history = "The saved pass applies to this result and check selection. Reviewing it reuses that run."
        } else {
            history = "A pass must match this result and check selection."
        }
    }
}
