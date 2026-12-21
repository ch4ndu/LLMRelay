import SwiftUI

@MainActor
struct WatchQuestions: View {
    @Environment(\.studio) private var studio
    let scope: SessionScope
    let task: J
    @State private var asking = false
    @State private var question = ""

    var body: some View {
        Button("Ask separately") { asking = true }
            .desktopAction(.secondary)
            .help("Ask Codex in Chat without sending a message to this task.")
            .popover(isPresented: $asking) {
                VStack(alignment: .leading, spacing: 10) {
                    Label("Ask Codex separately", systemImage: "bubble.left").font(.title3.bold())
                    Text("Codex can read your project folder. It won’t see this session’s messages or separate workspace. Sending may use credits.")
                    if task["workflow"]["family"] == "single_agent" {
                        Text("You can choose a new agent for a separate task draft. This question leaves your current task unchanged.")
                            .foregroundColor(studio.muted)
                    } else {
                        Text("To guide this task, use Take keyboard in Watch or open Details and choose Queue guidance if available.")
                            .foregroundColor(studio.muted)
                    }
                    Text("Your question").fontWeight(.semibold)
                    TextEditor(text: $question).frame(height: 100).padding(6)
                        .overlay(RoundedRectangle(cornerRadius: 8).stroke(studio.border))
                        .accessibilityLabel("Your question")
                    HStack {
                        Button("Cancel") { asking = false }.desktopAction(.secondary)
                        Spacer()
                        Button("Review in Chat") { review() }.desktopAction(.primary)
                            .disabled(question.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ||
                                      question.utf8.count > 12 * 1024 || question.utf8.contains(0))
                    }
                    if question.utf8.count > 12 * 1024 { Text("Shorten your question to 12 KiB or less.") }
                }.padding(studio.inset).frame(width: 400).background(studio.colors.paper)
            }
    }

    private func review() {
        let model = scope.model
        guard scope.current, let identity = scope.identity, model.terminalOwner.isEmpty,
              task.id == scope.taskID, task["project_id"].text == scope.projectID else {
            model.showError("Choose Finish typing in Watch and reopen this task before reviewing the question.")
            return
        }
        model.openOverview(.conversations, revision: scope.state["revision"].text, project: scope.projectID, task: task.id)
        guard model.page == .conversations, model.target.isNull, model.projectID == scope.projectID,
              model.taskID == task.id, model.identity == identity else {
            model.showError("Couldn’t open Chat. Nothing was sent. Reopen this task and try again.")
            return
        }
        model.watchQuestion = (identity, scope.projectID, task.id, question)
        asking = false
    }
}

@MainActor
struct SessionProgress: View {
    @Environment(\.studio) private var studio
    let scope: SessionScope
    let agent: AgentSession
    @State private var note = ""
    private var task: J { agent.task }
    private var session: J { agent.session }
    private var model: DesktopModel { scope.model }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Label("Save a note or continue later", systemImage: "bookmark").font(.title3.bold())
                Spacer()
                if scope.taskID == task.id && scope.projectID == agent.project.id {
                    WatchQuestions(scope: scope, task: task)
                        .disabled(!scope.current || model.busy || !model.terminalOwner.isEmpty)
                }
            }
            Text("AgentPane saves task summaries on this Mac while it’s open. Summaries don’t include files or terminal output.")
                .font(.callout).foregroundColor(studio.muted)
            if model.progressUnavailable {
                Text("Can’t save on this Mac. Copy your note before leaving.").foregroundColor(studio.colors.warning)
            }
            ForEach(model.savedProgress.filter { $0.belongs(to: task) }, id: \.automatic) { record in
                StudioDisclosure((record.automatic ? "Automatic summary" : "Saved progress") + " · " + record.savedAt.formatted()) {
                    Text(verbatim: record.summary).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            HStack {
                TextField("Optional note about unfinished work", text: $note).textFieldStyle(.roundedBorder)
                Button("Save progress") {
                    if let progress = RunProgress(task: task, state: scope.state, note: note), scope.current {
                        model.saveProgress([progress], manual: true)
                    }
                }.desktopAction(.secondary).disabled(note.utf8.count > 2048 || !scope.current || sensitivePermissionText(note))
                DesktopHelp("Save progress", "Enter a note to replace the previous one, or leave the field empty to keep it. AgentPane keeps the latest 32 manual and 32 automatic summaries on this Mac. Saving sends nothing to an agent.")
            }
            if note.utf8.count > 2048 { Text("Shorten your note to 2 KiB or less.") }
            if sensitivePermissionText(note) { Text("Remove credentials before saving.") }
            Divider()
            continuation
        }.frame(maxWidth: .infinity, alignment: .leading)
        .studioCard()
    }

    private var intent: J? {
        scope.state["switches"].items.first {
            $0["attempt_id"] == session["attempt_id"] && $0["old_generation_id"] == session["role_generation_id"]
                && $0["role"] == "implementer" && $0["state"] != "superseded"
        }
    }

    private var hasEarlierCheckpoint: Bool {
        task["snapshots"].items.contains {
            $0["attempt_id"] == session["attempt_id"] && $0["kind"] == "checkpoint" &&
                ($0["complete"].flag || $0["complete"] == 1) && !$0["source_role_generation_id"].text.isEmpty &&
                $0["source_role_generation_id"] != session["role_generation_id"]
        }
    }

    @ViewBuilder private var continuation: some View {
        if task["workflow"]["family"] == "single_agent" {
            Text("A single-agent task keeps its provider. Resume it when available or choose a provider in a new draft.")
            followUp
        } else if session["role"] != "implementer" {
            Text("To transfer files, open the stopped Implementer in Sessions. Other roles can save notes.")
        } else if let intent, intent["state"].oneOf("rejected", "recovery_required") {
            Text(intent["state"] == "rejected" ? "Handoff rejected" : "Handoff needs recovery").font(.headline).foregroundColor(studio.colors.warning)
            Text("Check the workspace and Sessions for changes or an unfinished start. If the previous agent was replaced, its access has ended. You can continue in a separate draft.")
            if !intent["rejection"].text.isEmpty && !sensitivePermissionText(intent["rejection"].text) {
                StudioDisclosure("Technical details") { Text(verbatim: intent["rejection"].text).textSelection(.enabled) }
            }
            followUp
        } else if let intent {
            Text(verbatim: "Handoff · " + desktopWords(intent["state"].text) + ". Check Sessions for startup and delivery.")
        } else if !canFreezeCheckpoint(session: session, task: task, state: scope.state) {
            Text("Stop the Implementer and its helpers before saving a copy of the files. Check Sessions for recovery steps.")
        } else {
            Button("Save file checkpoint…") { freeze() }.desktopAction(.secondary)
            if let checkpoint = ImplementerHandoff.checkpoint(task: task, session: session) {
                providerChange(checkpoint)
            } else if hasEarlierCheckpoint {
                Text("An earlier Implementer saved a checkpoint for this run. If the files are unchanged, AgentPane can’t assign that checkpoint to the current Implementer. Use a separate draft to continue.")
                followUp
            }
        }
    }

    @ViewBuilder private var followUp: some View {
        Text("A new draft won’t start work or change the original task.")
        if let saved = model.savedProgress.first(where: { $0.belongs(to: task) }) {
            let source = saved.automatic ? "automatic summary" : "manual note"
            Text("The draft includes your \(source) and acceptance criteria. It omits workspace files, private history, terminal output, grants and side questions.")
                .font(.callout).foregroundColor(studio.muted)
            Button("Create a follow-up draft") {
                let request = """
                Follow up on \(task["title"].text) · Task \(task.id) · Run \(saved.attemptID)
                Saved \(source) · \(saved.savedAt.formatted())
                \(saved.summary)

                The original task’s workspace files, terminal output, private history, side questions and permissions are not included. Check the project files before continuing.
                """
                _ = model.newFollowUpDraft(projectID: agent.project.id, taskID: task.id, request: request,
                                           criteria: task["acceptance_criteria"].items.map(\.text))
            }.desktopAction(.secondary).disabled(!scope.current || model.busy)
        } else {
            Text("Choose Save progress to prepare a draft.").font(.callout)
        }
    }

    @ViewBuilder private func providerChange(_ checkpoint: J) -> some View {
        if task["workspace_mode"] != "isolated_worktree" || session["lane_id"] != "default" {
            Text("Provider changes here require a single Implementer in a separate workspace.")
        } else if task["task_access"]["state"].oneOf("active", "blocked") {
            Text("Full access belongs to the original team. Revoke it in the task Overview before changing providers.")
        } else if scope.taskID == task.id && scope.projectID == agent.project.id && scope.sessionID == agent.id {
            HandoffEditor(scope: scope, agent: agent, checkpoint: checkpoint)
                .id([checkpoint.id, session["transcript_epoch"].text])
        } else {
            Button("Open this session to review the handoff") {
                scope.open(.sessions, project: agent.project.id, task: task.id, session: agent.id)
            }
        }
    }

    private func freeze() {
        let body: J = ["kind": "snapshot_freeze", "snapshot_kind": "checkpoint",
                       "attempt_id": session["attempt_id"], "expected_generation_id": session["role_generation_id"]]
        scope.submit("/api/operation", body, "Save file checkpoint",
                     "Capture the current workspace for this stopped Implementer. This starts no agent.\n\(agent.details)\n\(session["launch"]["cwd"].text)") { result in
            guard result["kind"] == "checkpoint", result["attempt_id"] == session["attempt_id"],
                  result["source_role_generation_id"] == session["role_generation_id"] else { return nil }
            return "File checkpoint saved. Verify it before choosing a provider."
        }
    }
}

struct ReplacementCheck {
    let sessionID, epoch, checkpointID: String
    let revision: J

    func matches(_ task: J, state: J) -> Bool {
        let session = state.row("active_sessions", sessionID)
        let setting = task.setting("implementer")
        guard task["lifecycle"] == "in_progress", !task["archived"].flag,
              task["workflow"]["family"] != "single_agent", task["workspace_mode"] == "isolated_worktree",
              !task["task_access"]["state"].oneOf("active", "blocked"),
              session["lane_id"] == "default", session["transcript_epoch"].text == epoch, !epoch.isEmpty,
              setting["revision"] == revision, revision.number != nil,
              setting["config"]["provider"] != session["provider"],
              canFreezeCheckpoint(session: session, task: task, state: state) else { return false }
        return ImplementerHandoff.checkpoint(task: task, session: session)?.id == checkpointID
    }
}

enum ImplementerHandoff {
    static func checkpoint(task: J, session: J) -> J? {
        let latest = session["latest_checkpoint_id"]
        return task["snapshots"].items.last {
            $0["kind"] == "checkpoint" && !$0.id.isEmpty && ($0["complete"].flag || $0["complete"] == 1)
                && (latest.isNull || $0["id"] == latest)
                && $0["attempt_id"] == session["attempt_id"] && $0["attempt_id"] == task["active_attempt"]["id"]
                && $0["source_role_generation_id"] == session["role_generation_id"]
                && $0["source_settings_revision"] == session["config_revision"]
                && !$0["workspace_id"].text.isEmpty && $0["manifest_hash"].text.utf8.count == 64
                && $0["workspace_hash"] == $0["manifest_hash"]
        }
    }

    static func report(_ content: J, task: J, session: J) -> String? {
        let latest = session["latest_invocation_report"]
        guard !latest.id.isEmpty, content["task_id"] == task["id"], content["attempt_id"] == session["attempt_id"],
              content["content_revision"] == task["active_attempt"]["content_revision"],
              let report = content["records"].items.first(where: { $0.id == latest.id }),
              report["kind"] == "report", report["role"] == "implementer", report["outcome"] == latest["outcome"],
              report["created_at"] == latest["created_at"], report.fields["superseded_by_native_turn"] == J.null,
              !report["summary"].text.isEmpty else { return nil }
        return report["summary"].text
    }

    static func accessRow(_ rows: J, task: J, choice: TicketRole) -> J? {
        let setting = task.setting("implementer")
        let matches = rows.items.filter { $0["role"] == "implementer" }
        guard matches.count == 1, let row = matches.first, row["task_id"] == task["id"],
              row["requested_revision"].number != nil, row["requested_revision"] == setting["revision"],
              choice.complete, choice == TicketRole(setting["config"]), choice == TicketRole(row["config"]),
              row["status"] == "supported", row["qualification_contract"] == "functional-v2",
              row["compatibility"]["status"] == "matched", !row["compatibility"]["observed_version"].text.isEmpty,
              row["exact_runtime_authority"].flag, !row["capability_key"].text.isEmpty,
              row["task_profile_source"].oneOf("project_default", "task_override") else { return nil }
        return row
    }

    static func files(_ checkpoint: J) -> String {
        let manifest = checkpoint["manifest"], entries = manifest["entries"].items
        guard let total = manifest["total_entries"].number, total >= entries.count else {
            return "File list unavailable. Verify the workspace before continuing."
        }
        let missing = total - Int64(entries.count)
        var lines = ["\(entries.count) of \(total) entries shown. Ignored files and files outside the workspace are excluded."]
        if missing > 0 { lines.append("\(missing) entries omitted from this preview.") }
        for entry in entries {
            lines.append((entry["deleted"].flag ? "Deleted · " : "") + (entry["path"].text.isEmpty ? "Path unavailable" : entry["path"].text))
        }
        return lines.joined(separator: "\n")
    }
}

@MainActor
private struct HandoffEditor: View {
    @Environment(\.studio) private var studio
    let scope: SessionScope
    let agent: AgentSession
    let checkpoint: J
    @State private var choice = TicketRole(.null)
    @State private var verified: [J] = []
    @State private var access: J = .null
    @State private var accessBinding: [J] = []
    @State private var summary = ""
    @State private var originalSummary = ""
    @State private var omission = ""
    @State private var problem = ""
    @State private var checking = false
    private var task: J { agent.task }
    private var session: J { agent.session }
    private var setting: J { task.setting("implementer") }
    private var savedChoice: TicketRole { TicketRole(setting["config"]) }
    private var source: [J] {
        [task["id"], session["attempt_id"], session["role_generation_id"], session["transcript_epoch"],
         task["active_attempt"]["content_revision"], session["latest_invocation_report"], checkpoint["id"], checkpoint["manifest_hash"]]
    }
    private var binding: [J] {
        source + [task["version"], setting["revision"], choice.config, agent.project["version"], task["task_access"]]
    }

    var body: some View {
        Divider()
        Label("Switch the agent making changes", systemImage: "arrow.left.arrow.right").font(.headline)
        Text(verbatim: "\(agent.providerName) · File checkpoint \(checkpoint["created_at"].localTime) · \(session["launch"]["cwd"].text)")
            .textSelection(.enabled)
        StudioDisclosure("Files and omissions") {
            Text(verbatim: ImplementerHandoff.files(checkpoint)).font(.caption.monospaced())
                .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
        }
        if verified != source {
            Button(checking ? "Checking…" : "Check saved files") { verify() }.desktopAction(.secondary)
                .disabled(checking || !scope.current)
            if !verified.isEmpty { Text("The files or task changed. Check the saved files again to update the summary.") }
        } else {
            editor
        }
        if !problem.isEmpty { Text(verbatim: problem).foregroundColor(studio.colors.warning).textSelection(.enabled) }
    }

    @ViewBuilder private var editor: some View {
        Text("Review what the new agent will receive. It gets this summary, the file checkpoint references, task details and workspace. Private history, Watch output, separate questions and local notes stay out of this summary.")
            .font(.callout)
        if !omission.isEmpty { Text(verbatim: omission).foregroundColor(studio.colors.warning) }
        Text("Handoff summary").font(.headline)
        TextEditor(text: $summary).frame(minHeight: 132).padding(6)
            .overlay(RoundedRectangle(cornerRadius: 8).stroke(studio.border))
            .accessibilityLabel("Handoff summary")
            .protectEdits(scope.model, name: "handoff summary", when: summary != originalSummary)
        if summary.utf8.count > 16384 { Text("Shorten the summary to 16 KiB or less.") }
        if sensitivePermissionText(summary) { Text("Remove credentials before sending.") }
        TicketRoleFields(model: scope.model, role: "implementer", value: $choice)
            .disabled(checking || scope.model.preparation != nil)
        if scope.model.preparation != nil {
            Text("Finish the access check before continuing.")
        } else if !choice.complete || choice.provider == session["provider"].text {
            Text("Choose another provider and its exact model and effort.")
        } else if choice != savedChoice {
            Button("Save provider choice…") { saveChoice() }.desktopAction(.secondary).disabled(checking)
            Text("Save the requested settings for this task. Check access and confirm the switch separately.").font(.callout)
        } else {
            Text("If this profile needs verification, review the proposed test and credit use before it starts.")
                .font(.callout)
            Button(checking ? "Checking…" : "Check new agent’s access") { checkAccess() }.desktopAction(.secondary).disabled(checking)
            if accessBinding == binding, !access.isNull {
                if access["task_profile_source"] == "task_override" && !access["task_profile_activated"].flag {
                    Button("Enable this profile for this task…") { activate() }.desktopAction(.secondary)
                    Text("Check access again after activating this exact profile.").font(.callout)
                } else {
                    StudioBadge("Access checked · " + savedChoice.summary, .success)
                    Button("Change provider…") { changeProvider() }
                        .desktopAction(.primary).disabled(!ready)
                }
            }
        }
    }

    private func verify() {
        checking = true
        problem = ""
        access = .null
        Task {
            defer { checking = false }
            do {
                let body: J = ["kind": "snapshot_verify", "snapshot_id": checkpoint["id"]]
                let reply = try await scope.model.read("/api/operation", body: body)["result"]
                guard reply["verified"].flag else {
                    problem = "The workspace differs from the checkpoint. Inspect the files and save a new checkpoint before switching."
                    let missing = reply["missing_files"].items.map(\.text)
                    if !missing.isEmpty {
                        problem += "\nMissing from the workspace (up to 20 paths)\n" + missing.joined(separator: "\n")
                    }
                    return
                }
                let context = DecisionContext(scope.model, page: .sessions)
                let content = try await context.readReports()
                guard scope.current, context.current, context.task.id == task.id,
                      let progress = RunProgress(task: task, state: scope.state) else { throw DesktopError.stale }
                var text = progress.summary
                var omitted = [String]()
                if let report = ImplementerHandoff.report(content, task: task, session: session), !sensitivePermissionText(report) {
                    text += "\nImplementer report · " + RunProgress.excerpt(report, 6144)
                    if report.utf8.count > 6144 { omitted.append("The report is shortened.") }
                } else {
                    omitted.append("No current Implementer report could be included. Describe the unfinished work.")
                }
                if content["truncated"].flag { omitted.append("Only part of the report history was available.") }
                if text.contains("[…]") { omitted.append("The […] mark identifies shortened text.") }
                if checkpoint["manifest"]["entries_truncated"].flag {
                    omitted.append("Some paths are omitted. Review Files and omissions.")
                }
                omission = omitted.joined(separator: " ")
                summary = text
                originalSummary = text
                choice = savedChoice.provider == session["provider"].text ? TicketRole(.null) : savedChoice
                verified = source
            } catch {
                problem = (error as? DesktopError ?? .stale).localizedDescription
            }
        }
    }

    private func saveChoice() {
        let body = task.taskCommand("set_role_settings", ["role": "implementer", "config": choice.config])
        scope.command(body, "Save provider choice", "\(agent.details)\n\(choice.summary)\nSave the requested settings for the next invocation. This does not start an agent or transfer access.",
                      entity: "task", id: task.id) { result in
            guard result["version"].follows(task["version"]), result["state"] == "settings_pending_next_invocation" else { return nil }
            return "Choice saved. Check the new agent’s access before switching."
        }
    }

    private func checkAccess() {
        access = .null
        problem = ""
        checking = true
        let request = binding
        Task {
            defer { checking = false }
            do {
                let rows = try await scope.model.read("/api/tasks/\(desktopSegment(task.id))/role-preparations")
                guard scope.current, request == binding else { throw DesktopError.stale }
                guard let row = ImplementerHandoff.accessRow(rows, task: task, choice: choice) else {
                    let check = ReplacementCheck(sessionID: agent.id, epoch: session["transcript_epoch"].text,
                                                 checkpointID: checkpoint.id, revision: setting["revision"])
                    scope.model.prepareReplacement(check)
                    return
                }
                let preview = try await RuntimeInspection.inspect([choice.config], model: scope.model)
                guard scope.current, request == binding else { throw DesktopError.stale }
                let local = RuntimeInspection(preview: preview, fullAccess: false)
                if let reason = local.issue(choice.config, expectedVersion: row["compatibility"]["observed_version"].text) {
                    problem = reason
                    return
                }
                accessBinding = request
                access = row
            } catch {
                problem = (error as? DesktopError ?? .stale).localizedDescription
            }
        }
    }

    private func activate() {
        let body = task.taskCommand("activate_task_profile", ["role": "implementer", "settings_revision": setting["revision"]])
        scope.command(body, "Activate for this task", "\(agent.details)\n\(choice.summary)\nEnable this checked profile for a later replacement. The current agent stays unchanged.",
                      entity: "task", id: task.id) { result in
            guard result["version"].follows(task["version"]), result["state"] == "replacement_eligible_at_safe_boundary",
                  result["detail"]["capability_key"] == access["capability_key"] else { return nil }
            return "Profile enabled. Check the new agent’s access again."
        }
    }

    private var ready: Bool {
        scope.current && !checking && verified == source && accessBinding == binding && !access.isNull &&
            (access["task_profile_source"] == "project_default" || access["task_profile_activated"].flag) &&
            !summary.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
            summary.utf8.count <= 16384 && !summary.utf8.contains(0) && !sensitivePermissionText(summary)
    }

    private func changeProvider() {
        guard ready else { return }
        let handoff: J = ["summary": .string(summary), "checkpoint": checkpoint["id"], "manifest_hash": checkpoint["manifest_hash"]]
        let body: J = ["kind": "switch_role_request", "attempt_id": session["attempt_id"], "role": "implementer",
                       "old_generation_id": session["role_generation_id"], "settings_revision": setting["revision"],
                       "snapshot_id": checkpoint["id"], "handoff": handoff, "expected_task_version": task["version"]]
        let detail = """
        Replace \(agent.providerName) with \(choice.summary) for this task. Revoke the old Implementer’s access and retire its provider holds. Any queued guidance can follow the replacement.
        The new agent can edit \(session["launch"]["cwd"].text) and use credits when work resumes. Full access does not transfer.
        \(agent.details)
        Checkpoint \(checkpoint.id) · \(checkpoint["manifest_hash"].text)

        \(summary)
        """
        scope.submit("/api/operation", body, "Change provider", detail, onSuccess: { _ in originalSummary = summary }) { result in
            guard result["state"] == "stopping_old", !result["intent_id"].text.isEmpty else { return nil }
            return "Switch requested. Open Sessions to confirm the new agent started. Open Needs you if work pauses. Delivery is unconfirmed."
        }
    }
}
