import Foundation

enum DeliveryCreationMode: String {
    case pushOnly = "push_only"
    case pushAndOpen = "push_and_open"

    var title: String { self == .pushOnly ? "Push branch" : "Push and create PR" }
}

enum DeliveryAction: String, CaseIterable {
    case create, open, update, merge, refresh, cancel, rework

    static let afterPush = "To open a pull request, choose Refresh pull request, then review and confirm Finish creating PR."

    var handlesExistingOperation: Bool { self == .cancel || self == .refresh }
    var publishesInput: Bool { self == .create || self == .open || self == .update }

    func title(for mode: DeliveryCreationMode?) -> String? {
        guard self == .create || mode == nil else { return nil }
        switch self {
        case .create: return mode?.title
        case .open: return "Finish creating PR"
        case .update: return "Push update to this PR"
        case .merge: return "Approve and merge"
        case .refresh: return "Check PR outcome"
        case .cancel: return "Request stop"
        case .rework: return "Request changes"
        }
    }

    var effect: String {
        switch self {
        case .create: return "Push the listed commits and open a pull request. Merge needs separate approval."
        case .open: return "Open a pull request for the published branch. No additional push."
        case .update: return "Push only the branch update. The PR title and description stay unchanged. Merge requires separate approval."
        case .merge: return "Request a merge of this PR revision into the target on GitHub using the selected method. Approval on this Mac does not count as a GitHub review. Further checks or a merge queue may delay or prevent the merge. Your checkout stays unchanged."
        case .refresh: return "Check the recorded outcome without writing to GitHub."
        case .cancel: return "Ask the operation to stop. Published changes remain."
        case .rework: return "Save feedback for a local revision. This does not start paid work, update the PR or push. A changed revision needs fresh verification and permission to push."
        }
    }
}

extension J {
    var deliveryIdentifier: Bool {
        present && text.utf8.count <= 128 && !sensitivePermissionText(text) &&
            text.rangeOfCharacter(from: .whitespacesAndNewlines.union(.controlCharacters)) == nil
    }

    var deliveryUUID: Bool { text.utf8.count == 36 && UUID(uuidString: text) != nil }

    var deliveryTargetValid: Bool {
        fields.count == 5 && self["candidate_hash"].validWorkspaceKey &&
            ["project_id", "task_id", "attempt_id", "snapshot_id"].allSatisfy { self[$0].deliveryIdentifier }
    }

    func sameDeliveryTarget(_ other: J) -> Bool {
        deliveryTargetValid && other.deliveryTargetValid && fields.allSatisfy { key, value in
            value.text.utf8.elementsEqual(other[key].text.utf8)
        }
    }

    private func deliveryText(_ limit: Int, multiline: Bool = false, prText: Bool = false) -> Bool {
        guard isString, text.utf8.count <= limit, !sensitivePermissionText(text) else { return false }
        if !prText {
            let forbidden = multiline ? CharacterSet.controlCharacters.subtracting(CharacterSet(charactersIn: "\r\n\t")) : .controlCharacters
            guard text.rangeOfCharacter(from: forbidden) == nil else { return false }
        }
        return text.unicodeScalars.allSatisfy { scalar in
            !scalar.properties.isBidiControl && (scalar.properties.generalCategory != .control ||
                (multiline && (scalar == "\t" || scalar == "\n" || scalar == "\r")))
        }
    }

    private var githubLogin: Bool {
        (1...39).contains(text.utf8.count) && !text.hasPrefix("-") && !text.hasSuffix("-") &&
            !sensitivePermissionText(text) &&
            text.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-") }
    }

    var validRepository: Bool {
        guard text.utf8.count <= 140 else { return false }
        let parts = text.components(separatedBy: "/")
        guard parts.count == 2, J.string(parts[0]).githubLogin, (1...100).contains(parts[1].utf8.count),
              ![".", ".."].contains(parts[1]), !parts[1].lowercased().hasSuffix(".git"),
              !sensitivePermissionText(text) else { return false }
        return parts[1].allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber || "._-".contains($0)) }
    }

    func matchesRepositories(_ query: J) -> Bool {
        guard fields.count == 5, self["project_id"].matchesIdentifier(query["project_id"]),
              (self["version"].number ?? -1) >= 0, self["reason"].deliveryText(4096),
              fields["selected"] == J.null || self["selected"].validRepository,
              case .array(let repos) = self["repositories"], repos.count <= 256,
              repos.allSatisfy({ $0.validRepository }) else { return false }
        return Set(repos.map { $0.text.lowercased() }).count == repos.count
    }

    private var mergeMethod: Bool { oneOf("merge", "squash", "rebase") }

    private var publicationText: Bool {
        let lower = text.lowercased()
        return lower.range(of: #"(?:co-authored-by|generated-by|claude-session)\s*:|generated\s+with\b|(?:generated|written|created|authored)\s+by\s+(?:ai\b|codex|claude|openai|anthropic|chatgpt)"#,
                           options: .regularExpression) == nil
    }

    var validPRTitle: Bool { present && deliveryText(256, prText: true) && publicationText }
    var validPRBody: Bool { deliveryText(32768, multiline: true, prText: true) && publicationText }
    static let prFeedbackLimit = 4096
    var validPRFeedback: Bool { deliveryText(Self.prFeedbackLimit, multiline: true, prText: true) && present && publicationText }

    var validDeliveryQuery: Bool {
        guard fields.count == 5, self["target"].deliveryTargetValid, case .bool = self["live"] else { return false }
        return (fields["title"] == J.null || self["title"].validPRTitle) &&
            (fields["body"] == J.null || self["body"].validPRBody) &&
            (fields["method"] == J.null || self["method"].mergeMethod)
    }

    var validDeliveryCommand: Bool {
        guard fields.count == (fields["allow_input"] == nil ? 10 : 11),
              fields["allow_input"] == nil || self["allow_input"] == false ||
                (self["allow_input"] == true && DeliveryAction(rawValue: self["action"].text)?.publishesInput == true),
              self["kind"] == "pull_request", self["operation_id"].deliveryUUID,
              self["target"].deliveryTargetValid, self["preview"].validWorkspaceKey,
              self["title"].validPRTitle, self["body"].validPRBody,
              fields["method"] == J.null || self["method"].mergeMethod,
              fields["prior"] == J.null || self["prior"].deliveryUUID,
              UUID(uuidString: self["prior"].text) != UUID(uuidString: self["operation_id"].text),
              let action = DeliveryAction(rawValue: self["action"].text) else { return false }
        if self["action"].oneOf("open", "cancel", "merge", "rework") && !self["prior"].deliveryUUID { return false }
        if action == .merge && !self["method"].mergeMethod { return false }
        return action == .rework ? self["feedback"].validPRFeedback : fields["feedback"] == J.null
    }

    var deliveryQuery: J {
        let proposing = self["action"].oneOf("create", "open")
        return ["target": self["target"], "title": proposing ? self["title"] : .null,
                "body": proposing ? self["body"] : .null, "method": self["method"], "live": true]
    }

    var localDeliveryQuery: J {
        ["target": self, "title": .null, "body": .null, "method": .null, "live": false]
    }

    func matchesDeliveryReceipt(_ request: J) -> Bool {
        let result = self["result"], detail = result["detail"]
        return request.validDeliveryCommand && fields.count == 1 && result.fields.count == 6 &&
            result.matches(request, "operation_id") && result["entity_kind"] == "pull_request" &&
            result["entity_id"].matchesIdentifier(request["target"]["task_id"]) &&
            result["state"] == "recorded" && result.fields["version"] == J.null && detail.fields.count == 3 &&
            detail["target"].sameDeliveryTarget(request["target"]) && detail.matches(request, "action", "preview")
    }

    private var deliveryState: Bool {
        oneOf("local", "blocked", "ready", "pushing", "pushed", "creating", "open", "updating", "closed",
              "merging", "queued", "merged", "interrupted", "failed", "conflict", "rework")
    }

    private var deliveryStatusValid: Bool {
        self["target"].deliveryTargetValid && self["state"].deliveryState &&
            self["reason"].deliveryText(16384, multiline: true) &&
            (fields["operation_id"] == J.null || self["operation_id"].deliveryUUID)
    }

    var validDeliveries: Bool {
        guard let deliveries = fields["deliveries"] else { return true }
        guard case .array(let rows) = deliveries else { return false }
        var seen = Set<[String]>()
        return rows.allSatisfy { row in
            let target = row["target"]
            return row.fields.count == 5 && row.deliveryStatusValid &&
                (row.fields["commit"] == J.null || row["commit"].validWorkspaceCommit) &&
                (row["state"] != "merged" || (row["operation_id"].deliveryUUID && row["commit"].present)) &&
                seen.insert(["project_id", "task_id", "attempt_id", "snapshot_id", "candidate_hash"].map { target[$0].text }).inserted
        }
    }

    private var deliveryFiles: Bool {
        guard case .array(let files) = self, files.count <= J.snapshotPathLimit else { return false }
        var seen = Set<String>()
        var total: Int64 = 0
        for file in files {
            let path = file["path"]
            guard file.fields.count == 8, path.safeSnapshotPath, path.deliveryText(4096),
                  seen.insert(path.text.lowercased()).inserted, file["status"].present, file["status"].deliveryText(128),
                  let bytes = file["bytes"].number, (0...J.snapshotFileLimit).contains(bytes),
                  case .bool = file["binary"], file["detail"].deliveryText(1_048_576, multiline: true),
                  file.fields["hash"] == J.null || file["hash"].validWorkspaceCommit,
                  ["old_mode", "new_mode"].allSatisfy({ key in
                      file.fields[key] == J.null || (file[key].present && file[key].deliveryText(32))
                  }) else { return false }
            total += bytes
        }
        return total <= J.snapshotByteLimit
    }

    private var validPRLink: Bool {
        if fields["pr_number"] == J.null { return fields["pr_url"] == J.null && fields["pr_head"] == J.null }
        guard let number = self["pr_number"].number, number > 0, self["repository"].validRepository,
              fields["pr_head"] == J.null || self["pr_head"].validWorkspaceCommit else { return false }
        return self["pr_url"].text.utf8.elementsEqual("https://github.com/\(self["repository"].text)/pull/\(number)".utf8)
    }

    private var validOutgoingHistory: Bool {
        guard case .array(let commits) = self["commits"], commits.count <= 1024 else { return false }
        var seen = Set<String>()
        var previous: J?
        if let parent = commits.first?["parent"] { seen.insert(parent.text) }
        for row in commits {
            guard row.fields.count == 4, row["commit"].validWorkspaceCommit, row["parent"].validWorkspaceCommit,
                  row["commit"] != row["parent"], row["commit"].text.count == row["parent"].text.count,
                  seen.insert(row["commit"].text).inserted,
                  previous == nil || previous == row["parent"], row["subject"].present, row["subject"].deliveryText(4096),
                  row["subject"].publicationText, row["files"].deliveryFiles else { return false }
            previous = row["commit"]
        }
        return previous == nil || previous == self["head"]
    }

    var validSelectedInput: Bool {
        let input = self["selected_input"]
        if input.isNull { return true }
        guard input.fields.count == 3, input["commit"].validWorkspaceCommit, input["parent"].validWorkspaceCommit,
              input["commit"] != input["parent"], input["commit"].text.count == input["parent"].text.count,
              case .array(let files) = input["files"], !files.isEmpty,
              J.array(files.map(\.editIdentity)).validEditSelection,
              files.allSatisfy({ $0.fields.count == 6 && $0.validEditEvidence }) else { return false }
        return files.reduce(Int64(0)) { $0 + ($1["bytes"].number ?? 0) } <= J.snapshotByteLimit
    }

    func matchesSelectedInput(_ plan: J) -> Bool {
        let input = self["selected_input"]
        if plan["edits"].items.isEmpty { return input.isNull && self["base"] == plan["reserved_base"] }
        guard !input.isNull, validSelectedInput, input["parent"] == plan["reviewed_base"],
              self["base"] == input["parent"], input["commit"] == plan["reserved_base"], self["target_head"].validWorkspaceCommit,
              plan.excludesSetupCopies(input["files"].items) else { return false }
        let selection: J = ["edits": .array(input["files"].items.map(\.editIdentity))]
        return plan.sameEdits(selection)
    }

    func inputHistoryShown(for action: DeliveryAction) -> Bool {
        let input = self["selected_input"]
        let commits = self["commits"].items
        guard action.publishesInput, !input.isNull, validSelectedInput, self["base"] == input["parent"],
              validOutgoingHistory, let first = commits.first, permitsAction(action.rawValue) else { return false }
        if action == .update {
            return validPRLink && first["parent"] == self["pr_head"] && self["pr_head"] != input["parent"] &&
                !commits.contains { $0["commit"] == input["commit"] || $0["commit"] == input["parent"] }
        }
        guard first.matches(input, "commit", "parent") else { return false }
        let files = first["files"].items
        return files.count == input["files"].items.count && input["files"].items.allSatisfy { version in
            files.contains { file in
                guard file["path"].text.utf8.elementsEqual(version["path"].text.utf8),
                      file["status"] == version["status"], file.fields["new_mode"] == version.fields["mode"],
                      let size = file["bytes"].number, let selected = version["bytes"].number,
                      size >= selected else { return false }
                if version["mode"].isNull { return file.fields["hash"] == J.null && selected == 0 }
                return file["hash"] == version["digest"]
            }
        }
    }

    var inputHistoryLines: [String] {
        let input = self["selected_input"]
        guard !input.isNull else { return [] }
        return ["Selected input commit · " + input["commit"].text, "Source parent · " + input["parent"].text,
                "Reviewed remote target · " + self["target_head"].text] + input["files"].items.map(\.editEvidence)
    }

    var deliveryCreationMode: DeliveryCreationMode? {
        DeliveryCreationMode(rawValue: self["creation_mode"].text)
    }

    func matchesDeliveryPreview(_ query: J) -> Bool {
        guard query.validDeliveryQuery, self["target"].sameDeliveryTarget(query["target"]),
              case .array(let actions) = self["actions"], actions.count <= DeliveryAction.allCases.count,
              actions.allSatisfy({ DeliveryAction(rawValue: $0.text) != nil }),
              Set(actions.map(\.text)).count == actions.count else { return false }
        if fields.count == 4 {
            return self["state"] == "blocked" && actions.isEmpty && self["reason"].present &&
                self["reason"].deliveryText(16384, multiline: true)
        }
        var keys = ["target", "state", "reason", "actions", "preview", "repository", "actor", "visibility", "branch",
                    "base", "head", "target_branch", "target_head", "remote_head", "pr_number", "pr_url", "pr_head",
                    "title", "body", "method", "methods", "files", "commits", "checks", "reviews", "hooks", "progress",
                    "operation_id", "merged_commit"]
        if fields["selected_input"] != nil { keys.append("selected_input") }
        if actions == ["create"] {
            guard query["live"] == true else { return false }
            keys.append("creation_mode")
        }
        guard Set(fields.keys) == Set(keys),
              validSelectedInput, deliveryStatusValid,
              self["preview"].isNull ? actions.isEmpty : self["preview"].validWorkspaceKey,
              self["repository"].isNull || self["repository"].validRepository,
              self["actor"].isNull || self["actor"].githubLogin,
              self["visibility"].isNull || self["visibility"].oneOf("private", "public", "internal"),
              self["branch"].isNull || self["branch"].validTaskBranch,
              self["target_branch"].isNull || self["target_branch"].validStartingBranch,
              validPRLink, self["files"].deliveryFiles, validOutgoingHistory,
              self["title"].validPRTitle || (actions.isEmpty && self["title"] == ""), self["body"].validPRBody,
              case .array(let methods) = self["methods"], methods.count <= 3,
              methods.allSatisfy({ $0.mergeMethod }), Set(methods.map(\.text)).count == methods.count,
              self["method"].isNull || methods.contains(self["method"]) ||
                (self["method"] == "squash" && methods.isEmpty && self["operation_id"].deliveryUUID &&
                 self["state"].oneOf("interrupted", "queued", "closed") && actions.allSatisfy({ $0 == "refresh" }))
        else { return false }
        for key in ["title", "body", "method"] where !query[key].isNull {
            guard self[key].text.utf8.elementsEqual(query[key].text.utf8) else { return false }
        }
        for key in ["checks", "reviews", "hooks", "progress"] {
            guard case .array(let rows) = self[key], rows.count <= 1024,
                  rows.allSatisfy({ $0.present && $0.deliveryText(16384, multiline: true) }) else { return false }
        }
        let ids = ["base", "head", "target_head", "remote_head", "pr_head", "merged_commit"].map { self[$0] }.filter { !$0.isNull }
        guard ids.allSatisfy({ $0.validWorkspaceCommit }), Set(ids.map { $0.text.count }).count <= 1,
              (self["state"] == "merged") == self["merged_commit"].present,
              self["state"] != "merged" || (self["operation_id"].deliveryUUID && self["pr_head"].present &&
                  self["pr_head"] == self["head"] && self["preview"].isNull && actions.isEmpty),
              !self["state"].oneOf("blocked", "failed", "conflict", "interrupted") || self["reason"].present
        else { return false }
        return actions.allSatisfy { permitsAction($0.text) }
    }

    private func permitsAction(_ action: String) -> Bool {
        if action != "create" && fields["creation_mode"] != nil { return false }
        if action == "cancel" { return self["operation_id"].deliveryUUID && self["state"].oneOf("creating", "pushing", "updating", "merging") }
        if action == "refresh" { return true }
        guard has("repository", "actor", "visibility", "branch", "base", "head", "target_branch", "target_head"),
              !self["state"].oneOf("merged", "closed", "conflict", "blocked", "queued", "interrupted", "pushing", "creating", "updating", "merging")
        else { return false }
        let first = self["commits"].items.first
        let source = self["selected_input"].isNull ? self["base"] : self["selected_input"]["parent"]
        switch action {
        case "create":
            return self["actions"] == ["create"] && deliveryCreationMode != nil &&
                self["state"] == "ready" && self["pr_number"].isNull &&
                self["remote_head"].isNull && first?["parent"] == source
        case "open":
            return self["state"] == "pushed" && self["operation_id"].deliveryUUID && self["pr_number"].isNull &&
                self["remote_head"] == self["head"] && first?["parent"] == source
        case "update":
            return !self["pr_number"].isNull && self["pr_head"].present && self["remote_head"] == self["pr_head"] &&
                self["head"] != self["pr_head"] && (first?["parent"] == self["pr_head"] ||
                    (first?["parent"] == source && self["commits"].items.contains { $0["commit"] == self["pr_head"] }))
        case "merge", "rework":
            guard self["state"].oneOf("ready", "open"), self["operation_id"].deliveryUUID,
                  validPRLink, !self["pr_number"].isNull,
                  self["pr_head"] == self["head"], self["remote_head"] == self["head"] else { return false }
            if action == "rework" { return true }
            // Only the host evaluates GitHub policy. The displayed evidence is pinned again at confirmation.
            return self["method"].mergeMethod && self["methods"].items.contains(self["method"]) &&
                !self["checks"].items.isEmpty && !self["reviews"].items.isEmpty
        default: return false
        }
    }

    func excludesPrivateInputs(of plan: J) -> Bool {
        plan.excludesSetupCopies(self["files"].items) && plan.excludesSetupCopies(self["selected_input"]["files"].items) &&
            self["commits"].items.allSatisfy { plan.excludesSetupCopies($0["files"].items) }
    }

    func permitsDelivery(_ command: J) -> Bool {
        guard let action = DeliveryAction(rawValue: command["action"].text) else { return false }
        let needsInput = !self["selected_input"].isNull && action.publishesInput
        return command.validDeliveryCommand && command["allow_input"].flag == needsInput &&
            (!needsInput || inputHistoryShown(for: action)) && self["actions"].items.contains(command["action"]) &&
            self["target"].sameDeliveryTarget(command["target"]) && matches(command, "preview", "method") &&
            self["operation_id"] == command["prior"] && permitsAction(command["action"].text) &&
            ["title", "body"].allSatisfy { self[$0].text.utf8.elementsEqual(command[$0].text.utf8) }
    }
}

extension DesktopRequest {
    var isDelivery: Bool { path == "/api/delivery/command" && kind == "pull_request" }

    var historicalDelivery: Bool {
        guard path == "/api/delivery/command", kind == "checkout_delivery", let body, body.fields.count == 5,
              body["operation_id"].deliveryUUID, body["action"].oneOf("apply", "undo", "keep"),
              body["preview"].validWorkspaceKey, body["target"].fields["index"] == J.null else { return false }
        var target = body["target"].fields
        target["index"] = nil
        return J.object(target).deliveryTargetValid
    }
}
