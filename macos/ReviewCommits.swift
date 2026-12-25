import SwiftUI

extension DesktopRequest {
    var resumesReviewCommit: Bool { path == "/api/command" && kind == "resume_review_commit" }
}

extension J {
    private var roundIdentifier: Bool {
        setupLine(text, limit: 128) && text.rangeOfCharacter(from: .whitespacesAndNewlines) == nil
    }

    var roundsQuery: J { ["task_id": self["id"], "expected_version": self["version"]] }

    var validRoundsQuery: Bool {
        fields.count == 2 && self["task_id"].roundIdentifier && (self["expected_version"].number ?? 0) > 0
    }

    var validReviewCommitCommand: Bool {
        fields.count == 6 && self["kind"] == "resume_review_commit" && UUID(uuidString: self["operation_id"].text) != nil &&
            self["task_id"].roundIdentifier && (self["expected_version"].number ?? 0) > 0 &&
            self["preview"].validWorkspaceKey && self["action"].oneOf("retry", "confirm_changes")
    }

    private var validRoundFiles: Bool {
        guard case .array(let files) = self["files"], files.count <= J.snapshotPathLimit else { return false }
        let forbidden = CharacterSet.controlCharacters.subtracting(CharacterSet(charactersIn: "\n\t"))
        var seen = Set<String>()
        var bytes = 0
        for file in files {
            let path = file["path"].text, detail = file["detail"].text
            bytes += detail.utf8.count
            guard file.fields.count == 3, setupLine(path), file["path"].safeSnapshotPath, seen.insert(path.lowercased()).inserted,
                  setupLine(file["status"].text, limit: 128), file["detail"].isString,
                  bytes <= J.textPreviewLimit, detail.rangeOfCharacter(from: forbidden) == nil,
                  !detail.unicodeScalars.contains(where: { $0.properties.isBidiControl }),
                  !sensitivePermissionText(detail) else { return false }
        }
        return true
    }

    func matchesRounds(_ query: J) -> Bool {
        guard fields.count == 12, query.validRoundsQuery, self["task_id"].text.utf8.elementsEqual(query["task_id"].text.utf8),
              self["version"] == query["expected_version"],
              fields["branch"] == J.null || self["branch"].validTaskBranch,
              fields["base"] == J.null || self["base"].validWorkspaceCommit,
              fields["head"] == J.null || self["head"].validWorkspaceCommit,
              self["state"].oneOf("local", "preparing", "held", "retry", "review_changes", "sealed", "unavailable"),
              self["reason"] == "" || setupLine(self["reason"].text, limit: 4096),
              fields["preview"] == J.null || self["preview"].validWorkspaceKey,
              fields["action"] == J.null || self["action"].oneOf("retry", "confirm_changes"),
              case .array(let steps) = self["progress"], steps.count <= 256,
              steps.allSatisfy({ setupLine($0.text) }), validRoundFiles,
              case .array(let rounds) = self["rounds"], rounds.count <= 1024 else { return false }
        var seen = Set<String>()
        var snapshots = [String: J]()
        var previous = self["base"]
        var proof: J?
        let oidLength = [self["base"], self["head"], rounds.first?["commit"] ?? .null].first(where: \.present)?.text.utf8.count
        if self["head"].present && self["head"].text.utf8.count != oidLength { return false }
        for round in rounds {
            let commit = round["commit"]
            guard round.fields.count == 7, round["attempt_id"].roundIdentifier, round["snapshot_id"].roundIdentifier,
                  round["candidate_hash"].validWorkspaceKey, setupLine(round["subject"].text, limit: 4096),
                  commit.validWorkspaceCommit, round["parent"].validWorkspaceCommit, round["tree"].validWorkspaceCommit,
                  commit.text.utf8.count == oidLength,
                  commit != round["parent"], commit.text.utf8.count == round["parent"].text.utf8.count,
                  commit.text.utf8.count == round["tree"].text.utf8.count else { return false }
            let id = round["snapshot_id"].text
            if let saved = snapshots[id], !round.matches(saved, "commit", "tree", "candidate_hash") { return false }
            snapshots[id] = round
            if commit == previous {
                if let proof, !round.matches(proof, "parent", "tree", "subject") { return false }
            } else if previous.present && round["parent"] != previous { return false }
            if commit != previous && seen.contains(commit.text) { return false }
            seen.insert(commit.text)
            proof = round
            previous = commit
        }
        if self["action"].isNull { return true }
        guard self["preview"].validWorkspaceKey, has("base", "head", "branch") else { return false }
        return self["action"] == "retry" ? self["state"] == "retry" : self["state"] == "review_changes"
    }

    func matchesRoundPlan(_ plan: J) -> Bool {
        guard self["task_id"].text.utf8.elementsEqual(plan["task_id"].text.utf8), self["version"] == plan["version"],
              plan["task_branch"].validTaskBranch, plan["reserved_base"].validWorkspaceCommit,
              self["branch"].isNull || self["branch"] == plan["task_branch"],
              self["base"].isNull || self["base"] == plan["reserved_base"],
              plan.excludesSetupCopies(self["files"].items) else { return false }
        if self["head"].isNull || plan["task_head"].isNull { return self["action"].isNull }
        return self["head"] == plan["task_head"]
    }

    func excludesSetupCopies(_ changes: [J]) -> Bool {
        let copies = Set(self["files"].items.map { $0.text.lowercased() })
        return changes.allSatisfy { !copies.contains($0["path"].text.lowercased()) }
    }

    func canResumeReviewCommit(_ task: J) -> Bool {
        let plan = workspacePlan(for: task)
        return task.isolatedTask && task["archived"] == false && task["active_attempt"]["id"].roundIdentifier &&
            task["lifecycle"].oneOf("in_progress", "implemented", "awaiting_review") &&
            task["active_attempt"]["human_acceptance_at"].isNull &&
            plan["task_branch"].validTaskBranch && plan["reserved_base"].validWorkspaceCommit &&
            plan["task_head"].validWorkspaceCommit &&
            !agentCheckTaskIDs.contains(task.id) && !endBlocksWork(task) && !WorkspaceIndex(self).restoreHeld
    }

    func permitsReviewCommit(_ task: J, in snapshot: J) -> Bool {
        let plan = snapshot.workspacePlan(for: task)
        guard matchesRounds(task.roundsQuery), snapshot.canResumeReviewCommit(task), matchesRoundPlan(plan),
              self["preview"].validWorkspaceKey, has("base", "branch", "head"), self["head"] == plan["task_head"]
        else { return false }
        if self["action"] == "retry" { return true }
        let files = self["files"].items
        guard self["action"] == "confirm_changes", !files.isEmpty else { return false }
        // A summary or a missing preview cannot authorize a hook edit.
        return files.allSatisfy {
            let patch = $0["detail"].text
            return patch.hasPrefix("@@ ") || patch.contains("\n@@ ")
        }
    }

    var roundStatus: String {
        switch self["state"].text {
        case "local": return "Local task branch"
        case "preparing": return "Preparing the local review commit"
        case "held": return "Local commit on hold"
        case "retry": return "Local commit needs attention"
        case "review_changes": return "Review the changed proposal"
        case "sealed":
            return has("base", "branch", "head") && self["rounds"].items.last?["commit"] == self["head"]
                ? "Local candidate recorded" : "Local candidate proof incomplete"
        default: return "Local commit information unavailable"
        }
    }

    var roundActionTitle: String {
        self["action"] == "confirm_changes" ? "Approve changes and recheck" : "Retry local commit"
    }

    var roundActionEffect: String {
        let effect = self["action"] == "confirm_changes"
            ? "Approve just these changes for fresh capture and checks before a local commit."
            : "Retry the saved candidate on this task branch. Only eligible remaining steps may run."
        return effect + " Previously approved local hooks may run. No push, merge or acceptance."
    }
}

@MainActor
struct LocalReviewCommits: View {
    @ObservedObject var model: DesktopModel
    let task: J

    var body: some View {
        let plan = model.state.workspacePlan(for: task)
        let project = model.state.row("projects", task["project_id"].text)
        if plan["task_branch"].validTaskBranch && plan["reserved_base"].validWorkspaceCommit &&
            project.has("repository_identity", "repository_path") &&
            !model.state.agentCheckTaskIDs.contains(task.id) && (model.page == .history || model.taskID == task.id) {
            ReviewCommitHistory(model: model, task: task, plan: plan)
                .id([model.generation.uuidString, task["project_id"].text, task.id, plan["task_branch"].text,
                     plan["reserved_base"].text, task["active_attempt"].id,
                     project["repository_identity"].text, project["repository_path"].text])
        }
    }
}

@MainActor
private struct ReviewCommitHistory: View {
    @ObservedObject var model: DesktopModel
    let task, plan: J
    @Environment(\.studio) private var studio
    @State private var refresh = UUID()
    @State private var reading = false
    @State private var reply: J = .null
    @State private var reviewedAt: DesktopBinding?
    @State private var issue = ""

    private var current: Bool {
        !model.readOnly && task == model.state.row("tasks", task.id) && plan == model.state.workspacePlan(for: task)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label("Local review commits", systemImage: "arrow.triangle.branch").font(.headline)
            if reading {
                ProgressView("Checking saved rounds…")
            } else if !issue.isEmpty {
                Text(verbatim: issue).foregroundColor(studio.colors.warning)
            } else if !reply.isNull && current && reply["version"] == task["version"] && reply.matchesRoundPlan(plan) {
                status
                rounds
            } else {
                Text("Refresh to check this task’s local commit history.")
            }
            Button("Refresh local commits") { refresh = UUID() }
                .desktopAction(.secondary).disabled(reading || !current || model.busy || model.confirmation != nil)
        }
        .fixedSize(horizontal: false, vertical: true)
        .task(id: [refresh.uuidString, String(task["version"].number ?? 0), plan["task_head"].text]) {
            await load()
        }
    }

    private func load() async {
        let origin = model.binding
        reviewedAt = nil
        reply = .null
        issue = ""
        reading = true
        defer { if !Task.isCancelled { reading = false } }
        do {
            guard current else { throw DesktopError.stale }
            let value = try await model.read("/api/workspace/rounds", body: task.roundsQuery)
            guard !Task.isCancelled, model.binding == origin, current, value.matchesRoundPlan(plan) else {
                throw DesktopError.stale
            }
            reviewedAt = origin
            reply = value
        } catch {
            if !Task.isCancelled { issue = "Couldn’t verify this task’s local commits. Refresh the task and try again." }
        }
    }

    @ViewBuilder private var status: some View {
        Text(verbatim: reply.roundStatus).font(.headline)
        if !plan["edits"].items.isEmpty {
            Text(verbatim: "Input commit · " + plan["reserved_base"].text + "\nSource parent · " + plan["reviewed_base"].text)
                .font(.callout.monospaced()).textSelection(.enabled)
            Text("Review rounds compare agent work with the input commit. Selected versions are separate from those rounds.")
        }
        if reply["head"].present {
            Text(verbatim: "Last recorded head · " + reply["head"].text).font(.callout.monospaced()).textSelection(.enabled)
        }
        if reply["state"] == "retry" {
            Text("An interrupted commit may have moved the task branch since this record. Refresh to check the recovery status.")
        }
        if let latest = reply["rounds"].items.last, latest["commit"] == reply["head"] {
            Text(verbatim: evidenceLabel(latest))
        }
        if reply["reason"].present { Text(verbatim: reply["reason"].text).textSelection(.enabled) }
        let steps = reply["progress"].items
        ForEach(steps.indices, id: \.self) { index in
            Text(verbatim: steps[index].text).font(.callout)
        }
        if !reply.has("branch", "base", "head") {
            Text("Branch or commit evidence is incomplete. Refresh before continuing.")
        }
        if reply["state"] == "preparing" {
            Text("Refresh to check progress. Closing this view won’t cancel the operation.")
        }
        if !reply["files"].items.isEmpty {
            Text("Proposed changes").font(.headline)
            let files = reply["files"].items
            ForEach(files.indices, id: \.self) { index in
                let file = files[index]
                Text(verbatim: file["status"].text + " · " + file["path"].text).font(.callout.bold())
                Text(verbatim: file["detail"].present ? file["detail"].text : "Details unavailable")
                    .font(.callout.monospaced()).textSelection(.enabled)
            }
        }
        if reply["action"].present {
            proposal
        } else if reply["state"].oneOf("review_changes", "retry", "held") {
            Text("No safe retry is available. Check Decisions and refresh local commits before continuing.")
        }
    }

    @ViewBuilder private var proposal: some View {
        let selection = model.binding
        if !reply.permitsReviewCommit(task, in: model.state) {
            Text("The exact proposal couldn’t be verified. Refresh and check Decisions. Nothing was retried.")
        } else if selection.page == .history || selection.task != task.id || selection.queue != nil ||
                    !selection.session.isEmpty || (!selection.target.isNull && model.reviewCommitBlock != nil) {
            Button("Open task for recovery") {
                guard current, selection == model.binding else { model.showError(DesktopError.stale.localizedDescription); return }
                model.openOverview(.inbox, revision: selection.revision, project: task["project_id"].text, task: task.id)
            }.desktopAction(.navigation).disabled(model.busy || model.confirmation != nil || !model.terminalOwner.isEmpty)
        } else if let block = model.reviewCommitBlock {
            Text(verbatim: block)
        } else if let origin = reviewedAt, origin == model.binding {
            let reviewed = reply
            Text(verbatim: "Proposal · " + reviewed["preview"].text).font(.caption.monospaced()).textSelection(.enabled)
            Text(verbatim: reviewed.roundActionEffect)
            Button(reviewed.roundActionTitle + "…") {
                guard current, reply == reviewed, reviewedAt == origin, !reading else {
                    model.showError("The proposal changed. Refresh local commits before continuing.")
                    return
                }
                model.resumeReviewCommit(reviewed, origin: origin) { latest in
                    reply = latest
                }
                reviewedAt = nil
            }.desktopAction(.primary).disabled(model.busy || model.confirmation != nil)
        } else {
            Text("Refresh local commits to review the current request.")
        }
    }

    @ViewBuilder private var rounds: some View {
        let rows = reply["rounds"].items
        if rows.isEmpty {
            Text("No confirmed review commits listed.")
        } else {
            ForEach(rows.indices.reversed(), id: \.self) { index in
                let row = rows[index]
                let inherited = row["commit"] == reply["base"]
                let reused = index > 0 && row["commit"] == rows[index - 1]["commit"]
                let label = inherited ? "Starting commit reused" : reused ? "Commit reused" : "Local commit"
                StudioDisclosure(label + " · " + String(row["commit"].text.prefix(12)) + " · " + row["subject"].text) {
                    evidence(row)
                    if reply.has("base", "branch") {
                        compare("Changes from starting commit", index: index, previous: false)
                        if index > 0 && row["snapshot_id"] != rows[index - 1]["snapshot_id"] {
                            compare("Changes from previous round", index: index, previous: true)
                        }
                        if reused { Text("Same commit and tree as the previous round. No file changes.") }
                        if index == 0 { Text("The first comparison starts at the reserved commit.") }
                    } else {
                        Text("Comparison needs the recorded task branch and starting commit. Refresh local commits to check again.")
                    }
                }
            }
        }
    }

    private func evidenceLabel(_ row: J) -> String {
        if task == model.task {
            let labels = DecisionContext(model, page: model.page).localRoundEvidence(row)
            if !labels.isEmpty { return labels.joined(separator: "\n") }
        }
        let accepted = task.acceptedDeliveryTarget
        if accepted.deliveryTargetValid && accepted.matches(row, "attempt_id", "snapshot_id", "candidate_hash") {
            return "Accepted locally · Independent verification unconfirmed"
        }
        return "Local record only. Verification and acceptance unconfirmed for this snapshot."
    }

    @ViewBuilder private func evidence(_ row: J) -> some View {
        let lines = ["Commit · " + row["commit"].text, "Parent · " + row["parent"].text, "Tree · " + row["tree"].text,
                     "Attempt · " + row["attempt_id"].text, "Snapshot · " + row["snapshot_id"].text,
                     "Candidate · " + row["candidate_hash"].text]
        Text(verbatim: lines.joined(separator: "\n")).font(.callout.monospaced()).textSelection(.enabled)
        Text(verbatim: evidenceLabel(row))
        let reviews = task["reviews"].items.filter {
            $0.matches(row, "attempt_id", "candidate_hash") && $0["kind"].oneOf("code", "final") && $0["id"].present &&
                ($0.fields["snapshot_id"] == nil || $0["snapshot_id"] == row["snapshot_id"])
        }
        ForEach(reviews, id: \.id) { review in
            let outcome = review["delivery_state"] == "finished" ? review["verdict"] : review["delivery_state"]
            Text(verbatim: desktopWords(review["kind"].text) + " review · " + review.id + " · " + desktopWords(outcome.text))
                .font(.callout).textSelection(.enabled)
            let scope = ReportScope.task(model, project: task["project_id"].text, task: task.id)
            ReportLinks(model: model, source: scope?.source(.review, review.id, attempt: row["attempt_id"].text),
                        text: review["feedback"].text)
        }
        if model.page != .decisions && task["active_attempt"]["id"] == row["attempt_id"] &&
            task["active_attempt"]["candidate_hash"] == row["candidate_hash"] {
            let origin = model.binding
            Button("Open this attempt in Decisions") {
                guard current, origin == model.binding else { return }
                model.openOverview(.decisions, revision: origin.revision, project: task["project_id"].text, task: task.id)
            }.desktopAction(.navigation).disabled(model.busy || model.confirmation != nil || !model.terminalOwner.isEmpty)
        }
    }

    private func compare(_ label: String, index: Int, previous: Bool) -> some View {
        let origin = model.binding
        let records = reply
        return Button(label) {
            guard current, origin == model.binding, records == reply,
                  let target = ChangeTarget(rounds: records, index: index, sincePrevious: previous, task: task, model: model)
            else { model.showError(DesktopError.stale.localizedDescription); return }
            ChangesWindow.show(model: model, comparison: SavedComparison.review(target))
        }.desktopAction(.secondary).disabled(model.busy || model.confirmation != nil || !model.terminalOwner.isEmpty)
    }
}
