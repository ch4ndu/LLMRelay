import SwiftUI

private let setupScript = "./setup.sh"
private let setupFileLimit = 8
private let setupByteLimit: Int64 = 64 * 1024
let localReviewNotice = "Each changed revision gets one local commit on the task branch before code review. Your open branch stays unchanged. Pushing requires separate approval."
private let hookEffects = """
If approved, these scripts run for local review commits in a private copy with the reviewed setup. They can read selected files, \
change the proposal or stop a commit. A post-commit failure can leave the commit in place. Permission applies only \
to this task while the hooks and reviewed inputs stay unchanged. Pre-push hooks and pushing require separate review.
"""

func setupLine(_ text: String, limit: Int = 1024) -> Bool {
    !text.isEmpty && text.utf8.count <= limit && text == text.trimmingCharacters(in: .whitespacesAndNewlines) &&
        text.rangeOfCharacter(from: .controlCharacters.union(.newlines)) == nil && !sensitivePermissionText(text) &&
        text.range(of: #"(^|[\s"'‘“(\[=:\x60])/\S"#, options: .regularExpression) == nil
}

private func setupFileName(_ name: String) -> Bool {
    guard setupLine(name, limit: 128), !name.hasPrefix("-"), !name.hasSuffix("."), !name.contains(".."),
          name.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || "._-".contains($0)) }) else { return false }
    return name == ".env" || name.hasPrefix(".env.") || name == "local.properties" ||
        name.hasSuffix(".txt") || name.hasSuffix(".local")
}

// Review labels can include nested paths and policy names. They are never copy choices.
private func setupInputLabel(_ path: String) -> Bool {
    containedGuidePath(path) && setupLine(path)
}

extension J {
    var isolatedTask: Bool {
        self["workspace_mode"] == "isolated_worktree" &&
            (self["workflow"].isNull || self["workflow"]["workspace_mode"] == "isolated_worktree")
    }

    func workspacePlan(for task: J) -> J {
        guard task.isolatedTask, !task.id.isEmpty else { return .null }
        return self["workspace_plans"].items.first {
            $0["task_id"].text.utf8.elementsEqual(task.id.utf8) && $0["version"] == task["version"]
        } ?? .null
    }

    private var validSetupChoices: Bool {
        guard case .array(let files) = self["files"], files.count <= setupFileLimit,
              self["commands"] == [] || self["commands"] == [.string(setupScript)] else { return false }
        return files.allSatisfy { setupFileName($0.text) } && Set(files.map(\.text)).count == files.count
    }

    var validWorkspaceBranch: Bool {
        setupInputLabel(text) && text.rangeOfCharacter(from: .whitespacesAndNewlines) == nil
    }

    var validWorkspaceCommit: Bool {
        (text.utf8.count == 40 || text.utf8.count == 64) &&
            text.allSatisfy { $0.isASCII && $0.isHexDigit && !$0.isUppercase }
    }

    var historicalWorkspacePlan: Bool {
        fields.count == 10 && fields["task_branch"] == nil && fields["task_head"] == nil
    }

    var validWorkspacePlans: Bool {
        guard let plans = fields["workspace_plans"] else { return true }
        guard case .array(let rows) = plans else { return false }
        let tasks = Dictionary(grouping: self["tasks"].items, by: \.id)
        let probes = agentCheckTaskIDs
        var seen = Set<String>()
        return rows.allSatisfy { plan in
            let id = plan["task_id"].text
            let historical = plan.historicalWorkspacePlan
            let current = plan.fields.count == 12 &&
                (plan.fields["task_branch"] == J.null || plan["task_branch"].validTaskBranch) &&
                (plan.fields["task_head"] == J.null || plan["task_head"].validWorkspaceCommit)
            guard historical || current, seen.insert(id).inserted, let task = tasks[id]?.first, task.isolatedTask, !probes.contains(id),
                  task.id.utf8.elementsEqual(id.utf8), plan["version"] == task["version"], (plan["version"].number ?? 0) > 0,
                  plan.validSetupChoices,
                  case .bool = plan["can_review"], case .bool = plan["needs_review"], plan["reason"].isString,
                  plan["branch"] == "" || (historical ? plan["branch"].validWorkspaceBranch : plan["branch"].validStartingBranch),
                  plan["reviewed_base"] == "" || plan["reviewed_base"].validWorkspaceCommit,
                  plan.fields["reserved_base"] == J.null || plan["reserved_base"].validWorkspaceCommit else { return false }
            return plan["reason"].text.isEmpty || setupLine(plan["reason"].text, limit: 4096)
        }
    }

    func canReviewWorkspace(_ task: J) -> Bool {
        let plan = workspacePlan(for: task)
        return plan.fields["task_branch"] != nil && plan["can_review"].flag && plan.fields["reserved_base"] == J.null &&
            task["lifecycle"].oneOf("backlog", "ready") && task["archived"] == false &&
            task.fields["active_attempt"] == J.null && !agentCheckTaskIDs.contains(task.id) && !endBlocksWork(task)
    }

    var workspaceReason: String? {
        let reason = self["reason"]
        if reason.present && reason.text.lowercased() != "hold" { return reason.text }
        guard self["needs_review"].flag || self["eligible"] == false || reason.present else { return nil }
        let branch = self["branch"].validStartingBranch ? self["branch"].text : "the selected starting branch"
        return "Workspace setup for \(branch) is unconfirmed. Check that the branch exists locally and preview the setup files and local hooks again."
    }

    func workspaceRunIssue(for task: J) -> String? {
        guard task.isolatedTask, !agentCheckTaskIDs.contains(task.id) else { return nil }
        let plan = workspacePlan(for: task)
        if plan["needs_review"].flag {
            return (plan.workspaceReason ?? "Workspace setup needs review.") + " Open Workspace setup before starting."
        }
        guard plan.fields["task_branch"] != nil, plan["needs_review"] == false,
              plan["branch"].validStartingBranch, plan["reviewed_base"].validWorkspaceCommit,
              plan.fields["reserved_base"] == J.null
        else { return "Couldn’t verify the starting point. Refresh and review this task’s workspace." }
        return nil
    }

    private var workspaceCommits: [String] {
        let branch = self["branch"].present ? self["branch"].text : "Unknown"
        let reviewed = self["reviewed_base"].present ? self["reviewed_base"].text : "Unknown"
        let reserved = self["reserved_base"].present ? self["reserved_base"].text : "No reservation recorded"
        let owned = self["task_branch"].present ? self["task_branch"].text : "Unconfirmed"
        let head = self["task_head"].present ? self["task_head"].text : "Unconfirmed"
        return ["Starting branch · " + branch, "Reviewed starting commit · " + reviewed,
                "Reserved starting commit · " + reserved, "Task branch · " + owned,
                "Last recorded head · " + head]
    }

    // Start and queue reviews can be retained in the pending request journal.
    var workspaceRunSummary: String {
        guard !isNull else { return "" }
        let script = self["commands"].items.isEmpty ? "Skip setup script" : "Run setup script"
        var lines = workspaceCommits + ["Setup files · \(self["files"].items.count)", script]
        if fields["task_branch"] != nil { lines.append(localReviewNotice) }
        return lines.joined(separator: "\n")
    }

    var workspaceSummary: String {
        var lines = workspaceCommits
        if self["files"].items.isEmpty { lines.append("No file copies.") }
        lines += self["files"].items.map { "Copy · " + $0.text }
        lines.append(self["commands"].items.isEmpty ? "Skip setup script" : "Run · " + setupScript)
        return lines.joined(separator: "\n")
    }

    var validWorkspaceQuery: Bool {
        guard fields.count == (fields["starting_branch"] == nil ? 4 : 5),
              fields["starting_branch"] == nil || self["starting_branch"].validStartingBranch,
              setupLine(self["task_id"].text, limit: 128),
              self["task_id"].text.rangeOfCharacter(from: .whitespacesAndNewlines) == nil,
              let version = self["expected_version"].number, version > 0, version < Int64.max else { return false }
        return validSetupChoices
    }

    var workspaceQuery: J {
        var query: J = ["task_id": self["task_id"], "expected_version": self["expected_version"],
                        "files": self["files"], "commands": self["commands"]]
        if let branch = fields["starting_branch"] { query["starting_branch"] = branch }
        return query
    }

    private var workspaceSize: Bool { (number ?? -1) >= 0 }

    private var validCommitHooks: Bool {
        guard case .array(let hooks) = self["commit_hooks"], hooks.count <= 4 else { return false }
        var names = Set<String>()
        return hooks.allSatisfy {
            $0.fields.count == 2 && $0["name"].oneOf("pre-commit", "prepare-commit-msg", "commit-msg", "post-commit") &&
                names.insert($0["name"].text).inserted && $0["digest"].validWorkspaceKey
        }
    }

    var commitHookLabels: [String] {
        self["commit_hooks"].items.map { $0["name"].text + " · " + $0["digest"].text }
    }

    func matchesHookConsent(_ command: J) -> Bool {
        validCommitHooks && (self["commit_hooks"].items.isEmpty
            ? command.fields["allow_commit_hooks"] == nil
            : self["eligible"] == true && command["allow_commit_hooks"] == true)
    }

    func matchesWorkspacePreview(_ query: J) -> Bool {
        guard fields.count == 14, validCommitHooks, query.validWorkspaceQuery,
              self["task_id"].text.utf8.elementsEqual(query["task_id"].text.utf8),
              self["version"] == query["expected_version"], case .bool(let eligible) = self["eligible"],
              self["branch"] == "" || self["branch"].validStartingBranch,
              query.fields["starting_branch"] == nil || (!eligible && self["branch"] == "") ||
                self["branch"].sameBranch(query["starting_branch"]),
              self["base_revision"] == "" || self["base_revision"].validWorkspaceCommit,
              self["review_key"] == "" || self["review_key"].validWorkspaceKey, self["reason"].isString,
              self["reason"].text.isEmpty || setupLine(self["reason"].text, limit: 4096),
              fields["free_bytes"] == J.null || self["free_bytes"].workspaceSize,
              fields["required_bytes"] == J.null || self["required_bytes"].workspaceSize,
              case .array(let files) = self["files"], files.count <= 256,
              case .array(let commands) = self["commands"], self["commands"] == query["commands"] || (!eligible && commands.isEmpty),
              case .array(let inputs) = self["inputs"], inputs.count <= 1024,
              case .array(let changes) = self["changes"], changes.count <= 1024,
              changes.allSatisfy({ setupLine($0.text, limit: 4096) }),
              inputs.allSatisfy({ input in
                  let path = input["path"].text
                  return input.fields.count == 2 && (path == setupScript || setupInputLabel(path)) && input["digest"].validWorkspaceKey
              })
        else { return false }
        var paths = Set<String>(), selected = Set<Data>()
        for file in files {
            let path = file["path"].text
            guard file.fields.count == 4, setupFileName(path), paths.insert(path).inserted,
                  case .bool(let chosen) = file["selected"], case .bool = file["sensitive"],
                  file.fields["bytes"] == J.null || file["bytes"].workspaceSize else { return false }
            if chosen { selected.insert(Data(path.utf8)) }
        }
        let requested = Set(query["files"].items.map { Data($0.text.utf8) })
        guard selected.isSubset(of: requested) else { return false }
        if !eligible { return true }
        return selected == requested && has("branch", "base_revision", "review_key") && (commands.isEmpty || !inputs.isEmpty)
    }

    var workspaceApprovalIssue: String? {
        guard validCommitHooks, case .bool(let eligible) = self["eligible"] else {
            return "AgentPane couldn’t verify whether setup is available. Refresh and preview again."
        }
        guard eligible, self["reason"].text.lowercased() != "hold" else {
            return workspaceReason ?? "Preview this starting branch again before saving."
        }
        if !self["commands"].items.isEmpty && !self["reason"].present {
            return "AgentPane couldn’t verify which ignored files the script may write. Clear Run ./setup.sh or preview again."
        }
        guard let free = self["free_bytes"].number, let required = self["required_bytes"].number, free >= 0, required >= 0,
              self["files"].items.allSatisfy({ $0["bytes"].workspaceSize }) else {
            return "Can’t check all sizes. Check folder permissions and preview again."
        }
        if self["files"].items.contains(where: { $0["selected"].flag && ($0["bytes"].number ?? 0) > setupByteLimit }) {
            return "A selected file exceeds 64 KiB. Remove it and preview again."
        }
        return free < required ? "Free up space or remove files, then preview again." : nil
    }
}

extension DesktopRequest {
    var approvesWorkspace: Bool { path == "/api/command" && kind == "approve_workspace_setup" }

    func confirmedWorkspace(_ result: J, preview: J, in snapshot: J, projectID: String) -> Bool {
        guard approvesWorkspace, let body, body["review_key"] == preview["review_key"], preview.matchesWorkspacePreview(body.workspaceQuery),
              preview.workspaceApprovalIssue == nil, preview.matchesHookConsent(body),
              result["detail"].matches(preview, "review_key", "base_revision"),
              result["detail"]["branch"].text.utf8.elementsEqual(preview["branch"].text.utf8)
        else { return false }
        let task = snapshot.row("tasks", body["task_id"].text)
        let plan = snapshot.workspacePlan(for: task)
        guard let access = task.fields["task_access"], access.isNull ||
                access["state"].oneOf("revoked", "expired") ||
                (access["state"].oneOf("unavailable", "available", "needs_preparation") && access["grant_id"].isNull)
        else { return false }
        return task["project_id"].text == projectID && task["version"] == result["version"] &&
            task["lifecycle"] == "backlog" && task["archived"] == false && task.fields["active_attempt"] == J.null &&
            task["attention"] != "run_next_requested" && snapshot.startRequest(for: task.id).isNull &&
            plan.fields["task_branch"] != nil && plan["branch"].sameBranch(preview["branch"]) &&
            plan["reviewed_base"] == preview["base_revision"] &&
            plan.fields["reserved_base"] == J.null && plan["commands"] == body["commands"] &&
            Set(plan["files"].items.map { Data($0.text.utf8) }) == Set(body["files"].items.map { Data($0.text.utf8) })
    }
}

private func spaceLabel(_ value: J) -> String {
    guard let bytes = value.number else { return "Unknown" }
    return ByteCountFormatter.string(fromByteCount: bytes, countStyle: .file) + " (\(bytes) bytes)"
}

private let workspaceEffects = """
Each task agent, parallel implementer and the optional setup script can read the files you select, including secrets. \
AgentPane excludes these copies from results, comparisons, exports and memory. Your approval also covers private copies for checks and local review commits.

Saving replaces the previous choices. It does not copy files, run the script, start work, grant Full access or allow edits in the original folder.
"""

private let scriptEffects = """
The project must have a committed, executable setup.sh at its root. AgentPane runs the reviewed version as ./setup.sh in each separate workspace root. \
It runs offline with no arguments and only the reviewed inputs. It cannot start other processes, call external utilities or run another script. \
It can write only the ignored outputs listed in the preview. AgentPane keeps no script output log.
"""

@MainActor
final class WorkspaceSetupDraft: ObservableObject {
    let identity: DesktopIdentity
    let project, task, plan: J
    @Published var branches = LocalBranches()
    @Published var startingBranch: String {
        didSet {
            candidates = []
            requestPreview()
        }
    }
    @Published var fileName = "" { didSet { invalidatePreview() } }
    @Published private(set) var files: [String] = []
    @Published var runScript = false { didSet { requestPreview() } }
    @Published var allowCommitHooks = false
    @Published private(set) var preview: J = .null
    @Published private(set) var candidates: [J] = []
    @Published private(set) var issue = ""
    @Published private(set) var previewID: UUID?
    private var reviewedAt: DesktopBinding?
    var reading: Bool { previewID != nil }

    init(identity: DesktopIdentity, project: J, task: J, plan: J) {
        self.identity = identity
        self.project = project
        self.task = task
        self.plan = plan
        startingBranch = plan["branch"].text
    }

    var query: J {
        ["task_id": task["id"], "expected_version": task["version"],
         "starting_branch": .string(startingBranch),
         "files": .array(files.map(J.string)), "commands": runScript ? [.string(setupScript)] : []]
    }

    var fileChoices: [String] {
        var choices = candidates.map { $0["path"].text }
        for name in plan["files"].items.map(\.text) + files where !choices.contains(name) { choices.append(name) }
        return choices
    }

    func addFile() {
        guard files.count < setupFileLimit else {
            issue = "Remove a selection before adding another file."
            return
        }
        guard setupFileName(fileName) else {
            issue = "Enter a root file name of 1–128 ASCII letters, digits, periods, underscores or hyphens. Avoid a leading hyphen, a trailing period or consecutive periods."
            return
        }
        guard !files.contains(fileName) else {
            issue = "This file is already selected. Clear the name to continue."
            return
        }
        let name = fileName
        fileName = ""
        select(name, copy: true)
    }

    func select(_ path: String, copy: Bool) {
        if copy {
            guard files.count < setupFileLimit, !files.contains(path) else { return }
            files.append(path)
        } else {
            files.removeAll { $0 == path }
        }
        requestPreview()
    }

    func skipCopies() {
        files.removeAll()
        fileName = ""
        requestPreview()
    }

    func current(_ model: DesktopModel) -> Bool {
        model.workspaceSetup === self && identity == model.identity && model.page == .inbox &&
            model.queueFocus == nil && model.target.isNull && model.sessionID.isEmpty &&
            model.projectID == project.id && model.taskID == task.id && model.task["version"] == task["version"] &&
            model.task.matches(task, "project_id", "title", "lifecycle", "task_access") &&
            model.task["project_id"] == project["id"] &&
            model.project.matches(project, "repository_identity", "repository_path", "display_name", "version", "settings") &&
            model.state.canReviewWorkspace(model.task) && model.state.workspacePlan(for: model.task) == plan &&
            !model.workspaceIndex.restoreHeld && !model.readOnly && model.storageAvailable && model.formsAvailable &&
            model.taskQueueEditIssue == nil && model.preparation == nil && model.preparingCreation == nil &&
            model.terminalOwner.isEmpty && ChangesWindow.editing == nil && model.editedForm == nil &&
            !model.ticketHasEdits && model.editingIdeaID == nil
    }

    func canApprove(_ model: DesktopModel) -> Bool {
        !reading && fileName.isEmpty && reviewedAt == model.binding && current(model) &&
            branches.offers(startingBranch, project: project, model: model) && preview.matchesWorkspacePreview(query) &&
            preview.workspaceApprovalIssue == nil && allowCommitHooks == !preview["commit_hooks"].items.isEmpty
    }

    func matches(_ request: DesktopRequest, model: DesktopModel) -> Bool {
        guard request.approvesWorkspace, let body = request.body, canApprove(model) else { return false }
        return preview.matchesHookConsent(body) && body.workspaceQuery == query && body["starting_branch"].sameBranch(query["starting_branch"]) &&
            body["review_key"] == preview["review_key"]
    }

    func invalidatePreview() {
        allowCommitHooks = false
        previewID = nil
        reviewedAt = nil
        preview = .null
        issue = ""
    }

    func requestPreview() {
        invalidatePreview()
        guard fileName.isEmpty else {
            issue = "Add the file or clear its name before previewing."
            return
        }
        previewID = UUID()
    }

    func check(_ model: DesktopModel, id: UUID) async {
        guard previewID == id else { return }
        defer { if previewID == id { previewID = nil } }
        guard current(model), !model.busy, model.pending == nil, model.confirmation == nil else { return }
        let origin = model.binding
        let input = query
        guard branches.offers(startingBranch, project: project, model: model) else {
            issue = "Choose an available starting branch and preview again."
            return
        }
        guard input.validWorkspaceQuery else {
            issue = "Check the selected file names and refresh the saved task before previewing again."
            return
        }
        do {
            let result = try await model.read("/api/workspace/preview", body: input)
            guard !Task.isCancelled, previewID == id, current(model), origin == model.binding, input == query,
                  !model.busy, model.confirmation == nil, model.pending == nil else { throw DesktopError.stale }
            candidates = result["files"].items
            reviewedAt = origin
            preview = result
        } catch {
            guard !Task.isCancelled, previewID == id else { return }
            issue = "AgentPane couldn’t verify setup. " + (error as? DesktopError ?? .stale).localizedDescription +
                " Your choices are still here. Preview again before saving."
        }
    }

    var removals: [String] {
        var removed = plan["files"].items.filter { !files.contains($0.text) }.map { "Stop copying · " + $0.text }
        if !runScript && !plan["commands"].items.isEmpty { removed.append("Stop running " + setupScript) }
        return removed
    }

    var confirmation: String {
        var lines = [task["title"].text, project["display_name"].text,
                     "Starting branch · " + preview["branch"].text, "Reviewed starting commit · " + preview["base_revision"].text,
                     "Needed · " + spaceLabel(preview["required_bytes"]), "Available · " + spaceLabel(preview["free_bytes"])]
        if !plan["branch"].sameBranch(preview["branch"]) {
            if plan["branch"].present { lines.append("Previous starting branch · " + plan["branch"].text) }
            lines.append("Review guidance and scripts from this commit. Saving withdraws earlier Start and Full access approval. No checkout change or push.")
        }
        if task["lifecycle"] == "ready" {
            lines.append("Saving returns this task to Drafts and withdraws any pending Start. Review Full access again before you queue or start this task.")
        }
        lines += preview["changes"].items.map { "Changed · " + $0.text }
        lines += removals
        let copies = preview["files"].items.filter { $0["selected"].flag }
        if copies.isEmpty { lines.append("Skip copies") }
        for file in copies {
            let label = file["sensitive"].flag ? "Copy potential secret" : "Copy"
            lines.append(label + " · " + file["path"].text + " · " + spaceLabel(file["bytes"]))
        }
        lines.append(runScript ? scriptEffects : "Skip setup script")
        lines.append(localReviewNotice)
        if allowCommitHooks {
            lines.append("Allow local commit hooks for this task")
            lines += preview.commitHookLabels
            lines.append(hookEffects)
        }
        if let reason = preview.workspaceReason { lines.append(reason) }
        lines.append("\n" + workspaceEffects)
        lines += preview["inputs"].items.map { $0["path"].text + " · " + $0["digest"].text }
        return lines.joined(separator: "\n")
    }
}

@MainActor
struct WorkspacePlanSummary: View {
    @ObservedObject var model: DesktopModel
    let task: J
    @Environment(\.studio) private var studio

    var body: some View {
        if task.isolatedTask && !model.state.agentCheckTaskIDs.contains(task.id) {
            let origin = model.binding
            let plan = model.state.workspacePlan(for: task)
            VStack(alignment: .leading, spacing: 8) {
                Label("Workspace setup", systemImage: "arrow.triangle.branch").font(.headline)
                if plan.isNull {
                    Text("Setup and starting point unknown. Refresh to check this task.")
                } else {
                    if plan["needs_review"].flag {
                        Label("Review changes before starting", systemImage: "exclamationmark.triangle")
                            .foregroundColor(studio.colors.warning)
                        Text("Check the branch, setup and local commit requirements. Review Full access separately.")
                    }
                    if let reason = plan.workspaceReason { Text(verbatim: reason).textSelection(.enabled) }
                    Text(verbatim: plan.workspaceSummary).font(.callout).textSelection(.enabled)
                    if plan.fields["task_branch"] == nil {
                        Text("Historical workspace information. Refresh to check current branch choices.")
                    } else {
                        Text(verbatim: localReviewNotice).font(.callout)
                        LocalReviewCommits(model: model, task: task)
                    }
                    if model.state.canReviewWorkspace(task) {
                        Button(plan["needs_review"].flag ? "Review changes…" : "Edit starting branch and setup…") {
                            model.openWorkspaceSetup(task, origin: origin)
                        }.desktopAction(.secondary)
                        .disabled(model.busy || model.pending != nil || model.readOnly || model.confirmation != nil ||
                                  model.hasOpenWork || model.preparation != nil || !model.terminalOwner.isEmpty)
                    } else if plan["needs_review"].flag {
                        Text("Review is unavailable. Check the task’s status and refresh.")
                    }
                }
            }.fixedSize(horizontal: false, vertical: true).frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

@MainActor
struct WorkspaceSetupEditor: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var draft: WorkspaceSetupDraft
    @Environment(\.studio) private var studio

    var body: some View {
        let current = draft.current(model)
        let previewID = draft.previewID
        ScrollView {
            VStack(alignment: .leading, spacing: studio.gap) {
                Text("Starting branch and workspace setup").font(studio.title).accessibilityAddTraits(.isHeader)
                Text(verbatim: draft.task["title"].text).font(.headline)
                Text(verbatim: draft.project["display_name"].text).textSelection(.enabled)
                Text("Saved setup").font(.headline)
                Text(verbatim: draft.plan.workspaceSummary).textSelection(.enabled)
                if let reason = draft.plan.workspaceReason { Text(verbatim: reason) }
                if draft.task["lifecycle"] == "ready" {
                    Text("Opening setup leaves existing requests in place. Saving withdraws Start and returns this task to Drafts.")
                }
                if model.pending != nil {
                    Text("Check request status before making another change. Closing setup won’t cancel a sent request.")
                } else if !current {
                    Text("The task or its settings changed. Close setup and review the saved task again.")
                }
                Group {
                    StartingBranchPicker(model: model, project: draft.project, choices: $draft.branches, name: $draft.startingBranch)
                        .onChange(of: draft.branches.refresh) { _ in draft.invalidatePreview() }
                    Text("Preview even if you skip copies to check local commit hooks, identity and signing. Saving replaces the previous choices and withdraws prior Start and Full access approval.")
                    inputs
                    if draft.reading {
                        ProgressView("Checking the project and disk space…")
                    } else if !draft.issue.isEmpty {
                        Text(verbatim: draft.issue).foregroundColor(studio.colors.warning)
                    }
                    if !draft.preview.isNull { reviewed }
                }.disabled(!current || draft.reading || model.pending != nil || model.busy || model.confirmation != nil)
                Divider()
                Button(draft.plan["needs_review"].flag && draft.task["lifecycle"] == "ready" ? "Keep waiting" : "Close setup") {
                    model.closeWorkspaceSetup(draft)
                }.keyboardShortcut(.cancelAction).disabled(model.busy || model.confirmation != nil)
                Text("Closing discards unsaved choices. They stay in this window only.").font(.callout)
            }.padding(studio.inset).frame(maxWidth: 780, alignment: .leading)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .task(id: previewID) { if let previewID { await draft.check(model, id: previewID) } }
    }

    @ViewBuilder private var inputs: some View {
        Text(verbatim: workspaceEffects).fixedSize(horizontal: false, vertical: true)
        Text("Ignored files · \(draft.files.count) of \(setupFileLimit) selected").font(.headline)
        Text("Choose regular text files that Git ignores at the project root. Each file can have up to 128 lines and use up to 64 KiB. Links and folders are unavailable.")
        Text(verbatim: "Use .env, .env.*, local.properties, *.txt or *.local. Enter only the file name, never its contents.")
        Text("Preview setup to find suggestions. Select each file and the script again to keep them. Each change refreshes the preview.")
        fileChoices
        Button("Skip copies") { draft.skipCopies() }
            .help("Clear the file choices and preview the current script choice.")
        scriptChoice
    }

    @ViewBuilder private var fileChoices: some View {
        let atLimit = draft.files.count >= setupFileLimit
        if !draft.candidates.isEmpty && draft.preview.isNull {
            Text("These sizes come from the last preview.").font(.callout)
        }
        ForEach(draft.fileChoices, id: \.self) { path in
            let file = draft.candidates.first { $0["path"].text == path }
            let size = file.map { spaceLabel($0["bytes"]) } ?? "Size unknown"
            let warning = file?["sensitive"].flag == true ? " · May contain secrets" : ""
            Toggle(isOn: Binding(get: { draft.files.contains(path) }, set: { draft.select(path, copy: $0) })) {
                Text(verbatim: path + " · " + size + warning)
            }.disabled(atLimit && !draft.files.contains(path))
        }
        HStack {
            TextField("File name", text: $draft.fileName).textFieldStyle(.roundedBorder)
                .disabled(atLimit && draft.fileName.isEmpty)
                .onSubmit { draft.addFile() }
            Button("Add file") { draft.addFile() }.disabled(atLimit || draft.fileName.isEmpty)
        }
    }

    @ViewBuilder private var scriptChoice: some View {
        Toggle("Run ./setup.sh", isOn: $draft.runScript).font(.headline)
        Text(verbatim: scriptEffects).fixedSize(horizontal: false, vertical: true)
        let removals = draft.removals
        ForEach(removals.indices, id: \.self) { index in
            Text(verbatim: removals[index]).foregroundColor(studio.colors.warning)
        }
        Button("Preview setup") { draft.requestPreview() }.keyboardShortcut("p", modifiers: [.command, .shift])
            .desktopAction(draft.preview.isNull ? .primary : .secondary)
            .disabled(!draft.branches.offers(draft.startingBranch, project: draft.project, model: model))
        Text("Preview reads the project. It doesn’t copy files, run the script or use provider credits.").font(.callout)
    }

    @ViewBuilder private var reviewed: some View {
        let preview = draft.preview
        Divider()
        Text("Review starting point").font(.title3.bold()).accessibilityAddTraits(.isHeader)
        Text(verbatim: "Starting branch · " + (preview["branch"].present ? preview["branch"].text : "Unknown"))
        Text(verbatim: "Current commit · " + (preview["base_revision"].present ? preview["base_revision"].text : "Unknown"))
            .textSelection(.enabled)
        Text("At reservation, AgentPane checks the latest local commit on this branch. A change to reviewed inputs requires another review.")
        Text(verbatim: "Needed · " + spaceLabel(preview["required_bytes"]) + "\nAvailable · " + spaceLabel(preview["free_bytes"]))
        let changes = preview["changes"].items
        ForEach(changes.indices, id: \.self) { index in
            Text(verbatim: "Changed · " + changes[index].text).foregroundColor(studio.colors.warning)
        }
        let inputs = preview["inputs"].items
        if !inputs.isEmpty {
            Text("Reviewed inputs and digests").font(.headline)
            ForEach(inputs.indices, id: \.self) { index in
                Text(verbatim: inputs[index]["path"].text + " · " + inputs[index]["digest"].text)
                    .font(.callout.monospaced()).textSelection(.enabled)
            }
        }
        if preview.workspaceApprovalIssue == nil, let reason = preview.workspaceReason {
            Text(verbatim: reason)
        }
        if !preview["commit_hooks"].items.isEmpty {
            Text("Local commit hooks").font(.headline)
            Text(verbatim: hookEffects)
            ForEach(preview.commitHookLabels, id: \.self) { label in
                Text(verbatim: label).font(.callout.monospaced()).textSelection(.enabled)
            }
            if preview.workspaceApprovalIssue == nil {
                Toggle("Allow these local commit hooks for this task", isOn: $draft.allowCommitHooks)
            }
        } else if preview.workspaceApprovalIssue == nil {
            Text("No local commit hooks listed. Pre-push hooks are separate.").font(.callout)
        }
        if let issue = preview.workspaceApprovalIssue {
            Text(verbatim: issue).foregroundColor(studio.colors.warning)
            Text("Resolve the issue and preview again. No changes have been saved.")
        } else if !preview["commit_hooks"].items.isEmpty && !draft.allowCommitHooks {
            Text("Allow the listed hooks to save this review, or close setup to leave the task unchanged.")
        } else if draft.canApprove(model) {
            Button("Review and save…") { model.approveWorkspaceSetup(draft) }.desktopAction(.primary)
        } else {
            Text("This preview is out of date. Preview setup again.")
        }
    }
}

