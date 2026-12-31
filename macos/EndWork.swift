import SwiftUI

enum EndChoice: String {
    case keep
    case startOver = "start_over"

    var summary: String {
        switch self {
        case .keep: return "End this task without creating a new draft."
        case .startOver: return "Create one unstarted draft with the same dependencies and no permissions."
        }
    }
}

enum EndPhase: String {
    case available, stopping, held, ended, unavailable

    var label: String {
        switch self {
        case .available: return "End task"
        case .stopping: return "Stopping"
        case .held: return "End on hold"
        case .ended: return "Ended"
        case .unavailable: return "End unavailable"
        }
    }

    var inProgress: Bool { self == .stopping || self == .held }
}

struct TaskEnd {
    let row: J
    let phase: EndPhase
    let choice: EndChoice?
    var hasIntent: Bool { row["end_id"].present }

    init?(_ row: J, task: J) {
        guard task["id"].present, row["task_id"] == task["id"], row["version"] == task["version"],
              let version = row["version"].number, version > 0,
              let phase = EndPhase(rawValue: row["phase"].text), row["reason"].isString,
              row["review_key"].isString, (row["workspace_count"].number ?? -1) >= 0,
              row["original"] == true || row["original"] == false,
              case .array(let dependents) = row["dependents"], row.fields["choice"] != nil,
              ["attempt_id", "end_id", "draft_id"].allSatisfy({
                  row.fields[$0] != nil && (row[$0].isNull || row[$0].present)
              }) else { return nil }
        var ids = Set<String>()
        for item in dependents {
            guard item.has("task_id", "title"), item["task_id"] != task["id"],
                  ids.insert(item["task_id"].text).inserted, (item["version"].number ?? 0) > 0,
                  item["started"] == true || item["started"] == false else { return nil }
        }
        let choice = EndChoice(rawValue: row["choice"].text)
        guard row["choice"].isNull || choice != nil else { return nil }
        switch phase {
        case .available:
            guard choice == nil, row["end_id"].isNull, row["draft_id"].isNull else { return nil }
        case .unavailable:
            guard row["draft_id"].isNull else { return nil }
            if row["end_id"].present {
                guard task["lifecycle"] == "ending" else { return nil }
            } else if choice != nil { return nil }
        case .stopping, .held:
            guard task["lifecycle"] == "ending", choice != nil, row["end_id"].present, row["draft_id"].isNull,
                  phase != .held || row["reason"].present else { return nil }
        case .ended:
            guard choice != nil, row["end_id"].present, task["lifecycle"].oneOf("ended", "cancelled"),
                  (choice == .startOver) == row["draft_id"].present, row["draft_id"] != task["id"] else { return nil }
        }
        self.row = row
        self.phase = phase
        self.choice = choice
    }

    func review(in state: J, task: J, project: J) -> [J]? {
        let attempt = task["active_attempt"], workflow = task["workflow"], run = workflow["run"]
        switch phase {
        case .available:
            guard task["lifecycle"].oneOf("backlog", "ready", "in_progress", "implemented", "awaiting_review") else { return nil }
        case .held:
            guard task["lifecycle"] == "ending", hasIntent, choice != nil else { return nil }
        default: return nil
        }
        guard row["task_id"] == task["id"], row["version"] == task["version"], row["review_key"].present,
              row["review_key"].text.utf8.count <= 256, row["version"].number != Int64.max,
              task["project_id"] == project["id"], project.has("repository_identity", "repository_path", "display_name"),
              task["archived"] == false, task["title"].present, !state.agentCheckTaskIDs.contains(task.id),
              task["workspace_mode"].oneOf("isolated_worktree", "main_checkout"),
              workflow.isNull || workflow["workspace_mode"] == task["workspace_mode"],
              task["workspace_mode"] != "main_checkout" || row["original"].flag,
              attempt["human_acceptance_at"].isNull,
              attempt["progression"].acceptanceLabel == nil, run["stage"] != "accepted", run["result"]["state"] != "accepted",
              task.fields["active_attempt"] != nil, attempt.isNull || attempt["id"].present,
              attempt["id"] == row["attempt_id"]
        else { return nil }
        let dependents = row["dependents"].items
        guard let linked = state.dependentTasks(of: task), linked.count == dependents.count, dependents.allSatisfy({ link in
            guard let child = linked[link["task_id"].text], child.matches(link, "version", "title"),
                  let active = child.fields["active_attempt"] else { return false }
            return active.isNull || (link["started"].flag && active["id"].present)
        }) else { return nil }
        // Bind the review to consequential scope. Live output can advance the service revision.
        var pins: [J] = [project["id"], project["display_name"], project["repository_identity"], project["repository_path"],
                task["id"], task["version"], task["title"], task["lifecycle"], attempt["id"], task["workspace_mode"],
                workflow["family"], task["task_access"]["state"], task["task_access"]["grant_id"],
                row["phase"], row["review_key"], row["attempt_id"], row["workspace_count"], row["original"],
                row["choice"], row["end_id"], .array(dependents.sorted { $0["task_id"].text < $1["task_id"].text })]
        let access = task["task_access"]
        if access.pendingLocalDecision { pins.append(access["pending_decision"]["grant_id"]) }
        return pins
    }

    func details(task: J, project: J, state: J) -> String {
        var lines = [task["title"].text, project["display_name"].text + " · " + project["repository_path"].text,
                     "Task · " + task.id]
        lines.append((task["workflow"]["family"] == "single_agent" ? "Single agent" : "TRIP team") +
                     (task.mainCheckout ? " · Original folder · Legacy" : " · Separate workspace"))
        if task.isolatedTask {
            let plan = state.workspacePlan(for: task)
            let attempt = task["active_attempt"]
            lines.append(task.taskConcurrency)
            if plan["branch"].present { lines.append("Starting branch · " + plan["branch"].text) }
            else if attempt["base_revision"].present { lines.append("Starting commit · " + attempt["base_revision"].text) }
        }
        if row["attempt_id"].present {
            lines.append("Attempt · " + row["attempt_id"].text)
            let running = state["active_sessions"].items.filter {
                $0["task_id"] == task["id"] && $0["attempt_id"] == row["attempt_id"] &&
                    $0["status"] == "running" && $0["setup_operation_id"].isNull
            }
            if !running.isEmpty {
                lines.append("Running at review · " + running.map { desktopWords($0["role"].text) }.joined(separator: ", "))
            }
        }
        if task["lifecycle"] == "ready" { lines.append("This task will leave the queue.") }
        if task["task_access"]["state"].oneOf("active", "blocked") {
            lines.append(task["task_access"].accessTitle + " ends with this task. A new draft needs its own authorization.")
        }
        if task["task_access"].pendingLocalDecision {
            lines.append("Ending this task also withdraws its pending local acceptance.")
        }
        lines.append("Argus Prime will stop work on this task and verify that its processes have exited. Local history and any published branch or pull request will stay in place.")
        if row["original"].flag { lines.append("Original folder edits stay in place, including uncommitted changes.") }
        let count = row["workspace_count"].number ?? 0
        lines.append(count == 0 ? "No workspace to keep. History stays available." : "Workspaces kept for inspection · \(count)")
        if !row["dependents"].items.isEmpty {
            let direct = Set(state["tasks"].items.filter { $0.dependencyIDs?.contains(task.id) == true }.map(\.id))
            lines.append("These tasks stay blocked. Only a direct dependency can be released or redirected.")
            for item in row["dependents"].items {
                let link = direct.contains(item["task_id"].text) ? "Direct" : "Indirect"
                let progress = item["started"].flag ? "Already started" : "Not started"
                lines.append("• \(item["title"].text) · \(link) · \(progress)\n\(item["task_id"].text)")
            }
        }
        if phase == .held {
            lines.append(row["reason"].text)
            lines.append("Retry the same End request. If a process can’t be verified, the task stays on hold.")
            if let choice { lines.append(choice.summary) }
        }
        return lines.joined(separator: "\n\n")
    }
}

extension J {
    func taskEnd(for task: J) -> TaskEnd? {
        let rows = self["task_end"].items.filter { $0["task_id"] == task["id"] }
        guard rows.count == 1, let row = rows.first else { return nil }
        return TaskEnd(row, task: task)
    }

    func endBlocksWork(_ task: J) -> Bool {
        task["lifecycle"].oneOf("ending", "ended") || taskEnd(for: task)?.hasIntent == true
    }

    fileprivate func dependentTasks(of task: J) -> [String: J]? {
        guard task.has("id", "project_id"), case .array(let rows) = self["tasks"] else { return nil }
        var tasks: [String: J] = [:], children: [String: [String]] = [:]
        var remaining: [String: Int] = [:], ready: [String] = []
        for candidate in rows where candidate["project_id"] == task["project_id"] {
            guard candidate["id"].present, tasks[candidate.id] == nil, let parents = candidate.dependencyIDs else { return nil }
            tasks[candidate.id] = candidate
            remaining[candidate.id] = parents.count
            if parents.isEmpty { ready.append(candidate.id) }
            for parent in parents { children[parent, default: []].append(candidate.id) }
        }
        guard let root = tasks[task.id], root["version"] == task["version"] else { return nil }
        // Visit each task after all its parents. A missing parent or cycle leaves an incomplete review.
        var affected: Set<String> = [task.id]
        while let id = ready.popLast() {
            remaining[id] = nil
            for child in children[id] ?? [] {
                guard let count = remaining[child], count > 0 else { return nil }
                if affected.contains(id) { affected.insert(child) }
                remaining[child] = count - 1
                if count == 1 { ready.append(child) }
            }
        }
        guard remaining.isEmpty else { return nil }
        affected.remove(task.id)
        return tasks.filter { affected.contains($0.key) }
    }

    var dependencyIDs: Set<String>? {
        guard case .array(let links) = self["dependencies"] else { return nil }
        var ids = Set<String>()
        for link in links {
            guard link["task_id"].present, link["task_id"] != self["id"], ids.insert(link["task_id"].text).inserted
            else { return nil }
        }
        return ids
    }
}

extension DesktopRequest {
    var endsTask: Bool { path == "/api/command" && (kind == "end_task" || kind == "retry_end_task") }
    var redirectsDependency: Bool { path == "/api/command" && kind == "redirect_dependency" }

    func conflictsWithEnd(in state: J) -> Bool {
        guard let body, !endsTask else { return false }
        let command = kind == "workflow" ? body["command"] : body
        let action = command["kind"]
        if action.oneOf("role_resume", "restart_resume") {
            let sessions = kind == "role_resume" ? [command["session_id"]] : command["session_ids"].items
            return sessions.contains { id in
                let session = state.row("active_sessions", id.text)
                return state.endBlocksWork(state.row("tasks", session["task_id"].text))
            }
        }
        guard action.oneOf("start_task", "make_ready", "authorize_task_access", "set_task_access_choices",
                           "authorize_task_access_choices", "approve_workspace_setup", "resume_review_commit", "verify_main_checkout",
                           "set_task_workflow", "set_role_settings", "activate_task_profile", "update_task",
                           "add_dependency", "remove_dependency", "redirect_dependency",
                           "delete_draft_task", "control", "apply_transition", "switch_role_request", "check_run",
                           "progression", "replace_reviewer", "extend_review_budget", "approve_plan", "request_plan_changes",
                           "accept_result", "human_review", "resume_run", "request_rework", "replan_missing_checks",
                           "replan_after_terminal_review", "authorize_check", "reauthorize_attempt_guidance") else { return false }
        if command["task_id"].present && state.endBlocksWork(state.row("tasks", command["task_id"].text)) { return true }
        return command["attempt_id"].present && state["tasks"].items.contains {
            $0["active_attempt"]["id"] == command["attempt_id"] && state.endBlocksWork($0)
        }
    }

    func dependencyReview(in state: J, task: J) -> [J]? {
        guard let body, task["id"] == body["task_id"], task["version"] == body["expected_version"] else { return nil }
        let sourceID = body[redirectsDependency ? "from_task_id" : "depends_on_task_id"]
        let old = state.row("tasks", sourceID.text)
        guard let end = state.taskEnd(for: old), end.phase == .ended,
              state.canChangeDependency(task, after: end) else { return nil }
        var pins = [body, old["id"], old["version"], end.row["end_id"], old["title"], task["title"],
                    task["dependencies"], task["lifecycle"], task["task_access"]]
        if redirectsDependency {
            let target = state.row("tasks", body["to_task_id"].text)
            guard state.redirectTargets(for: task).contains(target) else { return nil }
            pins += [target["id"], target["version"], target["title"], target["dependencies"]]
        }
        return pins
    }

    func confirmedEnd(_ result: J, previous: J, latest: J) -> TaskEnd? {
        guard endsTask, let body, previous["incarnation"] == latest["incarnation"] else { return nil }
        let original = previous.row("tasks", body["task_id"].text)
        let task = latest.row("tasks", original.id)
        guard let prior = previous.taskEnd(for: original), let end = latest.taskEnd(for: task),
              original["version"] == body["expected_version"], result["version"].follows(original["version"]),
              prior.row["review_key"].present, prior.row["review_key"] == body["review_key"],
              prior.phase == (kind == "end_task" ? .available : .held),
              kind != "retry_end_task" || prior.row["end_id"] == body["end_id"],
              task["project_id"] == original["project_id"], task["id"] == result["entity_id"],
              let version = task["version"].number, let acknowledged = result["version"].number,
              version >= acknowledged, end.hasIntent,
              end.row.matches(result["detail"], "choice", "end_id"),
              end.row["choice"] == (kind == "end_task" ? body["choice"] : prior.row["choice"]),
              end.row["end_id"] == (kind == "end_task" ? body["operation_id"] : body["end_id"]) else { return nil }
        if end.row["draft_id"].present {
            let draft = latest.row("tasks", end.row["draft_id"].text)
            guard previous.row("tasks", draft.id).isNull, draft["project_id"] == task["project_id"],
                  draft["lifecycle"] == "backlog", draft["archived"] == false,
                  original.isolatedTask, draft.isolatedTask,
                  draft["workflow"]["allow_parallel"].flag == original["workflow"]["allow_parallel"].flag,
                  draft.fields["active_attempt"] == J.null, latest.startRequest(for: draft.id).isNull,
                  let dependencies = original.dependencyIDs, draft.dependencyIDs == dependencies,
                  draft["task_access"]["grant_id"].isNull, !draft["task_access"]["state"].oneOf("active", "blocked"),
                  !draft["workflow"]["checkout_authorized"].flag, !latest.agentCheckTaskIDs.contains(draft.id)
            else { return nil }
        }
        return end
    }
}

extension J {
    func canChangeDependency(_ task: J, after end: TaskEnd) -> Bool {
        let old = row("tasks", end.row["task_id"].text)
        return task.isolatedTask && end.phase == .ended && taskEnd(for: old)?.row == end.row && old["project_id"] == task["project_id"] &&
            task.dependencyIDs?.contains(old.id) == true &&
            task["lifecycle"].oneOf("backlog", "ready") && task["archived"] == false &&
            task.fields["active_attempt"] == J.null && task["attention"] != "run_next_requested" &&
            !task["task_access"]["state"].oneOf("active", "blocked") && !task["workflow"]["checkout_authorized"].flag &&
            !agentCheckTaskIDs.contains(task.id) && startRequest(for: task.id).isNull && !endBlocksWork(task) &&
            end.row["dependents"].items.contains {
                $0["task_id"] == task["id"] && $0.matches(task, "title", "version") && $0["started"] == false
            } && task["dependencies"].items.contains { $0["task_id"] == old["id"] && $0["verified_at"].isNull }
    }

    func redirectTargets(for task: J) -> [J] {
        let tasks = self["tasks"].items.filter { $0["project_id"] == task["project_id"] }
        guard let descendants = dependentTasks(of: task) else { return [] }
        var excluded = Set(descendants.keys)
        excluded.insert(task.id)
        excluded.formUnion(task["dependencies"].items.map { $0["task_id"].text })
        excluded.formUnion(agentCheckTaskIDs)
        for record in self["task_end"].items where record["end_id"].present {
            excluded.insert(record["task_id"].text)
        }
        return tasks.filter {
            !excluded.contains($0.id) && $0["archived"] == false &&
                $0["lifecycle"].oneOf("backlog", "ready", "in_progress", "implemented", "awaiting_review", "done")
        }
    }
}

@MainActor
extension DesktopModel {
    var endEditBlock: String? {
        if readOnly || !storageAvailable || !formsAvailable { return "Connect and check local draft storage first." }
        if !terminalOwner.isEmpty { return "Finish typing in the terminal first." }
        if pending != nil { return "Check the saved request first." }
        if hasOpenWork || ChangesWindow.editing != nil { return "Finish your open edits first." }
        if taskQueueEditIssue != nil { return "Review this task’s edits in Drafts on this Mac first." }
        if let preparation, preparation.taskID != taskID || preparation.projectID != projectID || preparation.requestID != nil {
            return "Finish the other preparation first."
        }
        if preparingCreation != nil { return "Finish creating the current task first." }
        if addProjectRequest != nil { return "Finish adding the project first." }
        if workspaceIndex.restoreHeld { return "Review the restore hold in Diagnostics first." }
        return nil
    }

    func reviewEnd(_ reviewed: TaskEnd, task: J, project: J, origin: DesktopBinding) {
        var current = origin
        current.revision = binding.revision
        guard current == binding, let end = state.taskEnd(for: self.task), task.id == taskID, project.id == projectID,
              let pins = end.review(in: state, task: self.task, project: self.project),
              reviewed.review(in: state, task: task, project: project) == pins,
              !busy, confirmation == nil, endEditBlock == nil else {
            showError(endEditBlock ?? DesktopError.stale.localizedDescription)
            return
        }
        let retry = end.phase == .held
        var body = task.taskCommand(retry ? "retry_end_task" : "end_task",
                                    ["operation_id": .string(UUID().uuidString), "review_key": end.row["review_key"]])
        if retry { body["end_id"] = end.row["end_id"] } else { body["choice"] = "keep" }
        submit("/api/command", body: body, confirm: retry ? "Retry End" : "End task",
               detail: end.details(task: task, project: project, state: state))
    }
}

@MainActor
struct EndTaskControls: View {
    @ObservedObject var model: DesktopModel
    let task: J
    let project: J

    var body: some View {
        TaskCleanup(model: model, task: task)
        if let end = model.state.taskEnd(for: task), !model.state.agentCheckTaskIDs.contains(task.id) {
            VStack(alignment: .leading, spacing: 8) {
                if end.phase != .available {
                    Label(end.phase.label, systemImage: end.phase == .ended ? "stop.circle" : "clock")
                        .font(.headline).accessibilityAddTraits(.isHeader)
                    if end.row["reason"].present { Text(verbatim: end.row["reason"].text).textSelection(.enabled) }
                }
                if end.phase.inProgress {
                    Text("Work stays blocked until Argus Prime verifies that all processes have stopped.")
                    if (end.row["workspace_count"].number ?? 0) > 0 { Text("The workspace stays reserved.") }
                    if let choice = end.choice { Text(choice.summary) }
                    if end.phase == .held && model.page != .decisions {
                        Button("Review stop and recovery options…") {
                            guard model.state.taskEnd(for: model.task)?.row == end.row, model.taskID == task.id else {
                                model.showError(DesktopError.stale.localizedDescription)
                                return
                            }
                            model.openOverview(.decisions, revision: model.binding.revision, project: project.id, task: task.id)
                        }.desktopAction(.navigation)
                    }
                    Button("Refresh status") { model.refresh() }.disabled(model.busy)
                }
                if end.phase == .ended {
                    if !end.row["reason"].present {
                        Text("History is available. Ending this task did not publish or merge changes.")
                        if model.state.cleanupSummary(task).isNull, let count = end.row["workspace_count"].number, count > 0 {
                            Text("Workspaces kept for inspection · \(count)")
                        }
                    }
                    if end.row["original"].flag { Text("Edits in the Original folder remain in place.") }
                    if end.row["draft_id"].present {
                        let draft = model.state.row("tasks", end.row["draft_id"].text)
                        if draft["project_id"] == project["id"] {
                            taskLink(draft, label: "Open replacement task")
                        } else { Text("The replacement draft is no longer visible.") }
                    }
                    if !end.row["dependents"].items.isEmpty {
                        Text("Waiting for this result").font(.headline)
                        let links = end.row["dependents"].items
                        ForEach(links.indices, id: \.self) { index in
                            let link = links[index]
                            let dependent = model.state.row("tasks", link["task_id"].text)
                            if dependent["project_id"] == project["id"] {
                                taskLink(dependent, label: dependent["title"].text)
                            } else { Text(verbatim: link["title"].text) }
                        }
                    }
                }
                if end.review(in: model.state, task: task, project: project) != nil {
                    reviewButton(end)
                    if let block = model.endEditBlock { Text(verbatim: block).font(.callout) }
                }
            }.fixedSize(horizontal: false, vertical: true)
        }
    }

    func reviewButton(_ end: TaskEnd) -> some View {
        let origin = model.binding
        return Button(end.phase == .held ? "Retry End…" : "End task…") {
            model.reviewEnd(end, task: task, project: project, origin: origin)
        }.desktopAction(.destructive)
            .accessibilityHint("Review affected work, workspaces and dependent tasks before confirming")
            .disabled(model.busy || model.confirmation != nil || model.endEditBlock != nil)
    }

    private func taskLink(_ target: J, label: String) -> some View {
        let origin = model.binding
        return Button(label) {
            guard model.binding == origin else { model.showError(DesktopError.stale.localizedDescription); return }
            model.openOverview(.inbox, revision: origin.revision, project: project.id, task: target.id)
        }.desktopAction(.navigation)
    }
}

@MainActor
struct EndConfirmation: View {
    @ObservedObject var model: DesktopModel
    let review: DesktopConfirmation
    @State private var choice = EndChoice.keep
    @Environment(\.studio) private var studio

    var body: some View {
        let end = model.state.taskEnd(for: model.task)
        VStack(alignment: .leading, spacing: 9) {
            Text(review.retryingEnd ? "Retry ending this task?" : "End this task?")
                .font(.title2.bold()).accessibilityAddTraits(.isHeader)
            Text("Argus Prime will verify that work has stopped. Local history and any published branch or pull request will stay in place.")
                .fixedSize(horizontal: false, vertical: true)
            Text(end?.row["workspace_count"].number == 0
                 ? "No workspace to keep. History stays available."
                 : "History and existing workspaces stay available for inspection.")
                .fixedSize(horizontal: false, vertical: true)
            if end?.row["original"].flag == true {
                Text("Original folder edits stay in place, including uncommitted changes.")
                    .foregroundColor(studio.colors.warning).fixedSize(horizontal: false, vertical: true)
            }
            if let count = end?.row["dependents"].items.count, count > 0 {
                Text(count == 1 ? "One dependent task will stay blocked." : "\(count) dependent tasks will stay blocked.")
                    .font(.headline)
            }
            ScrollView {
                Text(verbatim: review.detail).textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading).padding(10)
            }
            .frame(minHeight: 54, idealHeight: 120, maxHeight: 152)
            .background(studio.colors.canvas, in: RoundedRectangle(cornerRadius: 9))
            .accessibilityLabel("Affected task and dependencies")
            if !review.retryingEnd && model.task.isolatedTask {
                Picker("After work stops", selection: $choice) {
                    Text("Keep workspace").tag(EndChoice.keep)
                    Text("Start over").tag(EndChoice.startOver)
                }.pickerStyle(.radioGroup).fixedSize(horizontal: false, vertical: true)
                Text("Keep workspace ends the task without a copy. Start over creates an unstarted draft with the same dependencies and no permissions. Review its starting branch and Run alone before queueing.")
                    .fixedSize(horizontal: false, vertical: true)
            } else if let choice = end?.choice {
                Text(choice.summary).fixedSize(horizontal: false, vertical: true)
            } else {
                Text("End this task without a copy. To continue, create a new draft and choose a starting branch.")
                    .fixedSize(horizontal: false, vertical: true)
            }
            Divider()
            HStack {
                Button("Cancel") { model.cancelConfirmation() }.keyboardShortcut(.defaultAction)
                Spacer()
                Button(review.title, role: .destructive) {
                    guard model.confirmation?.id == review.id, choice == .keep || model.task.isolatedTask else {
                        model.showError(DesktopError.stale.localizedDescription)
                        return
                    }
                    model.confirm(endChoice: choice)
                }.desktopAction(.destructive).disabled(model.busy || model.endEditBlock != nil)
            }
        }
        .padding(studio.inset).frame(width: 540).frame(maxHeight: 444)
        .onExitCommand { model.cancelConfirmation() }
    }
}

@MainActor
struct EndedDependency: View {
    @ObservedObject var model: DesktopModel
    let task: J
    let source: J
    let end: TaskEnd

    var body: some View {
        let state = model.state
        let origin = model.binding
        let started = end.row["dependents"].items.first { $0["task_id"] == task["id"] }?["started"]
        if end.phase == .unavailable {
            Text("End is on hold. Check the dependency’s status before changing this link.")
        } else if end.phase.inProgress {
            Text("This dependency is stopping. Wait for a verified end before changing this link.")
        } else if state.endBlocksWork(task) {
            Text("This task’s dependencies are retained for inspection. Change them on the replacement draft if you chose Start over.")
        } else if task.mainCheckout {
            Text(retiredCheckoutNotice)
        } else if started == true || !task["active_attempt"].isNull {
            Text("This task has already started. Choose End task and Start over, then change the dependency on the new draft. Review access again before starting it.")
        } else if !state.startRequest(for: task.id).isNull {
            Text("Withdraw Start before changing this dependency.")
        } else if task["task_access"]["state"].oneOf("active", "blocked") {
            Text("Review and revoke this task’s permission in its Overview before changing this dependency.")
        } else if task["workflow"]["checkout_authorized"].flag {
            Text("Review the saved workspace and access before changing this dependency.")
        } else if state.canChangeDependency(task, after: end) {
            Text("The other task ended without acceptance. This task stays blocked until you release or redirect the dependency.")
            let targets = state.redirectTargets(for: task)
            HStack {
                Button("Release dependency…") { change(to: nil, origin: origin) }
                    .accessibilityLabel("Release dependency on " + source["title"].text)
                if !targets.isEmpty {
                    Menu("Redirect to…") {
                        ForEach(targets, id: \.id) { target in
                            let replacement = target["id"] == end.row["draft_id"]
                            Button(target["title"].text + (replacement ? " · Replacement draft" : "")) {
                                change(to: target, origin: origin)
                            }
                        }
                    }.accessibilityLabel("Redirect dependency on " + source["title"].text)
                }
            }.disabled(model.busy || model.confirmation != nil || model.endEditBlock != nil ||
                       model.preparation != nil)
            if let issue = model.endEditBlock { Text(verbatim: issue) }
        } else {
            Text("This link can’t be changed now. Review the task’s status and access, then refresh.")
        }
    }

    private func change(to target: J?, origin: DesktopBinding) {
        guard model.binding == origin, model.task == task, model.state.row("tasks", source.id) == source,
              model.state.taskEnd(for: source)?.row == end.row, model.state.canChangeDependency(task, after: end),
              model.endEditBlock == nil, model.preparation == nil,
              !model.busy, model.confirmation == nil else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let command: J
        let detail: String
        let subject = "“" + task["title"].text + "”"
        let old = "“" + source["title"].text + "”"
        if let target {
            guard model.state.redirectTargets(for: task).contains(target) else {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            command = task.taskCommand("redirect_dependency", ["from_task_id": source["id"], "to_task_id": target["id"]])
            detail = "\(subject) will wait for “\(target["title"].text)” instead of \(old). This changes the link in one step and invalidates readiness. Review the draft before starting."
        } else {
            command = task.taskCommand("remove_dependency", ["depends_on_task_id": source["id"]])
            detail = "\(subject) can proceed without the result of \(old). Other dependencies stay in place. If the task remains queued, Automatic mode can start it."
        }
        var body = command
        body["operation_id"] = .string(UUID().uuidString)
        model.submit("/api/command", body: body, confirm: target == nil ? "Release dependency" : "Redirect dependency",
                     detail: model.project["display_name"].text + "\n" + detail,
                     technicalDetail: [task.id, source.id, target?.id ?? ""].joined(separator: "\n"))
    }
}
