import Foundation

extension DesktopRequest {
    var isTargetReview: Bool { path == "/api/delivery/command" && kind == "target_review" }
    var stoppableTargetReview: Bool {
        isTargetReview && body?.stoppableDecision == true
    }

    // JSONDecoder can decode 1.0 as Int64. The target contract has only integer
    // numbers, including in echoed requests and their saved journal copies.
    static func targetReviewIntegers(_ bytes: Data) -> Bool {
        func valid(_ value: Any) -> Bool {
            if let object = value as? [String: Any] { return object.values.allSatisfy(valid) }
            if let list = value as? [Any] { return list.allSatisfy(valid) }
            guard let number = value as? NSNumber else { return true }
            return !["d", "f"].contains(String(cString: number.objCType))
        }
        guard let value = try? JSONSerialization.jsonObject(with: bytes) else { return false }
        return valid(value)
    }
}

private let reviewRoles = ["plan", "code", "final_review"]

private extension J {
    func keys(_ names: String...) -> Bool {
        fields.count == names.count && names.allSatisfy { fields[$0] != nil }
    }

    func list(_ limit: Int = .max, satisfying valid: (J) -> Bool) -> Bool {
        guard case .array(let rows) = self else { return false }
        return rows.count <= limit && rows.allSatisfy(valid)
    }

    func fits(_ limit: Int) -> Bool {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .withoutEscapingSlashes
        guard let data = try? encoder.encode(self) else { return false }
        return data.count <= limit
    }

    var boolean: Bool { self == true || self == false }
    var positive: Bool { (number ?? 0) > 0 }
    var countValue: Bool { (number ?? -1) >= 0 }
    var reviewIdentifier: Bool { deliveryIdentifier && !text.contains("/") && !text.contains("\\") }
    var operation: Bool {
        deliveryUUID && UUID(uuidString: text)?.uuidString.lowercased() == text &&
            text != "00000000-0000-0000-0000-000000000000"
    }
    var oid: Bool { text.utf8.count == 40 && validWorkspaceCommit && text.contains { $0 != "0" } }
    var scope: Bool {
        keys("project_id", "task_id", "task_version", "attempt_id") && self["task_version"].positive &&
            self["project_id"].reviewIdentifier && self["task_id"].reviewIdentifier &&
            (self["attempt_id"].isNull || self["attempt_id"].reviewIdentifier)
    }
    var replayKind: Bool { oneOf("unpublished", "replacement", "repair") }
    var reason: Bool {
        isNull || oneOf("review_setup", "wait_for_round", "pause_now", "close_pane", "resolve_request",
                        "refresh_comparison", "check_remote", "missing_history", "rewritten_history", "changed_inputs",
                        "unsupported_inputs", "input_too_large", "check_ownership", "review_conflicts", "review_scope",
                        "run_checks", "checks_failed", "verify_manually", "add_rounds", "raise_limit",
                        "review_replacement", "inspect_result", "check_status")
    }

    func validDecision(_ id: J) -> Bool {
        func prior(_ key: String) -> Bool { self[key].operation && self[key] != id }
        switch self["action"].text {
        case "compare": return keys("action", "live") && self["live"].boolean
        case "verify", "hold", "release_hold", "inspect_integration": return keys("action")
        case "stop": return keys("action", "stops_operation_id") && prior("stops_operation_id")
        case "approve": return keys("action", "verification_id", "manual") && prior("verification_id") && self["manual"].boolean
        case "cancel_link": return keys("action", "link_id") && prior("link_id")
        case "record_integration": return keys("action", "inspection_id") && prior("inspection_id")
        case "grant":
            let rounds = self["rounds"]
            return keys("action", "quote_version", "rounds") && self["quote_version"].positive &&
                rounds.keys("plan", "code", "final_review") && reviewRoles.allSatisfy { rounds[$0].countValue } &&
                reviewRoles.contains { rounds[$0].positive }
        case "set_limit":
            return keys("action", "quote_version", "delivery_cap") && self["quote_version"].positive && self["delivery_cap"].positive
        case "link":
            let revisions = self["revisions"].items
            return keys("action", "changed_scope", "replay", "revisions", "quote_version") &&
                self["changed_scope"].boolean && self["replay"].replayKind &&
                (self["quote_version"].isNull || self["quote_version"].positive) &&
                (1...64).contains(revisions.count) && revisions.allSatisfy(\.oid) && Set(revisions.map(\.text)).count == revisions.count
        default: return false
        }
    }
}

extension J {
    fileprivate var stoppableDecision: Bool { self["decision"]["action"].oneOf("compare", "verify", "inspect_integration") }

    var targetReviewScope: J {
        ["project_id": self["project_id"], "task_id": self["id"], "task_version": self["version"],
         "attempt_id": self["active_attempt"]["id"]]
    }

    func targetReviewQuery(lookup: J = .null) -> J {
        ["kind": "target_review", "target": self, "lookup_id": lookup]
    }

    var validTargetReviewQuery: Bool {
        keys("kind", "target", "lookup_id") && self["kind"] == "target_review" && self["target"].scope &&
            (self["lookup_id"].isNull || self["lookup_id"].operation) && fits(16 * 1024)
    }

    var validTargetReviewCommand: Bool {
        let id = self["operation_id"], proposal = self["proposal_id"]
        guard keys("kind", "target", "operation_id", "authorization", "proposal_id", "decision"),
              self["kind"] == "target_review", id.operation, self["authorization"].validWorkspaceKey,
              self["target"].scope, !self["target"]["attempt_id"].isNull,
              self["decision"].validDecision(id), fits(16 * 1024) else { return false }
        let version = self["decision"]["quote_version"]
        guard version.isNull || version == self["target"]["task_version"] else { return false }
        return proposal.isNull ? self["decision"]["action"].oneOf("compare", "stop") : proposal.operation && proposal != id
    }

    func targetReviewCommand(_ decision: J) -> J {
        ["kind": "target_review", "target": self["report"]["target"], "proposal_id": self["report"]["proposal_id"],
         "authorization": self["authorization"], "operation_id": .string(UUID().uuidString.lowercased()), "decision": decision]
    }

    func sameTargetReviewOwner(_ other: J) -> Bool {
        scope && other.scope && ["project_id", "task_id", "attempt_id"].allSatisfy {
            self[$0].text.utf8.elementsEqual(other[$0].text.utf8)
        }
    }

    func matchesTargetReviewView(_ request: J) -> Bool {
        let report = self["report"], target = report["target"], receipt = self["receipt"]
        let query = request.validTargetReviewQuery
        guard keys("kind", "authorization", "report", "receipt"), self["kind"] == "target_review",
              self["authorization"].validWorkspaceKey, target.sameTargetReviewOwner(request["target"]),
              report.validReport, query || request.validTargetReviewCommand else { return false }
        let result = target["task_version"]
        if query && result != request["target"]["task_version"] { return false }
        if receipt.isNull {
            return query && (request["lookup_id"].isNull || report["stage"] == "unavailable")
        }
        let prior = receipt["request"]
        guard receipt.keys("request", "state", "reason"), receipt["reason"].reason,
              receipt["state"].oneOf("pending", "applied", "refused", "stopped", "interrupted", "uncertain"),
              prior.validTargetReviewCommand, prior["target"].sameTargetReviewOwner(target) else { return false }
        guard query ? prior["operation_id"] == request["lookup_id"] : prior == request else { return false }
        let state = receipt["state"], unavailable = report["stage"] == "unavailable"
        let advances = state == "applied" && prior["decision"]["action"].oneOf("grant", "set_limit")
        let original = prior["target"]["task_version"]
        guard advances ? result.follows(original) : result == original else { return query && unavailable }
        if state.oneOf("pending", "uncertain") {
            return unavailable || (report["stage"] == state && report["active_operation_id"] == prior["operation_id"] &&
                report["proposal_id"] == prior["proposal_id"])
        }
        guard report["active_operation_id"] != prior["operation_id"] else { return false }
        return query || unavailable || state != "applied" || matchesAppliedTargetReview(prior)
    }

    func canStopTargetReview(_ operationID: String) -> Bool {
        let report = self["report"]
        return report["active_operation_id"].text == operationID && report.offersDecision("stop")
    }

    func permitsTargetReview(_ command: J) -> Bool {
        let report = self["report"], decision = command["decision"], action = decision["action"]
        let quote = report["quote"], evidence = report["evidence"]
        if !self["receipt"].isNull {
            let prior = self["receipt"]["request"]
            guard action == "stop", self["receipt"]["state"] == "pending", prior.matches(command, "target", "proposal_id"),
                  prior["operation_id"] == decision["stops_operation_id"], prior.stoppableDecision else { return false }
        }
        guard command.validTargetReviewCommand, command["authorization"] == self["authorization"],
              report.matches(command, "target", "proposal_id"), report["target"].sameTargetReviewOwner(command["target"]),
              report.offersDecision(action) else { return false }
        switch action.text {
        case "compare": return !decision["live"].flag || report["live_blocked"].isNull
        case "stop": return canStopTargetReview(decision["stops_operation_id"].text)
        case "approve":
            guard evidence["verification_id"] == decision["verification_id"], evidence["manual_required"] == decision["manual"]
            else { return false }
            return report["commands"].items.isEmpty
                ? evidence["outcome"] == "no_checks" && decision["manual"].flag : evidence["outcome"] == "passed"
        case "grant":
            return quote["version"] == decision["quote_version"] && reviewRoles.allSatisfy {
                (decision["rounds"][$0].number ?? 0) <= (quote["rounds"][$0]["missing"].number ?? -1)
            }
        case "set_limit":
            guard let cap = decision["delivery_cap"].number, let spent = quote["spent"].number,
                  let reserved = quote["reserved"].number else { return false }
            return quote["version"] == decision["quote_version"] && cap > (quote["delivery_cap"].number ?? 0) &&
                cap >= spent && cap - spent >= reserved
        case "link":
            return quote["version"].positive && quote["version"] == decision["quote_version"] &&
                report["changed_scope"] == decision["changed_scope"] &&
                report["replay_options"].items.contains(decision["replay"]) &&
                report["comparison"]["original"].items.map { $0["commit"] } == decision["revisions"].items
        case "cancel_link": return report["replacement"]["link_id"] == decision["link_id"]
        case "record_integration":
            return report["inspection"]["recorded"] == false && report["inspection"]["operation_id"] == decision["inspection_id"]
        case "release_hold": return report["stage"] == "held" && report.comparesOriginalTarget
        case "verify", "hold", "inspect_integration": return true
        default: return false
        }
    }

    // A lookup can return an old receipt alongside a newer report for the same attempt.
    func matchesAppliedTargetReview(_ command: J) -> Bool {
        let report = self["report"], decision = command["decision"], id = command["operation_id"]
        let evidence = report["evidence"], inspection = report["inspection"]
        if decision["action"] == "compare" {
            return report["proposal_id"] == id && !report["checkpoint"].isNull &&
                decision["live"].flag == !report["checkpoint"]["target"]["remote"].isNull
        }
        if decision["action"] == "cancel_link" {
            return report["replacement"].isNull && report["active_operation_id"].isNull &&
                (report["proposal_id"].isNull || report["proposal_id"] == command["proposal_id"])
        }
        if decision["action"] == "stop" {
            return report["active_operation_id"].isNull ||
                (report["active_operation_id"] == decision["stops_operation_id"] && !report.offersDecision("stop"))
        }
        guard report["proposal_id"] == command["proposal_id"] else { return false }
        switch decision["action"].text {
        case "verify":
            return evidence["verification_id"] == id && evidence["outcome"].oneOf("passed", "no_checks", "failed", "unsupported")
        case "approve":
            return report["approval_id"] == id && evidence["verification_id"] == decision["verification_id"] &&
                evidence["manual_required"] == decision["manual"]
        case "hold": return report["stage"] == "held"
        case "release_hold":
            // A separate pause or review hold can remain after the target hold is released.
            return report["stage"].oneOf("held", "idle") && report.comparesOriginalTarget &&
                !report.offersDecision("release_hold")
        case "grant":
            let quote = report["quote"]
            return quote["version"].follows(decision["quote_version"]) && reviewRoles.allSatisfy {
                (quote["rounds"][$0]["extension_left"].number ?? -1) >= (decision["rounds"][$0].number ?? 0)
            }
        case "set_limit":
            return report["quote"]["version"].follows(decision["quote_version"]) &&
                report["quote"]["delivery_cap"] == decision["delivery_cap"]
        case "link":
            return report["replacement"]["link_id"] == id && report["changed_scope"] == decision["changed_scope"] &&
                report["comparison"]["original"].items.map { $0["commit"] } == decision["revisions"].items
        case "inspect_integration": return inspection["operation_id"] == id && inspection["recorded"] == false
        case "record_integration":
            return inspection["operation_id"] == decision["inspection_id"] && inspection["recorded"] == true &&
                id != report["approval_id"] && id != evidence["verification_id"]
        default: return false
        }
    }
}

private extension J {
    func offersDecision(_ action: J) -> Bool {
        self["actions"].items.contains { $0["action"] == action && $0["blocked"].isNull }
    }

    var validReport: Bool {
        let point = self["checkpoint"], input = self["selected_input"], commands = self["commands"]
        let actions = self["actions"], options = self["replay_options"], observed = self["observed"]
        guard keys("target", "stage", "reason", "actions", "live_blocked", "active_operation_id", "proposal_id",
                   "approval_id", "observed", "checkpoint", "commands", "selected_input", "comparison", "evidence",
                   "quote", "changed_scope", "replay_options", "replacement", "inspection"),
              self["reason"].reason, self["live_blocked"].reason, self["changed_scope"].boolean,
              ["active_operation_id", "proposal_id", "approval_id"].allSatisfy({ self[$0].isNull || self[$0].operation }),
              actions.list(12, satisfying: { $0.keys("action", "blocked") && $0["blocked"].reason }),
              Set(actions.items.map { $0["action"].text }).count == actions.items.count,
              case .array(let modes) = options,
              observed.isNull || (observed.keys("base", "head", "target") && observed["base"].oid &&
                  observed["head"].oid && observed["target"].validBranchTarget),
              point.isNull || point.validPoint(self["target"]), validSelectedInput,
              input.isNull || (input["commit"] == point["source"]["base"] && input["parent"].oid &&
                  point["selected_input_hash"].validWorkspaceKey && input["files"].items.allSatisfy {
                      $0["status"].oneOf("added", "modified", "deleted")
                  }),
              commands.list(64, satisfying: { $0.validCheckSpec }), commands.fits(128 * 1024),
              point.isNull == self["comparison"].isNull,
              point.isNull || (self["proposal_id"].operation && self["comparison"].validComparison(point)),
              point["checks"].items.count == commands.items.count,
              validReviewResults, validReviewQuote, validReviewStage else { return false }
        let verification = offersDecision("verify") || offersDecision("approve")
        if (verification || !commands.items.isEmpty) && !point["combined_tree"].oid { return false }
        if verification || offersDecision("link") {
            guard !point.isNull, point["selected_input_hash"].isNull || !input.isNull else { return false }
        }
        if offersDecision("link") {
            let conflict = point["combined_tree"].isNull
            let published = point["target"]["remote"]["head"]["commit"].present
            let replace = point["source"]["accepted_snapshot_id"].present || published
            let mode: J = conflict ? "repair" : (replace ? "replacement" : "unpublished")
            guard modes == [mode], !conflict || self["changed_scope"].flag else { return false }
        } else if !modes.isEmpty { return false }
        return true
    }

    var validReviewStage: Bool {
        let stage = self["stage"], active = self["active_operation_id"], point = self["checkpoint"]
        let actions = self["actions"].items.map { $0["action"] }
        guard self["target"]["attempt_id"].present || stage == "unavailable",
              active.present == stage.oneOf("pending", "uncertain"),
              self["replacement"].isNull == (stage != "replacement"),
              self["approval_id"].present == (stage == "success"),
              !point.isNull || (self["quote"].isNull && self["evidence"].isNull && self["inspection"].isNull),
              !self["quote"].isNull || !(offersDecision("grant") || offersDecision("set_limit") || offersDecision("link"))
        else { return false }
        switch stage.text {
        case "pending": return point.isNull && actions.allSatisfy { $0 == "stop" }
        case "uncertain": return point.isNull && actions.isEmpty
        case "unavailable", "busy": return actions.isEmpty && self["quote"].isNull && self["evidence"].isNull
        case "replacement":
            return !point.isNull && self["evidence"].isNull &&
                actions.allSatisfy { $0.oneOf("cancel_link", "grant", "set_limit") }
        case "idle", "held", "success":
            return actions.allSatisfy { action in
                switch action.text {
                case "compare": return true
                case "verify", "hold", "grant", "set_limit", "link": return !point.isNull
                case "release_hold": return stage == "held" && comparesOriginalTarget
                case "approve": return stage != "success" && !point.isNull
                case "inspect_integration": return stage == "success" && point["source"]["accepted_snapshot_id"].present
                case "record_integration": return self["inspection"]["recorded"] == false
                default: return false
                }
            }
        default: return false
        }
    }

    var validBranchTarget: Bool {
        let remote = self["remote"]
        guard keys("registration", "branch", "local", "remote"), self["registration"].validWorkspaceKey,
              self["branch"].validStartingBranch, self["local"].oid else { return false }
        return remote.isNull || (remote.keys("repository", "target", "head") && remote["repository"].validRepository &&
            ["target", "head"].allSatisfy { key in
                let value = remote[key]
                return value.oneOf("absent", "unknown") || (value.keys("commit") && value["commit"].oid)
            })
    }

    func validPoint(_ target: J) -> Bool {
        let source = self["source"], review = source["review"], hold = source["prior_hold"], checks = self["checks"]
        guard keys("source", "target", "method", "git_hash", "selected_input_hash", "configuration_hash", "checks", "combined_tree"),
              self["target"].validBranchTarget, self["method"].oneOf("merge", "squash", "rebase"),
              self["git_hash"].validWorkspaceKey, self["configuration_hash"].validWorkspaceKey,
              self["selected_input_hash"].isNull || self["selected_input_hash"].validWorkspaceKey,
              self["combined_tree"].isNull || self["combined_tree"].oid,
              checks.list(64, satisfying: { $0.keys("id", "input_hash") && $0["id"].reviewIdentifier && $0["input_hash"].validWorkspaceKey }),
              Set(checks.items.map(\.id)).count == checks.items.count,
              source.keys("task_id", "attempt_id", "task_version", "workspace_id", "workspace_generation", "branch",
                          "branch_generation", "base", "head", "round_id", "snapshot_id", "candidate_hash",
                          "accepted_snapshot_id", "review", "cleared", "prior_hold"),
              source["task_id"].matchesIdentifier(target["task_id"]), source["attempt_id"].matchesIdentifier(target["attempt_id"]),
              source["task_version"].positive, (source["task_version"].number ?? 0) <= (target["task_version"].number ?? 0),
              source["workspace_generation"].validWorkspaceKey,
              source["branch"].text == "agentpane/task-" + String(desktopDigest(target["task_id"].text).prefix(20)),
              ["workspace_id", "branch_generation", "round_id", "snapshot_id"].allSatisfy({ source[$0].reviewIdentifier }),
              source["base"].oid, source["head"].oid, source["candidate_hash"].validWorkspaceKey,
              source["accepted_snapshot_id"].isNull || source["accepted_snapshot_id"].reviewIdentifier,
              review.isNull || (review.keys("request_id", "verdict") && review["request_id"].reviewIdentifier &&
                  review["verdict"].oneOf("approved", "request_changes", "needs_rework")),
              hold.isNull || hold.oneOf("needs_input", "needs_review_budget", "needs_human_review", "review_needs_rework",
                                        "workflow.review_budget_exhausted"), source["cleared"].boolean else { return false }
        return !source["cleared"].flag || (source["accepted_snapshot_id"].isNull && !hold.isNull &&
            !review.isNull && review["verdict"] != "approved")
    }

    var validCheckSpec: Bool {
        let executable = self["executable"].text
        let name = (executable as NSString).lastPathComponent
        func safe(_ value: J) -> Bool {
            value.isString && !value.text.contains("://") && !sensitivePermissionText(value.text) &&
                !value.text.unicodeScalars.contains { $0.properties.isBidiControl || $0.properties.generalCategory == .control } &&
                !value.text.split(whereSeparator: { $0.isWhitespace }).contains { $0.hasPrefix("/") }
        }
        return keys("executable", "arguments", "timeout_seconds", "suite_version", "cwd") &&
            !["", ".", ".."].contains(name) && safe(.string(name)) && ["/bin/" + name, "/usr/bin/" + name].contains(executable) &&
            executable.utf8.count <= 1024 && self["cwd"].text.utf8.count <= 1024 && safe(self["cwd"]) &&
            self["arguments"].list(satisfying: safe) && (1...3600).contains(self["timeout_seconds"].number ?? 0) &&
            self["suite_version"].number != nil
    }

    var validChanges: Bool {
        list(256) { change in
            func side(_ mode: J, _ id: J) -> Bool {
                mode == "000000" ? id.isNull : mode.oneOf("100644", "100755", "120000", "160000") && id.oid
            }
            return change.keys("path", "previous_path", "old_mode", "new_mode", "before", "after") &&
                change["path"].safeSnapshotPath && (change["previous_path"].isNull || change["previous_path"].safeSnapshotPath) &&
                side(change["old_mode"], change["before"]) && side(change["new_mode"], change["after"]) &&
                !(change["before"].isNull && change["after"].isNull)
        }
    }

    var validRevision: Bool {
        keys("parent", "commit", "tree", "changes") && self["parent"].oid && self["commit"].oid &&
            self["tree"].oid && self["changes"].validChanges
    }

    func validComparison(_ point: J) -> Bool {
        let combined = self["combined"], clean = combined["clean"], conflict = combined["conflict"]
        guard keys("target_changes", "task_changes", "affected_inputs", "original", "combined"),
              self["target_changes"].validChanges, self["task_changes"].validChanges,
              self["affected_inputs"].list(satisfying: { $0.safeSnapshotPath }),
              self["original"].list(64, satisfying: { $0.validRevision }), !self["original"].items.isEmpty else { return false }
        var parent = point["source"]["base"]
        for revision in self["original"].items {
            guard revision["parent"] == parent else { return false }
            parent = revision["commit"]
        }
        guard parent == point["source"]["head"] else { return false }
        if combined.keys("clean") {
            return clean.keys("tree", "changes") && clean["tree"].oid && clean["changes"].validChanges &&
                point["combined_tree"] == clean["tree"]
        }
        return combined.keys("conflict") && conflict.keys("paths") && !conflict["paths"].items.isEmpty &&
            conflict["paths"].list(256, satisfying: { $0.safeSnapshotPath }) && point["combined_tree"].isNull
    }

    var validReviewResults: Bool {
        let evidence = self["evidence"], inspection = self["inspection"], point = self["checkpoint"]
        guard evidence.isNull || (evidence.keys("verification_id", "outcome", "manual_required") &&
            evidence["verification_id"].operation && evidence["verification_id"] != self["proposal_id"] &&
            evidence["manual_required"] == .bool(evidence["outcome"] == "no_checks") &&
            evidence["outcome"].oneOf("passed", "failed", "stopped", "interrupted", "unsupported", "no_checks")),
              self["replacement"].isNull || validReplacement else { return false }
        let verified = self["commands"].items.isEmpty ? evidence["outcome"] == "no_checks" : evidence["outcome"] == "passed"
        if evidence["outcome"].oneOf("passed", "no_checks") && !verified { return false }
        if self["approval_id"].present || offersDecision("approve") {
            guard verified, point["combined_tree"].oid, point["source"]["cleared"] == false,
                  point["source"]["review"].isNull || point["source"]["review"]["verdict"] == "approved",
                  self["approval_id"] != evidence["verification_id"], self["approval_id"] != self["proposal_id"]
            else { return false }
        }
        if inspection.isNull { return true }
        let id = inspection["operation_id"], commit = inspection["commit"]
        guard inspection.keys("operation_id", "commit", "first_parent", "tree", "recorded"),
              self["approval_id"].operation, id.operation, id != self["approval_id"], id != self["proposal_id"],
              id != evidence["verification_id"], point["method"] == "squash", point["source"]["accepted_snapshot_id"].present,
              commit.oid, commit != inspection["first_parent"], inspection["first_parent"] == point["target"]["local"],
              inspection["tree"] == point["combined_tree"], inspection["recorded"].boolean,
              !self["comparison"]["original"].items.contains(where: { $0["commit"] == commit }) else { return false }
        return !inspection["recorded"].flag || (self["reason"].isNull && self["live_blocked"].isNull &&
            self["actions"].items.isEmpty && self["quote"].isNull &&
            (point["selected_input_hash"].isNull || !self["selected_input"].isNull))
    }

    var validReplacement: Bool {
        let link = self["replacement"], steps = link["replay"].items, original = self["comparison"]["original"].items
        guard link.keys("link_id", "successor_task_id", "replay"), link["link_id"].operation, link["link_id"] != self["proposal_id"],
              link["successor_task_id"].reviewIdentifier, link["successor_task_id"] != self["target"]["task_id"],
              !steps.isEmpty, steps.count <= original.count else { return false }
        var parent = self["checkpoint"]["target"]["local"]
        for (index, step) in steps.enumerated() {
            let replacement = step["replacement"], conflicts = step["conflicts"]
            guard step.keys("original", "replacement", "conflicts"), step["original"] == original[index],
                  conflicts.list(256, satisfying: { $0.safeSnapshotPath }) else { return false }
            if replacement.isNull { return index == steps.count - 1 && !conflicts.items.isEmpty }
            guard conflicts.items.isEmpty, replacement.validRevision, replacement["parent"] == parent else { return false }
            parent = replacement["commit"]
        }
        return steps.count == original.count && steps.last?["replacement"]["tree"] == self["checkpoint"]["combined_tree"]
    }

    var validReviewQuote: Bool {
        let quote = self["quote"], rounds = quote["rounds"]
        if quote.isNull { return true }
        let needed = Int64(reviewRoles.count)
        guard quote.keys("proposal_id", "version", "rounds", "delivery_cap", "spent", "reserved", "missing_total",
                         "used_repairs", "extra_repairs"), quote["proposal_id"].operation, quote["proposal_id"] == self["proposal_id"],
              quote["version"] == self["target"]["task_version"], rounds.keys("plan", "code", "final_review"),
              quote["delivery_cap"].isNull || quote["delivery_cap"].positive,
              ["spent", "reserved", "missing_total", "used_repairs", "extra_repairs"].allSatisfy({ quote[$0].countValue }),
              let spent = quote["spent"].number, let reserved = quote["reserved"].number,
              spent <= Int64.max - reserved - needed
        else { return false }
        let required = spent + reserved + needed
        guard quote["missing_total"].number == max(0, required - (quote["delivery_cap"].number ?? required)) else { return false }
        return reviewRoles.allSatisfy {
            let row = rounds[$0]
            guard row.keys("initial_left", "extension_left", "spent", "reserved", "needed", "missing"),
                  row.fields.values.allSatisfy({ $0.countValue }), row["needed"] == 1,
                  let initial = row["initial_left"].number, let extra = row["extension_left"].number else { return false }
            return row["missing"].number == (initial == 0 && extra == 0 ? 1 : 0)
        }
    }
}

struct TargetObservation {
    let digest: String?

    func needsRefresh(in state: J) -> Bool {
        digest != state.fields["target_observation"]?.text
    }
}

extension J {
    var comparesOriginalTarget: Bool {
        let point = self["checkpoint"]
        let start = point["selected_input_hash"].isNull ? point["source"]["base"] : self["selected_input"]["parent"]
        return start.oid && point["target"]["local"] == start
    }

    var rejectedOnOriginalTarget: Bool {
        comparesOriginalTarget && self["checkpoint"]["source"]["cleared"].flag
    }

    var validTargetNotices: Bool {
        if let observation = fields["target_observation"], !observation.validWorkspaceKey { return false }
        guard let notices = fields["target_notices"] else { return true }
        var seen = Set<String>()
        return notices.list(512) { notice in
            let task = row("tasks", notice["task_id"].text), plan = workspacePlan(for: task)
            let other = notice["other_task_id"], related = row("tasks", other.text)
            guard notice.keys("task_id", "task_version", "attempt_id", "branch", "base", "head", "local", "state", "other_task_id"),
                  seen.insert(task.id).inserted, !plan.isNull, task["archived"] == false,
                  notice["task_id"].matchesIdentifier(task["id"]), notice["task_version"] == task["version"],
                  notice["attempt_id"] == task["active_attempt"]["id"],
                  notice["attempt_id"].isNull || notice["attempt_id"].reviewIdentifier,
                  notice["branch"].sameBranch(plan["branch"]) ||
                    (plan["branch"] == "" && other.present && notice["branch"].validStartingBranch),
                  ["base", "head", "local"].allSatisfy({ notice[$0].isNull || notice[$0].oid }),
                  notice["base"] == (plan["reserved_base"].oid ? plan["reserved_base"] : .null),
                  notice["head"].isNull || notice["head"] == plan["task_head"],
                  notice["state"].oneOf("changed", "unavailable", "compared", "held", "checking", "linked", "successor")
            else { return false }
            return other.isNull || (other.matchesIdentifier(related["id"]) && related.id != task.id &&
                related["archived"] == false && related["project_id"] == task["project_id"] && !workspacePlan(for: related).isNull)
        }
    }

    func targetReviewPins(projectID: String, taskID: String) -> [J]? {
        let task = row("tasks", taskID), project = row("projects", projectID)
        guard task.isolatedTask, task["archived"] == false, !agentCheckTaskIDs.contains(taskID),
              task["id"].matchesIdentifier(.string(taskID)), task["project_id"].matchesIdentifier(project["id"]),
              project["id"].matchesIdentifier(.string(projectID)), project.has("repository_identity", "repository_path"),
              project["version"].countValue, task.targetReviewScope.scope, let attempt = task.fields["active_attempt"],
              attempt.isNull || attempt["id"].reviewIdentifier else { return nil }
        return [project["id"], project["repository_identity"], project["repository_path"], project["version"],
                task.targetReviewScope, task["title"], task["lifecycle"], task["task_access"], task["workflow"], attempt,
                task["review_budgets"], workspacePlan(for: task)]
    }

    // A grant can change the version and remaining rounds. Keep the original
    // command and the underlying workspace identity comparable across that change.
    func targetReviewOwnerPins(_ command: J) -> [J] {
        let target = command["target"], task = row("tasks", target["task_id"].text)
        let project = row("projects", target["project_id"].text), plan = workspacePlan(for: task)
        let attempt = task["active_attempt"]
        return [command, project["repository_identity"], project["repository_path"], project["version"],
                task["title"], task["workflow"]["family"], attempt["id"], attempt["base_revision"], attempt["plan_hash"],
                attempt["candidate_hash"], attempt["accepted_snapshot_id"], plan["branch"], plan["task_branch"],
                plan["task_head"], plan["reviewed_base"], plan["reserved_base"], plan["edits"]]
    }

    func matchesTargetReviewPlan(in snapshot: J) -> Bool {
        let report = self["report"], target = report["target"], task = snapshot.row("tasks", target["task_id"].text)
        let plan = snapshot.workspacePlan(for: task), point = report["checkpoint"], source = point["source"]
        guard target.sameTargetReviewOwner(task.targetReviewScope), target == task.targetReviewScope else { return false }
        if task["workflow"]["family"] == "single_agent" {
            guard report["quote"].isNull, report["replacement"].isNull, report["replay_options"].items.isEmpty,
                  !report["actions"].items.contains(where: { $0["action"].oneOf("grant", "set_limit", "link", "cancel_link", "release_hold") })
            else { return false }
        }
        if point.isNull { return true }
        let attempt = task["active_attempt"]
        guard source["branch"] == plan["task_branch"], source["base"] == plan["reserved_base"],
              source["head"] == plan["task_head"], point["target"]["branch"].sameBranch(plan["branch"]),
              source["base"] == attempt["base_revision"], source["accepted_snapshot_id"] == attempt["accepted_snapshot_id"],
              source["cleared"].flag ? attempt["candidate_hash"].isNull : source["candidate_hash"] == attempt["candidate_hash"]
        else { return false }
        if report["approval_id"].present || report.offersDecision("approve") {
            let single = task["workflow"]["family"] == "single_agent"
            guard single ? source["review"].isNull : source["review"]["verdict"] == "approved" else { return false }
        }
        if !report["inspection"].isNull || report.offersDecision("inspect_integration") {
            guard task.acceptedDeliveryTarget.deliveryTargetValid else { return false }
        }
        let input = report["selected_input"]
        if input.isNull {
            return plan["edits"].items.isEmpty ||
                (!report.offersDecision("verify") && !report.offersDecision("approve") &&
                 !report.offersDecision("link") && !report.offersDecision("release_hold"))
        }
        let files = input["files"].items
        return input["parent"] == plan["reviewed_base"] && plan.excludesSetupCopies(files) &&
            plan.sameEdits(["edits": .array(files.map(\.editIdentity))])
    }

    var targetReviewStatus: String {
        let receipt = self["receipt"]
        let outcome: String
        switch receipt["state"].text {
        case "applied" where receipt["request"]["decision"]["action"] == "release_hold":
            outcome = "Target hold released. Permissions, review results and charges are unchanged. Choose any repair or continuation separately in Decisions."
        case "applied": outcome = "The Mac recorded this request. Check the current result before continuing."
        case "refused": outcome = "The Mac refused this request. Review the current choices."
        case "stopped": outcome = "The operation stopped. Check the saved work."
        case "interrupted": outcome = "The operation was interrupted. Inspect the saved work before deciding again."
        case "pending": outcome = "Work is still pending. Check request status again."
        default: outcome = "The outcome is unconfirmed. Refresh and check request status before trying again."
        }
        let reason = receipt["reason"]
        return outcome + (reason.present ? " " + desktopWords(reason.text) + "." : "")
    }
}
