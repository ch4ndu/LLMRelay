import AppKit
import Combine
import SwiftUI
import UniformTypeIdentifiers

private func historyLabel(_ key: String) -> String {
    switch key {
    case "trip": return "TRIP"
    case "agy": return "Antigravity"
    case "task": return "Task"
    case "task_id": return "Task ID"
    case "project_id": return "Project ID"
    case "session_id": return "Session ID"
    case "attempt_id": return "Run ID"
    case "start_date": return "UTC start, included"
    case "end_date": return "UTC end, excluded"
    case "transcript_epoch": return "Session start ID"
    case "unknown_provider_sessions": return "Other or unknown provider sessions"
    case "id": return "ID"
    case "adapter_id": return "Adapter ID"
    case "adapter": return "Adapter ID and hash"
    case "done": return "Completed"
    case "rework_request": return "Changes you requested"
    case "role_result": return "Report"
    case "session.resume.rejected": return "Session resume refused"
    case "attempt.phase.changed": return "Workflow step changed"
    case "task_access.local_accepted": return "Result accepted by Argus Prime on this Mac"
    case "task_access.local_declined": return "Local acceptance declined by Argus Prime"
    case "task_access.decision": return "Task permission decision"
    case "review.result.applied": return "Review result recorded"
    case "human_change": return "User decision"
    case "human_changes": return "User decisions"
    case "human_classification_unavailable": return "Unknown user decisions"
    case "human_acceptance_at": return "Result accepted"
    case "human.command.applied": return "User change applied"
    case "human.command.rejected": return "User change rejected"
    case "scheduled_for_utc": return "Scheduled for"
    default:
        let words = desktopWords(key).replacingOccurrences(of: ".", with: " ")
        return words.prefix(1).uppercased() + words.dropFirst()
    }
}

private extension J {
    var historyValue: String {
        switch self {
        case .int(let n): return String(n)
        case .bool(let b): return b ? "Yes" : "No"
        case .string(let s) where !s.isEmpty: return s
        default: return "Unavailable"
        }
    }

    func historyField(_ key: String) -> String {
        let value = self[key]
        if key == "actor_kind", value == "human" { return "User" }
        if key == "actor_kind", value == "service" { return "Argus Prime" }
        return value.displayField(key) ?? value.historyValue
    }

    func historySummary(_ keys: [String]) -> String {
        keys.map { historyLabel($0) + " " + historyField($0) }.joined(separator: "  ·  ")
    }

    func historyStrings(_ keys: String...) -> Bool {
        keys.allSatisfy { !self[$0].text.isEmpty }
    }

    func historyOptionalStrings(_ keys: [String]) -> Bool {
        keys.allSatisfy { key in
            guard let value = fields[key] else { return false }
            if case .string = value { return true }
            return value.isNull
        }
    }

    var historyBool: Bool { if case .bool = self { return true }; return false }
}

private func historyText(_ text: String) -> some View {
    Text(verbatim: text).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
        .frame(maxWidth: .infinity, alignment: .leading)
}

private struct HistoryNote: View {
    @Environment(\.studio) private var studio
    let text: String

    init(_ text: String) { self.text = text }

    var body: some View {
        historyText(text).font(studio.secondary).foregroundColor(studio.muted)
    }
}

private func historyFields(_ record: J, _ keys: [String]) -> some View {
    VStack(alignment: .leading, spacing: 4) {
        ForEach(keys, id: \.self) { key in
            HStack(alignment: .firstTextBaseline) {
                Text(verbatim: historyLabel(key)).foregroundColor(.secondary)
                    .frame(width: 185, alignment: .leading)
                historyText(record.historyField(key))
            }
        }
    }.modifier(StudioSecondaryFont())
}

enum HistorySection: String, CaseIterable {
    case tasks = "Tasks", activity = "Activity", reports = "Reports", output = "Recorded output"
    case search = "Search", comparisons = "Usage and comparisons"
}

@MainActor
private extension DesktopModel {
    var historyProjectScope: String {
        projectID.isEmpty ? "All tasks in all projects" : "All tasks in " + project["display_name"].text
    }

    func historyIncludes(_ ticket: J, scope: String = "") -> Bool {
        !ticket.isNull && (projectID.isEmpty || ticket["project_id"].text == projectID)
            && (scope.isEmpty || ticket.id == scope)
    }
}

fileprivate struct Recording: Hashable {
    let task: String
    let attempt: String
    let session: String
    let generation: String
    let epoch: String

    func matches(_ row: J) -> Bool {
        row.id == session && row["task_id"].text == task && row["attempt_id"].text == attempt
            && (generation.isEmpty || generation == row["role_generation_id"].text)
    }

    @MainActor
    func isSelected(in model: DesktopModel) -> Bool {
        guard model.page == .history, !model.readOnly, model.taskID == task, model.sessionID == session,
              model.historyIncludes(model.task) else { return false }
        // Older sessions can be reached by an exact historical reference outside the recent list.
        let current = model.state["active_sessions"].items.first { $0.id == session }
        return current.map(matches) ?? true
    }

    func operation(_ kind: String) -> J {
        ["kind": .string(kind), "session_id": .string(session), "transcript_epoch": .string(epoch)]
    }
}

struct HistorySelection {
    var section: HistorySection?
    var showArchived = false
    fileprivate var recording: Recording?

    mutating func selectTask(_ id: String) {
        entireProject = false
        if recording?.task != id { recording = nil }
    }

    var searchText = ""
    var source = ""
    var excludeArchived = false
    fileprivate var appliedSearch: HistoryQuery?
    var cohort = "session"
    var entireProject = false
}

@MainActor
struct HistoryView: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @State private var selectedPastTask: String?

    private var recording: Recording? {
        get { model.history.recording }
        nonmutating set { model.history.recording = newValue }
    }

    private var scope: String {
        model.history.entireProject && (tab == .search || tab == .comparisons) ? "" : model.taskID
    }

    private var tab: HistorySection { model.historySection ?? (model.taskID.isEmpty ? .tasks : .activity) }
    private var scopedTasks: [J] {
        model.state["tasks"].items.filter { model.historyIncludes($0, scope: scope) }
    }

    private var scopeKey: [String] {
        [model.identity?.instanceKey ?? "", model.state["incarnation"].text,
         model.generation.uuidString, model.projectID, model.project["repository_identity"].text, model.taskID]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Picker("History view", selection: model.guardedSelection(Binding(get: { tab }, set: { model.historySection = $0 }))) {
                ForEach(HistorySection.allCases, id: \.self) { section in
                    Text(section == .tasks ? "Done" : section == .output ? "Recordings" : section == .comparisons ? "Usage" : section.rawValue).tag(section)
                }
            }.pickerStyle(.segmented).labelsHidden().controlSize(.large)
                .accessibilityLabel("History view").padding(.horizontal, studio.inset).padding(.top, studio.gap)
            if model.state.isNull || model.readOnly {
                StudioBadge("History unavailable", .pending)
                Text("Check the background service, then refresh the workspace.")
            } else if (!model.projectID.isEmpty && model.project.isNull)
                        || (!model.taskID.isEmpty && (model.projectID.isEmpty || !model.historyIncludes(model.task))) {
                StudioBadge("Selection unavailable", .pending)
                Text("Refresh and choose the project and task again.")
            } else if model.state["projects"].items.isEmpty {
                Label("No projects yet", systemImage: "folder").font(.title3.bold())
                Text("Choose Add project to start keeping task history.")
            } else {
                history.id(scopeKey + [tab.rawValue])
            }
        }
        .onChange(of: scopeKey) { _ in selectedPastTask = nil }
        .foregroundColor(studio.colors.text)
    }

    private var history: some View {
        let rows = tab == .tasks ? pastTasks : scopedTasks
        let focus = tab == .tasks ? (selectedPastTask ?? rows.first?.id) : scope
        let selected = rows.first { $0.id == focus }
        return LibrarySplit(minimumListWidth: tab == .comparisons ? 230 : 290,
                            minimumDetailWidth: tab == .comparisons ? 720 : 620) {
            Text(tab == .tasks ? "Done" : "History").font(studio.title).accessibilityAddTraits(.isHeader)
            Label("Local time", systemImage: "clock").foregroundColor(studio.muted)
            if !model.state["chat"].isNull {
                Button("Chat recordings") { model.openSettings(.chats) }
                    .disabled(!model.terminalOwner.isEmpty || model.busy || model.confirmation != nil)
            }
            if tab == .output {
                sessionList
            } else {
                if tab == .tasks {
                    Toggle("Show archived results", isOn: $model.history.showArchived)
                    HistoryNote("Completed, ended and cancelled tasks. Archived drafts always appear.")
                } else if tab == .search || tab == .comparisons {
                    if !model.taskID.isEmpty {
                        Picker("Scope", selection: model.guardedSelection($model.history.entireProject)) {
                            Text("This task").tag(false)
                            Text("Entire project").tag(true)
                        }.pickerStyle(.segmented).labelsHidden().accessibilityLabel("Scope")
                    }
                    historyText(scope.isEmpty ? model.historyProjectScope : model.task["title"].text).font(.headline)
                }
                taskList(rows, selected: selected)
            }
        } detail: {
            ScrollView {
                VStack(alignment: .leading, spacing: studio.gap) {
                    content(selected)
                }.frame(maxWidth: .infinity, alignment: .leading).padding(1)
            }.id(tab == .tasks ? selected?.id : nil)
        }
    }

    @ViewBuilder private func content(_ selected: J?) -> some View {
        switch tab {
        case .tasks:
            if let selected {
                taskHeader(selected)
                if !selected["active_attempt"].id.isEmpty {
                    StudioDisclosure("Results and reports") { reports(for: selected) }
                }
                if selected["description"].present {
                    Text("Task request").font(.headline)
                    historyText(selected["description"].text)
                }
                HistoryNote("Open Task settings on the task to archive or restore it.")
            } else if !model.taskID.isEmpty {
                Text("This task isn’t listed here. Open Activity or choose All tasks.")
            } else if pastTasks.isEmpty {
                Text("No matching tasks. Check Activity for recent work.")
            } else {
                Text("Choose a task to review its result.")
            }
        case .activity, .reports:
            if model.task.isNull {
                if tab == .activity { recentActivity }
                else { Text("Choose a task to read its reports.") }
            } else {
                taskHeader(model.task)
                if tab == .activity {
                    TaskTimeline(model: model, task: model.task, inspect: inspect)
                        .id(model.state["revision"].text)
                } else {
                    reports(for: model.task)
                }
            }
        case .output:
            if let recording, model.taskID == recording.task {
                Button("Back to recordings") {
                    self.recording = nil
                    if model.sessionID == recording.session { model.sessionID = "" }
                }.desktopAction(.navigation)
                if recording.isSelected(in: model) {
                    RecordedSession(model: model, selection: recording) { epoch in
                        guard recording.isSelected(in: model), self.recording == recording else { return }
                        self.recording = Recording(task: recording.task, attempt: recording.attempt,
                                                   session: recording.session, generation: recording.generation, epoch: epoch)
                    }.id([recording.session, recording.attempt, recording.generation])
                } else {
                    historyText("This session changed or left the recent list. Argus Prime cleared its output from this view.")
                    StudioDisclosure("Previous selection") {
                        HistoryNote("Session \(recording.session)  ·  Start \(recording.epoch)")
                    }
                    let current = model.state["active_sessions"].items.first { $0.id == recording.session }
                    if model.sessionID.isEmpty, UUID(uuidString: recording.epoch) != nil,
                       current.map(recording.matches) ?? true {
                        let reopen = inspect
                        Button("Reopen this recording") { reopen(recording) }.desktopAction(.secondary)
                    } else {
                        HistoryNote("Go back to recordings and choose a session again.")
                    }
                }
            } else {
                Text("Recorded output").font(studio.title).accessibilityAddTraits(.isHeader)
                HistoryNote("Choose a recording to read, search or save its output.")
            }
        case .search: SavedSearch(model: model, text: $model.history.searchText, ticket: scope)
        case .comparisons: HistoryComparisons(model: model, ticket: scope, inspect: inspect)
        }
    }

    private func reports(for task: J) -> some View {
        let attempt = task["active_attempt"]
        return TaskReports(model: model, task: task)
            .id([task.id, attempt.id, attempt["content_revision"].text])
    }

    private func outcomeLabel(_ task: J) -> String {
        if let end = model.state.taskEnd(for: task), end.hasIntent { return end.phase.label }
        let target = task.acceptedDeliveryTarget
        if target.deliveryTargetValid {
            let record = model.readOnly ? J.null : model.state.delivery(for: target)
            return task.acceptedResultLabel(record, notice: model.state.targetNotice(for: task))
        }
        return task.serviceAcceptanceLabel ?? task["active_attempt"]["progression"].acceptanceLabel ?? historyLabel(task["lifecycle"].text)
    }

    private func taskHeader(_ task: J) -> some View {
        let origin = model.binding
        return VStack(alignment: .leading, spacing: studio.gap) {
            historyText(task["title"].text).font(studio.title).accessibilityAddTraits(.isHeader)
            HistoryNote(projectName(task) + "  ·  " + outcomeLabel(task) + (task["archived"].flag ? "  ·  Archived" : ""))
            TargetReviewEntry(model: model, task: task)
            DeliveryStatus(model: model, task: task)
            TaskPlaces(state: model.state, task: task)
            if task.isolatedTask && !model.state.agentCheckTaskIDs.contains(task.id) {
                let plan = model.state.workspacePlan(for: task)
                Text(verbatim: plan.isNull ? "Starting branch and commits unconfirmed." : plan.workspaceRunSummary)
                    .font(studio.secondary).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                if let reason = plan.workspaceReason { Text(verbatim: reason).font(studio.secondary) }
                LocalReviewCommits(model: model, task: task)
            }
            if model.state.taskEnd(for: task)?.phase == .ended {
                EndTaskControls(model: model, task: task, project: model.state.row("projects", task["project_id"].text))
            } else {
                TaskCleanup(model: model, task: task)
            }
            if tab == .tasks {
                HStack {
                    Button("Activity") { open(task, .activity, origin: origin) }
                        .accessibilityLabel("Activity for " + task["title"].text)
                    Button("Reports") { open(task, .reports, origin: origin) }
                        .accessibilityLabel("Reports for " + task["title"].text)
                    Button("Recorded output") { open(task, .output, origin: origin) }
                        .accessibilityLabel("Recorded output for " + task["title"].text)
                    CurrentTaskLink(model: model, taskID: task.id, projectID: task["project_id"].text, showTarget: false)
                }.desktopAction(.navigation)
            }
            if !task["active_attempt"]["progression"].isNull {
                ProgressionSummary(view: task["active_attempt"]["progression"], historyOnly: tab == .tasks || model.state.endBlocksWork(task))
            }
            StudioDisclosure("Task details") { historyFields(task, ["id", "project_id"]) }
            if tab != .tasks {
                HStack {
                    CurrentTaskLink(model: model, taskID: task.id, projectID: task["project_id"].text, showTarget: false)
                    Button("Decisions and checks") {
                        guard model.binding == origin, model.task == task else {
                            model.showError(DesktopError.stale.localizedDescription)
                            return
                        }
                        model.navigate(.decisions)
                    }.desktopAction(.navigation)
                    Button("Recorded output") { model.historySection = .output }.desktopAction(.navigation)
                }
            }
            UsageReading(usage: task["observed_usage"], label: "All runs for this task")
        }
    }

    private var pastTasks: [J] {
        scopedTasks.filter { row in
            (row["lifecycle"].oneOf("done", "cancelled", "ended") && (model.history.showArchived || !row["archived"].flag))
                || (row["lifecycle"] == "backlog" && row["archived"].flag)
        }
    }

    private func taskList(_ rows: [J], selected: J?) -> some View {
        let origin = model.binding
        let section = tab
        return LazyVStack(alignment: .leading, spacing: studio.rowGap) {
            if rows.isEmpty { HistoryNote("No tasks in this view.") }
            ForEach(rows, id: \.id) { row in
                let status = outcomeLabel(row) + (row["archived"].flag ? " · Archived" : "")
                LibraryRow(title: row["title"].text, subtitle: projectName(row) + " · " + status,
                           selected: row.id == selected?.id) {
                    guard origin == model.binding, section == tab else { return }
                    if section == .tasks {
                        if pastTasks.contains(row) { selectedPastTask = row.id }
                    } else if scope != row.id, open(row, section, origin: origin) {
                        model.history.entireProject = false
                    }
                }
            }
        }
    }

    private func projectName(_ task: J) -> String {
        model.state["projects"].items.first { $0.id == task["project_id"].text }?["display_name"].text
            ?? task["project_id"].text
    }

    private var recentActivity: some View {
        let origin = model.binding
        let visible = Dictionary(uniqueKeysWithValues: scopedTasks.map { ($0.id, $0) })
        let events = model.state["history"].items.filter {
            $0["entity_kind"] == "task" && visible[$0["entity_id"].text] != nil
        }
        return VStack(alignment: .leading, spacing: studio.gap) {
            Label("Recent task changes", systemImage: "clock.arrow.circlepath").font(.title3.bold())
            HistoryNote("Choose a task to see all runs, notes and agent activity.")
            if events.isEmpty { Text("No recent changes. Choose a task to check earlier activity.") }
            ForEach(events, id: \.id) { event in
                if let task = visible[event["entity_id"].text] {
                    Divider()
                    Button(task["title"].text) { open(task, .activity, origin: origin) }.desktopAction(.navigation)
                    EventSummary(event: event)
                }
            }
        }
    }

    private var sessionList: some View {
        let readRecording = inspect
        let visible = Dictionary(uniqueKeysWithValues: scopedTasks.map { ($0.id, $0) })
        let sessions = model.state["active_sessions"].items.filter {
            visible[$0["task_id"].text] != nil
        }
        return LazyVStack(alignment: .leading, spacing: studio.gap) {
            Label("Recordings", systemImage: "terminal").font(.title3.bold())
            HistoryNote("To find older recordings, choose a task and open Activity or Usage.")
            if sessions.isEmpty { Text("No recent sessions for this selection.") }
            ForEach(sessions, id: \.id) { row in
                let title = visible[row["task_id"].text]?["title"].text ?? row["task_id"].text
                let status = historyLabel(row["role"].text) + " · " + row.historySummary(["provider", "status", "generation", "updated_at"])
                LibraryRow(title: title, subtitle: status,
                           selected: recording?.matches(row) == true && model.sessionID == row.id) {
                    readRecording(Recording(task: row["task_id"].text, attempt: row["attempt_id"].text,
                                            session: row.id, generation: row["role_generation_id"].text,
                                            epoch: row["transcript_epoch"].text))
                }
                .accessibilityLabel("Read \(historyLabel(row["role"].text)) output for session \(row.id), \(title), \(status)")
                StudioDisclosure("Session details") {
                    historyText(status)
                    HistoryNote(row.historySummary(["id", "attempt_id", "transcript_epoch"]))
                }
            }
        }
    }

    @discardableResult
    private func open(_ task: J, _ destination: HistorySection, origin: DesktopBinding) -> Bool {
        guard model.page == .history, !model.readOnly, !model.busy, model.confirmation == nil,
              model.binding == origin, (tab == .tasks ? pastTasks : scopedTasks).contains(task) else {
            model.showError(DesktopError.stale.localizedDescription)
            return false
        }
        model.openOverview(.history, revision: model.state["revision"].text, project: task["project_id"].text, task: task.id)
        guard model.taskID == task.id, model.projectID == task["project_id"].text, model.sessionID.isEmpty else { return false }
        model.historySection = destination
        recording = nil
        return true
    }

    private var inspect: (Recording) -> Void {
        let origin = model.binding
        let identity = model.identity
        return { selection in
            let session = model.state["active_sessions"].items.first { $0.id == selection.session }
            guard model.page == .history, identity == model.identity, origin == model.binding,
                  let task = scopedTasks.first(where: { $0.id == selection.task }),
                  !selection.attempt.isEmpty, !selection.session.isEmpty,
                  session.map(selection.matches) ?? true else {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            guard open(task, .output, origin: origin) else { return }
            model.sessionID = selection.session
            recording = selection
        }
    }
}

@MainActor
private struct CurrentTaskLink: View {
    @ObservedObject var model: DesktopModel
    let taskID: String
    let projectID: String
    var showTarget = true

    var body: some View {
        let origin = model.binding
        if let task = model.state["tasks"].items.first(where: {
            model.historyIncludes($0) && $0.id == taskID && (projectID.isEmpty || $0["project_id"].text == projectID)
        }) {
            if showTarget { TargetReviewEntry(model: model, task: task) }
            Button("Open task") {
                guard model.binding == origin, model.historyIncludes(task),
                      model.state.row("tasks", taskID) == task else { return }
                model.openOverview(.inbox, revision: origin.revision, project: task["project_id"].text, task: taskID)
            }.desktopAction(.navigation).accessibilityLabel("Open task, " + task["title"].text)
        } else {
            HistoryNote("The current task is unavailable in this selection. Its saved history is still shown.")
        }
    }
}

@MainActor
private struct HistoryRead<Content: View>: View {
    @ObservedObject var model: DesktopModel
    let path: String
    var query: [String: String] = [:]
    var collection: String? = nil
    var check: (J) -> Bool = { _ in true }
    var guidance = "Refresh and try again."
    @ViewBuilder var content: (J) -> Content

    @State private var cursors: [String] = []
    @State private var snapshot: String?
    @State private var page = J.null
    @State private var error = ""
    @State private var request = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if !error.isEmpty {
                StudioBadge("Couldn’t load this page", .error)
                historyText(error)
                HistoryNote(guidance)
                HStack {
                    Button("Try again") { change(cursors) }.desktopAction(.secondary)
                    if !cursors.isEmpty {
                        Button("Back to first page") { change([]) }.desktopAction(.navigation)
                    }
                }
            } else if page.isNull {
                ProgressView("Loading saved history…").controlSize(.small)
            } else {
                if collection != nil {
                    HStack {
                        Button("Previous page") { change(Array(cursors.dropLast())) }.disabled(cursors.isEmpty)
                        Text("Page \(cursors.count + 1)")
                        Button("Next page") { change(cursors + [page["next_cursor"].text]) }
                            .disabled(page["next_cursor"].isNull)
                    }.desktopAction(.navigation)
                }
                content(page).id(request)
            }
        }
        .task(id: request) { await read(request) }
    }

    private func change(_ positions: [String]) {
        cursors = positions
        error = ""
        page = .null
        request += 1
    }

    private func read(_ token: Int) async {
        guard page.isNull else { return }
        var parameters = query
        parameters["cursor"] = cursors.last
        do {
            let result = try await model.read(desktopPath(path, parameters))
            guard token == request, !Task.isCancelled else { return }
            if ["/api/history/search", "/api/history/usage", "/api/history/comparisons"].contains(path) {
                // Older services may ignore unknown filters. Never label project totals as one ticket.
                let scope = path == "/api/history/comparisons" ? result["selection"] : result
                let ticket = scope["task_id"]
                if query["task_id"] != nil, ticket.isNull { throw DesktopError.unsupported }
                guard ticket == (query["task_id"].map(J.string) ?? .null) else { throw DesktopError.invalid }
            }
            if let collection {
                let next = result["next_cursor"]
                guard case .array(let rows) = result[collection], result.historyOptionalStrings(["next_cursor"]),
                      next.isNull || (!rows.isEmpty && !next.text.isEmpty && !cursors.contains(next.text))
                else { throw DesktopError.invalid }
            }
            guard check(result), snapshot == nil || snapshot == result["snapshot"].text else {
                throw DesktopError.stale
            }
            snapshot = result["snapshot"].text
            page = result
        } catch {
            guard token == request, !Task.isCancelled else { return }
            self.error = failureMessage(error as? DesktopError ?? .stale)
        }
    }

    private func failureMessage(_ error: DesktopError) -> String {
        switch error {
        case .refused, .unsupported:
            if path == "/api/history/source" { return "This saved source is unavailable." }
            if query["task_id"] != nil, cursors.isEmpty {
                return "Couldn’t load just this task. Choose Entire project or check for a service update."
            }
            if !cursors.isEmpty { return "This page is unavailable. The saved results may have changed." }
            if query["start_date"] != nil || query["end_date"] != nil {
                return "The service could not return these results. Older services need an update to use local dates."
            }
        default: break
        }
        return error.localizedDescription
    }
}

private let sourceKinds = ["task", "comment", "report", "review", "explorer_decision", "result_acceptance", "rework"]

private extension J {
    @MainActor func reportSource(_ model: DesktopModel, project: String) -> ReportSource? {
        guard validSourceKey, let kind = ReportSource.Kind(rawValue: self["kind"].text) else { return nil }
        return ReportScope.task(model, project: project, task: self["task_id"].text)?
            .source(kind, id, attempt: self["attempt_id"].text)
    }

    var validSourceKey: Bool {
        fields.count == 4 && historyStrings("id", "task_id") && sourceKinds.contains(self["kind"].text)
            && (self["kind"] != "task" || self["id"] == self["task_id"])
            && historyOptionalStrings(["attempt_id"])
            && (["task", "comment"].contains(self["kind"].text) ? self["attempt_id"].isNull : !self["attempt_id"].text.isEmpty)
    }
}

@MainActor
private struct HistoricalSource: View {
    @ObservedObject var model: DesktopModel
    let key: J
    let project: String
    @State private var expanded = false

    var body: some View {
        if key.validSourceKey,
           model.projectID.isEmpty || model.projectID == project {
            Button(expanded ? "Close saved source" : "Read saved " + historyLabel(key["kind"].text).lowercased()) {
                expanded.toggle()
            }.desktopAction(.navigation)
            if expanded {
                HistoryRead(model: model, path: "/api/history/source", query: key.fields.compactMapValues {
                    $0.isNull ? nil : $0.text
                }, check: { result in
                    let hit = result["hit"]
                    guard case .string = result["text"] else { return false }
                    return hit["source"] == key && hit.historyStrings("project_id") && result["truncated"].historyBool
                        && (project.isEmpty || hit["project_id"].text == project)
                }, guidance: "Refresh and open the saved record again. Older records may be missing.") { result in
                    let hit = result["hit"]
                    let source = key.reportSource(model, project: hit["project_id"].text)
                    VStack(alignment: .leading, spacing: 8) {
                        historyText(hit["task_title"].text).font(.headline)
                        HistoryNote(hit.historySummary(["project_name", "created_at", "archived"]))
                        StudioDisclosure("Source details") { historyFields(key, ["task_id", "attempt_id", "kind", "id"]) }
                        HistoryNote("This is the saved version. The task may have changed.")
                        if let source, source.kind == .report {
                            SavedDocuments(model: model, scope: source.scope, source: source)
                        }
                        if result["truncated"].flag { Text("Only an excerpt is available.") }
                        historyText(result["text"].text.isEmpty ? "No text was recorded." : result["text"].text)
                        ReportLinks(model: model, source: source, text: result["text"].text)
                        CurrentTaskLink(model: model, taskID: key["task_id"].text, projectID: hit["project_id"].text)
                    }.studioCard()
                }.id([project, key["task_id"].text, key["attempt_id"].text, key["kind"].text, key.id])
            }
        } else {
            HistoryNote("This source is unavailable for the current selection. Refresh and check the record again.")
        }
    }
}

private struct EventSummary: View {
    @Environment(\.studio) private var studio
    let event: J
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Image(systemName: "clock").foregroundColor(studio.colors.accent)
                historyText(historyLabel(event["event_code"].text)).font(.headline)
            }
            HistoryNote(event["created_at"].localTime + "  ·  " + event.historyField("actor_kind")
                + "  ·  " + historyLabel(event["entity_kind"].text))
            if !event["body"].text.isEmpty { historyText(event["body"].text) }
            if event["detail_truncated"].flag { HistoryNote("Only part of this event was saved.") }
            StudioDisclosure("Event details") {
                historyFields(event, ["id", "event_code", "actor_id", "entity_id", "attempt_id"])
            }
        }
    }
}

@MainActor
private struct TaskTimeline: View {
    @ObservedObject var model: DesktopModel
    let task: J
    let inspect: (Recording) -> Void

    var body: some View {
        HistoryRead(model: model, path: "/api/tasks/\(desktopSegment(task.id))/activity", collection: "events", check: {
            $0["historical_associations_incomplete"].historyBool && $0["events"].items.allSatisfy { event in
                event.historyStrings("id", "entity_kind", "entity_id", "event_code")
                    && (event["entity_kind"] != "task" || event["entity_id"].text == task.id)
            }
        }) { page in
            if page["historical_associations_incomplete"].flag {
                HistoryNote("Older events without a link to this task are unavailable.")
            }
            if page["events"].items.isEmpty { Text("No recorded activity yet.") }
            ForEach(page["events"].items, id: \.id) { event in
                Divider()
                EventSummary(event: event)
                reference(event)
            }
        }
    }

    @ViewBuilder private func reference(_ event: J) -> some View {
        let entity = event["entity_id"].text
        let attempt = event["attempt_id"]
        let kind = event["entity_kind"].text
        if let source = ["role_result": "report", "review_request": "review", "comment": "comment", "task": "task"][kind] {
            let key: J = ["task_id": .string(task.id), "attempt_id": attempt,
                          "kind": .string(source), "id": .string(entity)]
            ReportLinks(model: model, source: key.reportSource(model, project: task["project_id"].text), text: event["body"].text)
            HistoricalSource(model: model, key: key, project: task["project_id"].text)
        } else if kind == "check_run" {
            if let check = model.state["checks"].items.first(where: { $0.id == entity && $0["attempt_id"] == attempt }) {
                StudioDisclosure("Recorded check") {
                    historyFields(check, ["suite_name", "check_id", "status", "exit_code", "freshness_state",
                                          "launch_state", "failure_category", "candidate_hash", "elapsed_millis"])
                }
            } else {
                HistoryNote("This check is outside the recent list. Inspect check evidence in Usage.")
            }
        } else if kind == "session", !attempt.text.isEmpty {
            let session = model.state["active_sessions"].items.first { $0.id == entity }
            Button("Read recorded output") {
                inspect(Recording(task: task.id, attempt: attempt.text, session: entity,
                                  generation: session?["role_generation_id"].text ?? "",
                                  epoch: session?["transcript_epoch"].text ?? ""))
            }.desktopAction(.navigation)
        }
    }
}

@MainActor
private struct TaskReports: View {
    @ObservedObject var model: DesktopModel
    let task: J
    private var scope: ReportScope? { ReportScope.task(model, project: task["project_id"].text, task: task.id) }

    var body: some View {
        let attempt = task["active_attempt"]
        SavedDocuments(model: model, scope: scope)
        Divider()
        Label("Reports", systemImage: "doc.text").font(.title3.bold())
        if attempt.id.isEmpty {
            Text("This task has no runs yet. Reports appear after work starts.")
        } else {
            HistoryNote("Reports for the latest run. Use Search for earlier runs.")
            StudioDisclosure("Run details") { historyFields(attempt, ["id"]) }
            HistoryRead(model: model, path: "/api/tasks/\(desktopSegment(task.id))/content", check: {
                $0["task_id"].text == task.id && $0["attempt_id"].text == attempt.id
                    && $0["content_revision"] == attempt["content_revision"]
                    && $0["records"].items.allSatisfy { row in
                        row.historyStrings("id", "created_at") && ["report", "rework_request"].contains(row["kind"].text)
                    }
            }) { page in
                let input = page["current_input"]
                if !input.isNull {
                    VStack(alignment: .leading, spacing: 8) {
                        StudioBadge("Current request for input", .pending)
                        if input["state"] == "available", input["attempt_id"].text == attempt.id,
                           !input["report"].id.isEmpty, input["report"].id == input["result_id"].text {
                            historyText(input["report"]["summary"].text)
                            ReportLinks(model: model, source: scope?.source(.report, input["result_id"].text, attempt: attempt.id),
                                        text: input["report"]["summary"].text)
                        } else {
                            historyText("The exact question is unavailable. " + historyLabel(input["unavailable_reason"].text))
                        }
                    }
                }
                if page["truncated"].flag {
                    HistoryNote("The service omitted older or oversized records. Search history for saved excerpts.")
                } else if page["records"].items.isEmpty {
                    Text("No reports have been recorded for this run.")
                }
                ForEach(Array(page["records"].items.reversed()), id: \.id) { row in
                    Divider()
                    report(row, attempt: attempt)
                }
            }
            let run = task["workflow"]["run"]
            let review = run["review"]
            if run["attempt_id"].text == attempt.id, !review["findings"].items.isEmpty {
                StudioDisclosure("Reviewer findings") {
                    ForEach(Array(review["findings"].items.enumerated()), id: \.offset) { index, finding in
                        historyText("\(index + 1). " + finding.text)
                        ReportLinks(model: model, source: nil, text: finding.text)
                    }
                }
            }
            ForEach(model.state["controls"].items.filter {
                $0["kind"] == "transition_proposal" && $0["attempt_id"].text == attempt.id
            }, id: \.id) { proposal in
                StudioDisclosure("Proposed next step · " + historyLabel(proposal["state"].text)) {
                    historyFields(proposal["payload"], ["source_phase", "phase", "expected_task_version", "plan_hash", "candidate_hash"])
                }
            }
        }
    }

    @ViewBuilder private func report(_ row: J, attempt: J) -> some View {
        let isReport = row["kind"] == "report"
        let title = isReport ? historyLabel(row["role"].text) + " · " + historyLabel(row["outcome"].text) : "Changes you requested"
        historyText(title).font(.headline)
        HistoryNote(row["created_at"].localTime)
        StudioDisclosure("Record details") { historyFields(row, ["id"]) }
        if !row["superseded_by_native_turn"].isNull {
            HistoryNote("Replaced by a newer reply at " + row["superseded_by_native_turn"]["superseded_at"].localTime)
        }
        historyText(row["summary"].historyValue)
        ReportLinks(model: model, source: isReport ? scope?.source(.report, row.id, attempt: attempt.id) : nil,
                    text: row["summary"].text + "\n" + row["plan"].text)
        if !row["plan"].text.isEmpty && row["plan"] != row["summary"] {
            StudioDisclosure("Plan") { historyText(row["plan"].text) }
        }
        HistoricalSource(model: model, key: ["task_id": .string(task.id), "id": .string(row.id),
            "kind": isReport ? "report" : "rework", "attempt_id": isReport ? attempt["id"] : attempt["parent_attempt_id"]],
            project: task["project_id"].text)
    }
}

fileprivate struct HistoryQuery: Identifiable {
    let id = UUID()
    let revision: String
    let filters: [String: String]
}

@MainActor
private struct SavedSearch: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @Binding var text: String
    let ticket: String
    private var applied: HistoryQuery? {
        get { model.history.appliedSearch }
        nonmutating set { model.history.appliedSearch = newValue }
    }

    private var needle: String { text.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var valid: Bool { (1...256).contains(needle.utf8.count) && model.projectID.utf8.count <= 256 }
    private var filters: [String: String] {
        ["query": needle, "exclude_archived": String(model.history.excludeArchived), "kind": model.history.source,
         "project_id": model.projectID, "task_id": ticket].filter { !$0.value.isEmpty }
    }

    private func search() {
        if valid { applied = HistoryQuery(revision: model.state["revision"].text, filters: filters) }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Label("Search saved records", systemImage: "magnifyingglass").font(.title3.bold())
            HStack {
                TextField("Word or phrase", text: $text).controlSize(.large).desktopFind().onSubmit(search)
                DesktopHelp("Search", "Enter up to 256 UTF-8 bytes. Archived tasks are included unless you exclude them. Choose Source to search a particular type of record. Symbols match exactly and only A–Z ignore case.")
                Button(applied == nil ? "Search" : "Refresh search", action: search)
                    .desktopAction(.primary).disabled(!valid)
            }
            HStack {
                Picker("Source", selection: $model.history.source) {
                    Text("All sources").tag("")
                    ForEach(sourceKinds, id: \.self) { key in Text(historyLabel(key)).tag(key) }
                }.frame(maxWidth: 320)
                Toggle("Exclude archived tasks", isOn: $model.history.excludeArchived)
            }
            if model.projectID.utf8.count > 256 { Text("This project ID is too long to search. Check the project settings.") }
            else if needle.isEmpty { HistoryNote("Enter a word or phrase to search saved records.") }
            else if needle.utf8.count > 256 { Text("Shorten the search to 256 UTF-8 bytes or less.") }
            if let applied, filters == applied.filters {
                let stale = applied.revision != model.state["revision"].text
                if stale {
                    StudioBadge("Previous results", .pending)
                    Text("Choose Refresh search for the latest history.").foregroundColor(studio.muted)
                }
                results(applied.filters).id(applied.id).disabled(stale)
            }
        }
        .onChange(of: filters) { current in
            if applied?.filters != current { applied = nil }
        }
    }

    private func results(_ query: [String: String]) -> some View {
        HistoryRead(model: model, path: "/api/history/search", query: query, collection: "results", check: {
            $0["results"].items.allSatisfy { hit in
                hit["source"].validSourceKey && hit.historyStrings("project_id") && hit["archived"].historyBool
                    && (query["project_id"] == nil || query["project_id"] == hit["project_id"].text)
                    && (ticket.isEmpty || ticket == hit["source"]["task_id"].text)
                    && (query["kind"] == nil || query["kind"] == hit["source"]["kind"].text)
                    && (query["exclude_archived"] != "true" || !hit["archived"].flag)
            }
        }, guidance: "Refresh search before loading more saved sources.") { page in
            let hits = page["results"].items
            if hits.isEmpty {
                Text(ticket.isEmpty ? "No matching records. Try different words or another source."
                    : "No matches for this task. Try different words or choose Entire project.")
            }
            ForEach(hits, id: \.historyHitKey) { hit in
                Divider()
                historyText(hit["task_title"].text).font(.headline)
                HistoryNote(historyLabel(hit["source"]["kind"].text) + "  ·  " + hit["project_name"].text
                    + "  ·  " + hit["created_at"].localTime + (hit["archived"].flag ? "  ·  Archived" : ""))
                historyText(hit["snippet"].text)
                ReportLinks(model: model, source: hit["source"].reportSource(model, project: hit["project_id"].text),
                            text: hit["snippet"].text)
                HistoricalSource(model: model, key: hit["source"], project: hit["project_id"].text)
            }
        }
    }
}

private extension J {
    var historyHitKey: [String] { ["task_id", "attempt_id", "kind", "id"].map { self["source"][$0].text } }
    var historyKey: String { self["key"].text }
}

private struct UsageReading: View {
    let usage: J
    let label: String

    private var summary: String {
        if usage["status"] == "invalid" { return "Some usage records couldn’t be verified. No total available." }
        guard usage["status"] == "observed", let total = usage["counters"]["total_tokens"].number else {
            return "Usage unavailable"
        }
        return "\(total) reported tokens" + (usage["partial"] == false ? "" : " (partial)")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            StudioDisclosure(label + " · " + summary) {
                if usage["status"] == "observed" { tokenCounters(usage["counters"]) }
                historyFields(usage, ["observed_responses", "source", "last_observed_at"])
                HistoryNote("Cached input and reasoning are included in input and output. Billing totals and cost estimates are unavailable.")
            }
            if !usage["reason"].text.isEmpty { HistoryNote(usage["reason"].text) }
        }
    }
}

private func tokenCounters(_ value: J) -> some View {
    historyFields(value, ["total_tokens", "input_tokens", "cached_input_tokens", "cache_write_input_tokens",
                          "output_tokens", "reasoning_output_tokens"])
}

private struct HistoryDateRange {
    let from: Date?
    let through: Date?
    let calendar: Calendar

    // A local day can start after midnight and can be shorter or longer than 24 hours.
    var bounds: [String: String]? {
        var result = [String: String]()
        if let from {
            let start = calendar.startOfDay(for: from)
            guard let instant = utcString(start) else { return nil }
            result["start_date"] = instant
        }
        if let through {
            guard let nextDay = calendar.dateInterval(of: .day, for: through)?.end,
                  let instant = utcString(nextDay) else { return nil }
            if let from, calendar.startOfDay(for: from) >= nextDay { return nil }
            result["end_date"] = instant
        }
        return result
    }

    private func utcString(_ date: Date) -> String? {
        guard let utc = TimeZone(secondsFromGMT: 0) else { return nil }
        let value = date.ISO8601Format(.init(timeZone: utc))
        return value.utf8.count == 20 && value.hasSuffix("Z") ? value : nil
    }

    var summary: String {
        let formatter = DateFormatter()
        formatter.calendar = calendar
        formatter.timeZone = calendar.timeZone
        formatter.dateStyle = .medium
        var labels = [String]()
        if let from { labels.append("From " + formatter.string(from: from)) }
        if let through { labels.append("Through " + formatter.string(from: through)) }
        if labels.isEmpty { labels.append("All dates") }
        labels.append(calendar.timeZone.identifier)
        return labels.joined(separator: "  ·  ")
    }
}

private struct CohortDate: View {
    let title: String
    @Binding var date: Date?
    let calendar: Calendar

    var body: some View {
        HStack {
            Toggle(title, isOn: Binding(get: { date != nil }, set: { date = $0 ? Date() : nil }))
            if let day = date {
                DatePicker(title, selection: Binding(get: { date ?? day }, set: { date = $0 }),
                           displayedComponents: .date)
                    .environment(\.calendar, calendar)
                    .environment(\.timeZone, calendar.timeZone)
                    .labelsHidden().accessibilityLabel(title + " date in " + calendar.timeZone.identifier)
            }
        }
    }
}

@MainActor
private struct HistoryComparisons: View {
    @ObservedObject var model: DesktopModel
    let ticket: String
    let inspect: (Recording) -> Void
    private var cohort: String { model.history.cohort }

    var body: some View {
        if ticket.isEmpty && !model.projectID.isEmpty {
            StudioDisclosure("Usage reported by task") {
                let tasks = model.state["tasks"].items.filter { $0["project_id"].text == model.projectID }
                let measured = tasks.filter {
                    let usage = $0["observed_usage"]
                    return usage["status"] == "observed" && (usage["counters"]["total_tokens"].number ?? -1) >= 0
                }
                HistoryNote("Usage reported for \(measured.count) of \(tasks.count) tasks. Missing or partial counts leave gaps.")
                ForEach(measured, id: \.id) { task in
                    UsageReading(usage: task["observed_usage"], label: task["title"].text)
                }
            }
        }
        Picker("Compare by", selection: model.guardedSelection($model.history.cohort)) {
            Text("Session usage").tag("session")
            Text("Tasks").tag("task")
            Text("Runs").tag("run")
        }.pickerStyle(.segmented).frame(maxWidth: 460)
        ComparisonFilters(model: model, cohort: cohort, ticket: ticket, inspect: inspect).id(cohort)
    }
}

@MainActor
private struct ComparisonFilters: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let cohort: String
    let ticket: String
    let inspect: (Recording) -> Void
    @State private var choices = ["group_by": "project"]
    @State private var start: Date?
    @State private var end: Date?
    @State private var calendar = Calendar.current
    @State private var zoneChanged = false
    @State private var applied: HistoryQuery?

    private var sessions: Bool { cohort == "session" }
    private var creationBasis: String {
        if sessions { return "Session creation date" }
        return cohort == "task" ? "Task creation date" : "Run creation date"
    }

    private func filters(_ range: HistoryDateRange) -> [String: String]? {
        guard let bounds = range.bounds else { return nil }
        var result = choices.mapValues { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
        if !sessions { result["cohort"] = cohort }
        result["project_id"] = model.projectID
        result["task_id"] = ticket
        for (key, instant) in bounds { result[key] = instant }
        return result.filter { !$0.value.isEmpty }
    }

    private func validationError(_ filters: [String: String]?) -> String? {
        if let start, let end, calendar.compare(start, to: end, toGranularity: .day) == .orderedDescending {
            return "Choose an end date on or after the start date."
        }
        guard let filters else { return "This date is outside the supported range. Choose another date." }
        let project = model.projectID
        if project.utf8.count > 256 || project.rangeOfCharacter(from: .controlCharacters) != nil
            || project != project.trimmingCharacters(in: .whitespacesAndNewlines) {
            return "This project ID cannot be used for comparisons. Check the project settings."
        }
        for (key, value) in choices where !value.isEmpty {
            if value.rangeOfCharacter(from: .controlCharacters) != nil {
                return "Remove line breaks or other control characters from \(historyLabel(key))."
            }
            guard let filter = filters[key] else { return "Enter a value for \(historyLabel(key)) or clear the field." }
            if filter.utf8.count > 256 { return "Shorten \(historyLabel(key)) to 256 UTF-8 bytes or less." }
        }
        return nil
    }

    private func updateTimeZone() {
        let current = Calendar.current
        guard current.timeZone != calendar.timeZone else { return }
        calendar = current
        start = nil
        end = nil
        applied = nil
        zoneChanged = true
    }

    private func choice(_ key: String) -> Binding<String> {
        Binding(get: { choices[key] ?? "" }, set: { choices[key] = $0 })
    }

    private func picker(_ key: String, _ options: [String]) -> some View {
        Picker(historyLabel(key), selection: choice(key)) {
            if key != "group_by" { Text("All").tag("") }
            ForEach(options, id: \.self) { value in Text(historyLabel(value)).tag(value) }
        }
    }

    private func field(_ key: String) -> some View {
        HStack {
            Text(historyLabel(key))
            TextField("Exact " + historyLabel(key).lowercased(), text: choice(key))
        }
    }

    var body: some View {
        let range = HistoryDateRange(from: start, through: end, calendar: calendar)
        let query = filters(range)
        let invalid = validationError(query)
        return VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Text("Includes archived tasks. Totals may be incomplete. Costs are unavailable.").font(studio.secondary).foregroundColor(studio.muted)
                DesktopHelp("Usage", "Totals include only recorded usage. Missing or conflicting records can leave gaps. "
                    + (sessions ? "Dates select sessions by their start time. Later responses from those sessions still count."
                        : "Filters match within a run. Outcomes cover the whole task or run. These counts cannot rank providers."))
            }
            HStack {
                picker("group_by", sessions ? ["project", "workflow", "role"]
                    : ["project", "workflow", "preset", "provider", "model", "effort", "profile_revision", "adapter"])
                picker("workflow", sessions ? ["trip", "single_agent", "unknown"] : ["trip", "single_agent"])
            }
            if sessions {
                picker("role", ["manager", "explorer", "plan_reviewer", "implementer", "code_reviewer",
                                "final_verifier", "single_agent", "single_agent_reviewer"])
            } else {
                HStack {
                    picker("preset", ["single_agent", "repository_research", "build_and_review"])
                    picker("provider", ["codex", "claude", "agy"])
                }
                HStack {
                    field("model")
                    field("effort")
                }
                field("profile_revision")
                HStack {
                    field("adapter_id")
                    field("adapter_hash")
                }
            }
            HStack {
                Text(verbatim: creationBasis + "  ·  " + calendar.timeZone.identifier).font(.headline)
                DesktopHelp("Dates", "Both dates include the whole local day. Leave either date off for no limit on that side. A run is one attempt to complete a task.")
            }
            if zoneChanged { Text("The time zone changed and the dates were cleared. Choose dates again or apply all dates.") }
            HStack {
                CohortDate(title: "From", date: $start, calendar: calendar)
                CohortDate(title: "Through", date: $end, calendar: calendar)
                Spacer()
                Button("Apply filters") {
                    guard calendar.timeZone == TimeZone.current else {
                        updateTimeZone()
                        return
                    }
                    guard let query, invalid == nil else { return }
                    zoneChanged = false
                    applied = HistoryQuery(revision: model.state["revision"].text, filters: query)
                }.desktopAction(.primary).disabled(invalid != nil)
            }
            if let invalid { Text(invalid) }
            if let applied, applied.filters == query, invalid == nil {
                let stale = applied.revision != model.state["revision"].text
                if stale { Text("Showing previous totals. Choose Apply filters for the latest numbers.") }
                Divider()
                historyText(creationBasis + "  ·  " + range.summary)
                StudioDisclosure("Filter details") {
                    ForEach(applied.filters.keys.sorted(), id: \.self) { key in
                        HistoryNote(historyLabel(key) + "  ·  " + (applied.filters[key] ?? ""))
                    }
                }
                groups(applied.filters).id(applied.id).disabled(stale)
            }
        }
        .onChange(of: query) { current in
            if applied?.filters != current { applied = nil }
        }
        .onChange(of: invalid) { if $0 != nil { applied = nil } }
        .onReceive(NotificationCenter.default.publisher(for: .NSSystemTimeZoneDidChange).receive(on: RunLoop.main)) { _ in
            updateTimeZone()
        }
    }

    private func groups(_ query: [String: String]) -> some View {
        let path = sessions ? "/api/history/usage" : "/api/history/comparisons"
        return HistoryRead(model: model, path: path, query: query, collection: "groups", check: { page in
            let groups = page["groups"].items
            guard groups.allSatisfy({ !$0.historyKey.isEmpty }) else { return false }
            if query["group_by"] == "project", let project = query["project_id"] {
                guard groups.allSatisfy({ group in
                    sessions ? group.historyKey == project : group["attribution"]["values"] == .array([.string(project)])
                }) else { return false }
            }
            if sessions { return true }
            let selection = page["selection"]
            return page["cohort"].text == cohort && page.historyStrings("snapshot")
                && selection["cursor"].isNull && selection.fields.filter { !$0.value.isNull } == query.mapValues(J.string)
        }, guidance: "Review the filters and choose Apply filters.") { page in
            if !sessions {
                let unit = cohort == "task" ? "Tasks" : "Runs"
                historyText("\(unit) · \(page["displayed_group_units"].historyValue) on this page of \(page["total_selected_units"].historyValue) total")
                StudioDisclosure("Counting, timing and coverage") {
                    historyFields(page, ["date_basis", "outcome_scope", "usage_scope", "timing_scope", "wait_scope"])
                }
            }
            if page["groups"].items.isEmpty { Text("No matches. Check the dates and filters, then choose Apply filters.") }
            ForEach(page["groups"].items, id: \.historyKey) { group in
                Divider()
                if sessions {
                    sessionGroup(group, by: query["group_by"] ?? "")
                } else {
                    WorkflowGroup(model: model, page: page, group: group, inspect: inspect)
                }
            }
        }
    }

    @ViewBuilder private func sessionGroup(_ group: J, by: String) -> some View {
        historyText(by == "project" ? group["label"].text : historyLabel(group.historyKey)).font(.headline)
        historyText(group.historySummary(["sessions", "codex_sessions", "claude_sessions", "unknown_provider_sessions"]))
        HistoryNote(group.historySummary(["sessions_with_observations", "sessions_without_observations"]))
        UsageReading(usage: group["usage"], label: "Session usage")
    }
}

private let evidenceMetrics = ["all", "outcome", "execution", "usage", "human_change", "provider_verdict",
                               "repair", "recovery", "check", "timing"]

@MainActor
private struct WorkflowGroup: View {
    @ObservedObject var model: DesktopModel
    let page: J
    let group: J
    let inspect: (Recording) -> Void
    @State private var metric = "all"
    @State private var expanded = false

    private var label: String {
        let attribution = group["attribution"]
        guard attribution["state"] == "known" else {
            return historyLabel(attribution["state"].historyValue) + " attribution"
        }
        let values = attribution["values"].items.map(\.text)
        if page["selection"]["group_by"] == "project" {
            return model.state["projects"].items.first(where: { $0.id == values.first })?["display_name"].text
                ?? "Project name unavailable"
        }
        return values.joined(separator: ", ")
    }

    var body: some View {
        let counts = group["counts"]
        VStack(alignment: .leading, spacing: 9) {
            historyText(label).font(.title3.bold())
            StudioDisclosure("Group details") {
                HistoryNote(group["attribution"]["state"].historyValue + "  ·  "
                    + group["attribution"]["values"].items.map(\.text).joined(separator: ", "))
            }
            historyText(counts.historySummary(["units", "accepted", "cancelled", "failed", "incomplete"]))
            HistoryNote("Accepted counts can include human exceptions. Check each task’s review history.")
            StudioDisclosure("Changes, checks, timing and coverage") { metrics(counts) }
            HistoryNote(counts.historySummary(["matching_sessions", "sessions_with_usage", "sessions_without_usage"]))
            UsageReading(usage: group["usage"], label: "Matching executions")
            HStack {
                Picker("Evidence", selection: $metric) {
                    ForEach(evidenceMetrics, id: \.self) { value in
                        Text(value == "all" ? "All facts" : historyLabel(value)).tag(value)
                    }
                }.frame(maxWidth: 330)
                Button(expanded ? "Close evidence" : "Inspect evidence") { expanded.toggle() }
                    .desktopAction(.navigation)
                    .accessibilityLabel((expanded ? "Close evidence for " : "Inspect evidence for ") + label)
            }
            if expanded {
                if let encoded = try? JSONEncoder().encode(page["selection"]), encoded.count <= 4096 {
                    evidence(String(decoding: encoded, as: UTF8.self)).id(metric)
                } else {
                    Text("Too many records to show. Narrow the dates or add a filter, then choose Apply filters.")
                }
            }
        }
    }

    private func metrics(_ counts: J) -> some View {
        VStack(alignment: .leading, spacing: 7) {
            historyText(counts.historySummary(["human_changes", "human_classification_unavailable"]))
            historyText(counts.historySummary(["provider_verdicts", "provider_negative_verdicts", "provider_classification_unavailable"]))
            historyText(counts.historySummary(["repairs_authorized", "repairs_started", "repair_classification_unavailable", "infrastructure_recoveries"]))
            HistoryNote("Counts can overlap. A repair start does not establish completion. Missing classifications remain unknown.")
            historyText(counts.historySummary(["selected_checks", "unknown_check_matrices", "checks_passed", "checks_failed",
                                              "checks_running", "checks_not_run", "checks_stale", "checks_unavailable"]))
            HistoryNote("No checks selected means zero. Missing records mean unknown. Accepted results keep their original check records.")
            historyText(counts.historySummary(["complete_execution_epochs", "missing_execution_epochs",
                                              "ongoing_execution_epochs", "never_executed_epochs"]))
            ForEach(["elapsed_to_acceptance", "observed_execution_intervals", "known_partial_execution_intervals",
                     "recorded_recovery_waits", "check_execution"], id: \.self) { key in
                let duration = group[key]
                VStack(alignment: .leading, spacing: 2) {
                    historyText(historyLabel(key) + " (ms) · Sum " + duration["sum_millis"].historyValue
                        + " · Mean " + duration["mean_millis"].historyValue)
                    HistoryNote(duration.historySummary(["complete_samples", "unavailable_samples", "ongoing_samples"]))
                }
            }
        }
    }

    private func evidence(_ selection: String) -> some View {
        let query = ["selection": selection, "snapshot": page["snapshot"].text, "group": group.historyKey, "metric": metric]
        return HistoryRead(model: model, path: "/api/history/comparisons/evidence", query: query, collection: "rows", check: {
            $0["snapshot"] == page["snapshot"] && $0["rows"].items.allSatisfy(validRow)
        }, guidance: "Choose Apply filters to refresh the comparison before inspecting evidence.") { result in
            let rows = result["rows"].items
            HistoryNote("Group evidence · \(rows.count) of \(result["total_rows"].historyValue) records on this page.")
            if rows.isEmpty {
                Text("No evidence was recorded for this measure. The count may be unknown.")
            }
            ForEach(rows, id: \.historyKey) { row in
                EvidenceRecord(model: model, row: row, project: page["selection"]["project_id"].text, inspect: inspect)
            }
        }
    }

    private func validRow(_ row: J) -> Bool {
        guard row.historyStrings("key", "unit_id", "task_id"), row.historyOptionalStrings(["attempt_id"]),
              row["recipe_attribution"].validHistoryOrigin, row["truncated"].historyBool,
              row["fact"].historyStrings("kind") else { return false }
        if !page["selection"]["task_id"].isNull, page["selection"]["task_id"] != row["task_id"] { return false }
        if let ticket = model.state["tasks"].items.first(where: { $0["id"] == row["task_id"] }),
           !page["selection"]["project_id"].isNull,
           ticket["project_id"] != page["selection"]["project_id"] { return false }
        if page["cohort"] == "task" { return row["unit_id"] == row["task_id"] }
        return row["attempt_id"].isNull || row["unit_id"] == row["attempt_id"]
    }
}

private extension J {
    var validHistoryOrigin: Bool {
        if isNull { return true }
        let schedule = !self["schedule_id"].isNull
        let occurrence = !self["occurrence_id"].isNull
        let authorized = !self["authorization_id"].isNull
        let outcomes = ["task_created", "skipped_ineligible", "missed", "waiting", "held", "reserved",
                        "running", "stop_requested", "review_ready", "finished", "recovery_required"]
        guard case .string = self["recipe_title"] else { return false }
        return historyStrings("recipe_revision_id")
            && historyOptionalStrings(["schedule_id", "scheduled_for_utc", "occurrence_id", "authorization_id",
                                       "root_attempt_id", "occurrence_outcome", "occurrence_reason"])
            && schedule == !self["scheduled_for_utc"].isNull && occurrence == !self["occurrence_outcome"].isNull
            && (!occurrence || (schedule && outcomes.contains(self["occurrence_outcome"].text)))
            && (!authorized || occurrence) && (self["root_attempt_id"].isNull || authorized)
    }
}

@MainActor
private struct EvidenceRecord: View {
    @ObservedObject var model: DesktopModel
    let row: J
    let project: String
    let inspect: (Recording) -> Void

    var body: some View {
        let fact = row["fact"]
        let source = row["source"]
        let taskID = row["task_id"].text
        let ticket = model.state["tasks"].items.first { $0.id == taskID }
        VStack(alignment: .leading, spacing: 8) {
            let title = ticket?["title"].text ?? "Task name unavailable"
            historyText(title + "  ·  " + historyLabel(fact["kind"].text)).font(.headline)
            StudioDisclosure("Evidence details") {
                HistoryNote(row.historySummary(["unit_id", "task_id", "attempt_id"]))
                details(fact)
            }
            if row["truncated"].flag { Text("Only part of this record is available.") }
            if row["recipe_attribution"].isNull {
                HistoryNote("Template and schedule origin unavailable.")
            } else {
                StudioDisclosure("Recorded template and schedule origin") {
                    historyFields(row["recipe_attribution"], ["recipe_title", "recipe_revision_id", "schedule_id",
                        "scheduled_for_utc", "occurrence_id", "authorization_id", "root_attempt_id",
                        "occurrence_outcome", "occurrence_reason"])
                    HistoryNote("A template or schedule shows how a task was created. It doesn’t tell you whether the task ran or succeeded.")
                }
            }
            if !source.isNull {
                if source["task_id"] == row["task_id"] && source["attempt_id"] == row["attempt_id"] {
                    HistoricalSource(model: model, key: source, project: ticket?["project_id"].text ?? project)
                } else {
                    Text("This saved source does not match the task and run. Refresh the comparison.")
                }
            }
            if let ticket, model.historyIncludes(ticket) { links(fact) }
            CurrentTaskLink(model: model, taskID: taskID, projectID: project)
        }.studioCard()
    }

    @ViewBuilder private func details(_ fact: J) -> some View {
        switch fact["kind"].text {
        case "outcome":
            historyFields(fact, ["outcome", "lifecycle", "run_status", "archived", "human_acceptance_at"])
        case "run":
            historyFields(fact, ["status", "workflow", "preset", "created_at", "human_acceptance_at", "candidate_hash", "selection_revision"])
        case "execution":
            historyFields(fact, ["role_generation_id", "session_id", "transcript_epoch", "matching"])
            historyFields(fact["identity"], ["provider", "model", "effort", "profile_revision", "profile_hash",
                "settings_revision", "adapter_id", "adapter_hash", "executable_version", "compatibility_revision"])
            UsageReading(usage: fact["usage"], label: "Execution")
        case "usage_observation":
            historyFields(fact, ["provider", "native_thread_id", "native_turn_id", "response_id", "session_id",
                "transcript_epoch", "role_generation_id", "accepted_hook_event_id", "invalid", "received_at",
                "owner_task_id", "owner_attempt_id", "source_version", "contract_revision"])
            if fact["invalid"] == false { tokenCounters(fact["counters"]) }
            else { Text("This observation cannot support a usage total.") }
        case "classification_unavailable": historyFields(fact, ["metric", "reason"])
        case "human_change": historyFields(fact, ["decision_id", "child_attempt_id"])
        case "provider_verdict": historyFields(fact, ["decision_id", "result_id", "verdict"])
        case "repair":
            historyFields(fact, ["authorization_id", "originating_decision_id", "started_session_id", "classification_reason"])
            HistoryNote("Authorization alone cannot establish a repair start or completion.")
        case "recovery":
            historyFields(fact, ["recovery_id", "session_id", "state", "reason", "created_at", "resolved_at", "elapsed_millis", "ongoing"])
        case "check":
            historyFields(fact, ["check_id", "state", "selection_revision", "receipt_id", "selected", "candidate_hash",
                "inputs_hash", "elapsed_millis", "reason", "recorded_status", "freshness_state", "launch_state", "exit_code"])
        case "unknown_check_matrix": historyFields(fact, ["reason"])
        case "timing":
            historyFields(fact["invocation"], ["state", "evidence_basis", "session_id", "role_generation_id",
                "transcript_epoch", "process_identity_hash", "start_boundary_id", "end_boundary_id",
                "observed_start", "observed_end", "elapsed_millis", "unavailable_reason"])
        case "boundary":
            historyFields(fact, ["boundary_id", "session_id", "transcript_epoch", "process_identity_hash", "boundary_kind", "observed_at"])
        case "boundary_conflict":
            historyFields(fact, ["boundary_id", "fact_hash", "observed_at"])
        case "task_timing":
            historyFields(fact, ["state", "elapsed_millis", "first_start_coverage_complete", "reason"])
        default: Text("This service returned an unsupported evidence type.")
        }
    }

    @ViewBuilder private func links(_ fact: J) -> some View {
        let binding = fact["kind"] == "timing" ? fact["invocation"] : fact
        if ["execution", "timing", "boundary"].contains(fact["kind"].text),
           binding.historyStrings("session_id", "transcript_epoch"), row.historyStrings("attempt_id") {
            Button("Read this recording") {
                inspect(Recording(task: row["task_id"].text, attempt: row["attempt_id"].text,
                                  session: binding["session_id"].text, generation: binding["role_generation_id"].text,
                                  epoch: binding["transcript_epoch"].text))
            }.desktopAction(.navigation)
        }
        if fact["kind"] == "recovery", let item = model.state["attention"].items.first(where: { item in
            let target = item["target"]
            return target["kind"] == "recovery_record" && target["recovery_id"] == fact["recovery_id"]
                && target["task_id"] == row["task_id"] && target["attempt_id"] == row["attempt_id"]
                && (project.isEmpty || target["project_id"].text == project)
        }) {
            Button("Review current recovery in Decisions") {
                model.openAttention(item["target"], id: item.id)
            }.desktopAction(.navigation)
        }
    }
}

@MainActor
private struct RecordedSession: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let selection: Recording
    let selectEpoch: (String) -> Void
    @State private var discovered: [String] = []
    @State private var firstOutput = [String: J]()
    @State private var gapCount: Int?
    @State private var finding = false
    @State private var error = ""
    @State private var outputQuery = ""

    private var current: J {
        model.state["active_sessions"].items.first(where: selection.matches) ?? .null
    }
    private var epoch: String { selection.epoch }
    private var epochs: [String] {
        var result = discovered
        for value in [selection.epoch, current["transcript_epoch"].text] where !value.isEmpty && !result.contains(value) {
            result.append(value)
        }
        return result
    }

    var body: some View {
        let session = current
        let latest = session["transcript_epoch"].text
        let prior = !epoch.isEmpty && !latest.isEmpty && epoch != latest
        let ended = ["exited", "launch_failed"].contains(session["status"].text)
        VStack(alignment: .leading, spacing: studio.gap) {
            historyText(model.task["title"].text).font(.headline)
            HistoryNote(model.project["display_name"].text)
            StudioDisclosure("Recording details") {
                HistoryNote("Run \(selection.attempt)\nSession \(selection.session)\nSelected start \(epoch.isEmpty ? "unavailable" : epoch)")
            }
            if session.isNull {
                HistoryNote("This session is outside the recent list. Its status and recording coverage are unknown.")
            } else {
                historyText(session.historySummary(["role", "provider", "status", "capture_state"]))
                if session["capture_state"] == "failed" { Text("Recording stopped early. Later output may be missing.") }
                if prior { Text("You’re viewing an earlier recording. Choose the latest one for newer output.") }
                StudioDisclosure("Session details and usage") {
                    historyFields(session, ["role_generation_id", "generation", "generation_status", "updated_at",
                                            "transcript_epoch", "exit_code", "readiness"])
                    UsageReading(usage: session["observed_usage"]["session"], label: "Entire session")
                    UsageReading(usage: session["observed_usage"]["current_turn"], label: "Latest accepted turn")
                }
            }
            startPicker(latest: latest)
            if let gapCount {
                HistoryNote("Recordings with saved output · \(discovered.count)  ·  Gaps · \(gapCount). Older output may have been removed.")
            }
            if !error.isEmpty {
                StudioBadge("Couldn’t find earlier recordings", .error)
                historyText(error)
                HistoryNote("Check the service and choose Find earlier recordings again.")
            }
            if UUID(uuidString: epoch) != nil {
                VStack(alignment: .leading, spacing: studio.gap) {
                    PagedOutput(model: model, selection: selection, final: ended || prior)
                    Divider()
                    SavedOutput(model: model, selection: selection, captureFailed: session["capture_state"] == "failed",
                                query: $outputQuery)
                    Divider()
                    HistoryPanes(model: model, selection: selection)
                }.id(selection)
            } else {
                Text("Choose Find earlier recordings to look for saved output.")
            }
        }
        .task(id: finding) { if finding { await discover() } }
    }

    private func startPicker(latest: String) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Picker("Recording", selection: Binding(get: { epoch }, set: { selectEpoch($0) })) {
                    if epoch.isEmpty { Text("Choose a recording").tag("") }
                    ForEach(epochs, id: \.self) { value in
                        let label = firstOutput[value].map { "Output from " + $0.localTime } ?? "Start"
                        Text(verbatim: "\(label) · \(value.prefix(8))" + (latest == value ? " (latest)" : "")).tag(value)
                    }
                }
                DesktopHelp("Session starts", "A session can restart during one task run. Times show the first saved output for each start. Choosing a start changes what you read, search and save.")
            }
            HistoryNote("The same session can restart during a run. Each start has its own output.")
            Button(finding ? "Finding earlier recordings…" : "Find earlier recordings") {
                finding = true
            }.desktopAction(.secondary).disabled(finding)
        }
    }

    private func discover() async {
        defer { finding = false }
        error = ""
        discovered = []
        firstOutput = [:]
        gapCount = nil
        var epochs = [String]()
        var times = [String: J]()
        var gaps = 0
        var afterEpoch = J.null
        var after: Int64 = 0
        var seen = Set<String>()
        do {
            while true {
                let body: J = ["kind": "transcript", "session_id": .string(selection.session),
                               "after_epoch": afterEpoch, "after_sequence": .int(after), "limit_bytes": 524288]
                let response = try await model.read("/api/operation", body: body)
                try Task.checkCancellation()
                let page = response["result"]
                for frame in page["frames"].items {
                    let value = frame["epoch"].text
                    if frame["gap"].flag { gaps += 1 }
                    else if UUID(uuidString: value) != nil && times[value] == nil {
                        epochs.append(value)
                        times[value] = frame["captured_at"]
                    }
                }
                if !page["has_more"].flag { break }
                guard let next = page["next_sequence"].number, page.historyStrings("next_epoch"),
                      seen.insert(page["next_epoch"].text + "/" + String(next)).inserted else { throw DesktopError.invalid }
                after = next
                afterEpoch = page["next_epoch"]
            }
            discovered = epochs
            firstOutput = times
            gapCount = gaps
        } catch {
            if !Task.isCancelled { self.error = (error as? DesktopError ?? .stale).localizedDescription }
        }
    }
}

// Keep split UTF-8 and terminal controls across frames and pages, as in recorded_history_text.
private struct RecordedDecoder {
    private enum Mode { case text, escape, intermediate, csi, osc, oscEscape, string, stringEscape }
    private var mode = Mode.text
    private var pending = [UInt8]()
    private var previousEpoch: String?
    private var previousCR = false

    mutating func decode(_ frames: [J], final: Bool) -> String {
        var output = ""
        for frame in frames {
            let epoch = frame["epoch"].text
            let suffix = " at exact epoch \(epoch), frame \(frame["sequence"].historyValue)]\n"
            if let previousEpoch, previousEpoch != epoch {
                reset(&output)
                output += "\n[recorded output changed" + suffix
            }
            if frame["gap"].flag {
                reset(&output)
                output += "\n[recorded output gap" + suffix
            }
            previousEpoch = epoch
            if frame["encoding"] == "utf8" {
                finish(&output)
                for scalar in frame["data"].text.unicodeScalars { emit(scalar, into: &output) }
            } else if frame["encoding"] == "base64", let bytes = Data(base64Encoded: frame["data"].text),
                      bytes.base64EncodedString() == frame["data"].text {
                for byte in bytes { push(byte, into: &output) }
            } else {
                reset(&output)
                output += "[recorded output frame could not be decoded]\n"
            }
        }
        if final { finish(&output) }
        return output
    }

    private mutating func finish(_ output: inout String) {
        if !pending.isEmpty {
            pending.removeAll(keepingCapacity: true)
            emit("\u{fffd}", into: &output)
        }
    }

    private mutating func reset(_ output: inout String) {
        finish(&output)
        mode = .text
        previousCR = false
    }

    private mutating func push(_ byte: UInt8, into output: inout String) {
        if let first = pending.first {
            if (0x80...0xbf).contains(byte) {
                pending.append(byte)
                let size = first < 0xe0 ? 2 : first < 0xf0 ? 3 : 4
                if pending.count == size {
                    emit(String(bytes: pending, encoding: .utf8)?.unicodeScalars.first ?? "\u{fffd}", into: &output)
                    pending.removeAll(keepingCapacity: true)
                }
                return
            }
            finish(&output)
        }
        switch byte {
        case 0...0x9f: emit(Unicode.Scalar(byte), into: &output)
        case 0xc2...0xf4: pending.append(byte)
        default: emit("\u{fffd}", into: &output)
        }
    }

    private mutating func emit(_ scalar: Unicode.Scalar, into output: inout String) {
        let c = scalar.value
        let pairedLF = previousCR && c == 10
        previousCR = mode == .text && c == 13
        if pairedLF { return }
        switch mode {
        case .text:
            switch c {
            case 27: mode = .escape
            case 0x9b: mode = .csi
            case 0x9d: mode = .osc
            case 0x90, 0x98, 0x9e, 0x9f: mode = .string
            case 13: output.append("\n")
            case 9, 10, 32...126, 160...: output.unicodeScalars.append(scalar)
            default: break
            }
        case .escape, .intermediate:
            if c == 27 { mode = .escape }
            else if (32...47).contains(c) { mode = .intermediate }
            else if mode == .intermediate { mode = .text }
            else if scalar == "[" { mode = .csi }
            else if scalar == "]" { mode = .osc }
            else if [80, 88, 94, 95].contains(c) { mode = .string }
            else { mode = .text }
        case .csi:
            if (64...126).contains(c) { mode = .text }
        case .osc, .string:
            if c == 0x9c || (mode == .osc && c == 7) { mode = .text }
            else if c == 27 { mode = mode == .osc ? .oscEscape : .stringEscape }
        case .oscEscape, .stringEscape:
            if c == 0x9c || scalar == "\\" { mode = .text }
            else if c != 27 { mode = mode == .oscEscape ? .osc : .string }
        }
    }
}

private struct OutputPage {
    let decoder: RecordedDecoder
    let text: String
    let gaps: Int
    let next: Int64
    let more: Bool

    static func read(_ result: J, epoch: String, after: Int64, previous: RecordedDecoder, final: Bool) async throws -> OutputPage {
        let frames = result["frames"].items
        let more = result["has_more"].flag
        guard result["next_epoch"].text == epoch, let next = result["next_sequence"].number,
              !more || next > after else { throw DesktopError.invalid }
        var last = after
        var gaps = 0
        for frame in frames {
            if frame["gap"].flag {
                gaps += 1
                continue
            }
            guard frame["epoch"].text == epoch, let sequence = frame["sequence"].number,
                  sequence > last else { throw DesktopError.invalid }
            last = sequence
        }
        guard next == last else { throw DesktopError.invalid }
        var decoder = after == 0 ? RecordedDecoder() : previous
        let text = decoder.decode(frames, final: final && !more)
        return OutputPage(decoder: decoder, text: text, gaps: gaps, next: next, more: more)
    }
}

@MainActor
private struct PagedOutput: View {
    @ObservedObject var model: DesktopModel
    let selection: Recording
    let final: Bool
    @State private var decoder = RecordedDecoder()
    @State private var through: Int64 = 0
    @State private var gaps = 0
    @State private var output = ""
    @State private var more = false
    @State private var load: Load? = .page
    @State private var error = ""
    private enum Load { case page, all }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            StudioBadge("Read-only recording")
            HistoryNote("This view can’t send commands to the agent.")
            if through > 0 {
                if gaps > 0 { Text("Some output is missing. The recording shows \(gaps) gaps.") }
                OutputText(text: output, title: "Recorded output").frame(height: 265)
                historyText("Through frame \(through). " + (more ? "More saved output is available." :
                    final ? "Recording has ended." : "More output may arrive."))
            } else if load == nil && error.isEmpty {
                Text("This recording has no saved output. Choose another recording or check again later.")
            }
            if !error.isEmpty {
                StudioBadge("Couldn’t load recorded output", .error)
                historyText(error)
                HistoryNote(through > 0 ? "Only earlier pages are shown. Retry this page or reload from the start."
                    : "Reload from the start or prepare an export below.")
            }
            if load != nil {
                ProgressView("Loading output…").controlSize(.small)
            } else {
                HStack {
                    Button("Reload from start") {
                        clearOutput()
                        load = .page
                    }
                    if !error.isEmpty && through > 0 {
                        Button("Retry page") { load = .page }
                    } else if more {
                        Button("Load more") { load = .page }
                        Button("Load remaining output") { load = .all }
                    } else if !final && error.isEmpty && through > 0 {
                        Button("Check for newer output") { load = .all }
                    }
                }.desktopAction(.secondary)
            }
        }
        .task(id: load) { if let load { await fetch(load) } }
    }

    private func clearOutput() {
        through = 0
        output = ""
        gaps = 0
        more = false
        decoder = RecordedDecoder()
    }

    private func fetch(_ mode: Load) async {
        defer { load = nil }
        error = ""
        do {
            repeat {
                var body = selection.operation("history_page")
                body["after_sequence"] = .int(through)
                body["limit_bytes"] = 524288
                let reply = try await model.read("/api/operation", body: body)
                let page = try await OutputPage.read(reply["result"], epoch: selection.epoch, after: through,
                                                     previous: decoder, final: final)
                try Task.checkCancellation()
                guard selection.isSelected(in: model) else { throw DesktopError.stale }
                decoder = page.decoder
                if through == 0 {
                    output = page.text
                    gaps = page.gaps
                } else {
                    output += page.text
                    gaps += page.gaps
                }
                through = page.next
                more = page.more
            } while mode == .all && more
        } catch {
            if !Task.isCancelled {
                if case DesktopError.unavailable = error {
                    more = false
                } else {
                    clearOutput()
                }
                self.error = (error as? DesktopError ?? .stale).localizedDescription
            }
        }
    }
}

private struct OutputText: NSViewRepresentable {
    @Environment(\.studio) private var studio
    let text: String
    let title: String

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        if let view = scroll.documentView as? NSTextView {
            view.isEditable = false
            view.isRichText = false
            view.usesFindBar = true
            view.setAccessibilityLabel(title)
        }
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let view = scroll.documentView as? NSTextView else { return }
        let background = NSColor(studio.colors.canvas)
        let foreground = NSColor(studio.colors.text)
        if view.backgroundColor != background { view.backgroundColor = background }
        if view.textColor != foreground { view.textColor = foreground }
        if view.string != text { view.string = text }
        studio.styleCodeView(view)
    }
}

private struct OutputDocument: FileDocument {
    static var readableContentTypes: [UTType] { [.plainText] }
    let text: String
    init(text: String) { self.text = text }
    init(configuration: ReadConfiguration) throws {
        guard let data = configuration.file.regularFileContents,
              let value = String(data: data, encoding: .utf8) else { throw CocoaError(.fileReadCorruptFile) }
        text = value
    }

    func fileWrapper(configuration: WriteConfiguration) throws -> FileWrapper {
        FileWrapper(regularFileWithContents: Data(text.utf8))
    }
}

private struct OutputMatches {
    struct Line: Identifiable {
        let id: Int
        let text: String
    }

    let total: Int
    let lines: [Line]

    static func find(_ query: String, in text: String) async throws -> OutputMatches {
        var lines = [Line]()
        var total = 0
        var number = 0
        text.enumerateLines { line, stop in
            if Task.isCancelled { stop = true; return }
            number += 1
            guard line.range(of: query, options: [.caseInsensitive, .literal]) != nil else { return }
            total += 1
            if total <= 200 { lines.append(Line(id: number, text: line)) }
        }
        try Task.checkCancellation()
        return OutputMatches(total: total, lines: lines)
    }
}

private func verifyExport(_ value: J, for selection: Recording) async throws {
    let retention = value["retention"]
    let first = retention["first_retained_sequence"]
    guard value["session_id"].text == selection.session, value["transcript_epoch"].text == selection.epoch,
          let high = value["high_water_sequence"].number, high >= 0,
          retention["high_water_sequence"] == value["high_water_sequence"],
          let gaps = retention["gap_count"].number, gaps >= 0,
          high == 0 ? first.isNull : (first.number.map { $0 > 0 && $0 <= high } ?? false),
          retention["complete"] == .bool(gaps == 0 && first == 1),
          value.historyStrings("text"), desktopDigest(value["text"].text) == value["export_hash"].text
    else { throw DesktopError.invalid }
}

@MainActor
private struct SavedOutput: View {
    @ObservedObject var model: DesktopModel
    let selection: Recording
    let captureFailed: Bool
    @Binding var query: String
    @State private var copy = J.null
    @State private var preparing = false
    @State private var showing = false
    @State private var exporting = false
    @State private var search = ""
    @State private var matches: OutputMatches?
    @State private var notice = ""

    private var name: String {
        "AgentPane-output-\(selection.session.prefix(8))-\(selection.epoch.prefix(8))-frame-\(copy["high_water_sequence"].historyValue).txt"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label("Search and save output", systemImage: "square.and.arrow.down").font(.title3.bold())
            HistoryNote("Prepare a private text copy of this recording, including unopened pages. Refresh the export to search or save newer output.")
            HStack {
                Button(copy.isNull ? "Prepare export" : "Refresh export") {
                    guard !preparing, !exporting, selection.isSelected(in: model) else { return }
                    copy = .null
                    matches = nil
                    showing = false
                    preparing = true
                }.desktopAction(copy.isNull ? .primary : .secondary).disabled(preparing || exporting)
                if preparing { ProgressView("Preparing export…").controlSize(.small) }
            }
            if !notice.isEmpty { historyText(notice) }
            if !copy.isNull, selection.isSelected(in: model) { savedCopy }
        }
        .task(id: preparing) { if preparing { await prepare() } }
        .fileExporter(isPresented: $exporting, document: copy.isNull ? nil : OutputDocument(text: copy["text"].text),
                      contentType: .plainText, defaultFilename: name) { result in
            switch result {
            case .success: notice = "Saved the selected copy."
            case .failure: notice = "Could not save this copy. Check the destination and try Save text file again."
            }
        }
    }

    private var savedCopy: some View {
        let retention = copy["retention"]
        let needle = query.trimmingCharacters(in: .whitespacesAndNewlines)
        return VStack(alignment: .leading, spacing: 8) {
            if retention["first_retained_sequence"].isNull {
                Text("This recording has no saved output. The file includes only the recording details.")
            } else if !retention["complete"].flag {
                Text("Some output is missing. The export includes only what’s available.")
                HistoryNote("Argus Prime keeps up to 10 MiB per session. Gaps are marked in the file.")
            } else if captureFailed {
                Text("Recording stopped early. The file may be missing later output.")
            }
            HistoryNote("Copy includes saved output through frame \(copy["high_water_sequence"].historyValue)")
            StudioDisclosure("Export details") {
                historyFields(copy, ["session_id", "transcript_epoch", "export_hash"])
                historyFields(retention, ["first_retained_sequence", "high_water_sequence", "gap_count", "complete"])
            }
            HistoryNote("This plain-text file may contain private data. Save it in a private folder.")
            HStack {
                Button(showing ? "Hide saved output" : "Show saved output") { showing.toggle() }
                    .desktopAction(.navigation)
                Spacer()
                Button("Save text file…") {
                    guard !copy.isNull, !preparing, selection.isSelected(in: model) else { return }
                    exporting = true
                }.desktopAction(.primary).disabled(exporting)
            }
            if showing { OutputText(text: copy["text"].text, title: "Saved output").frame(height: 285) }
            Text("Search this copy").font(.headline)
            HStack {
                TextField("Search saved output", text: $query).desktopFind().onSubmit { search = needle }
                Button("Search copy") { search = needle }.desktopAction(.secondary).disabled(needle.isEmpty)
            }
            if needle.isEmpty { HistoryNote("Enter text to find matching lines in the file.") }
            if !search.isEmpty, search == needle {
                if let matches {
                    historyText("\(matches.total) matching lines. Showing \(matches.lines.count).")
                    ForEach(matches.lines) { line in
                        historyText("Line \(line.id)  \(line.text)").font(.system(.body, design: .monospaced))
                    }
                } else {
                    ProgressView("Searching saved output…").controlSize(.small)
                }
            }
        }
        .onChange(of: needle) { value in
            if search != value {
                search = ""
                matches = nil
            }
        }
        .task(id: [search, copy["export_hash"].text]) {
            let hash = copy["export_hash"]
            guard !search.isEmpty, search == needle, !hash.isNull else { return }
            matches = nil
            do {
                let result = try await OutputMatches.find(needle, in: copy["text"].text)
                try Task.checkCancellation()
                guard copy["export_hash"] == hash, search == needle else { return }
                matches = result
            } catch {
                if !Task.isCancelled {
                    search = ""
                    notice = "The search stopped. Choose Search copy again."
                }
            }
        }
    }

    private func prepare() async {
        defer { preparing = false }
        notice = ""
        do {
            let response = try await model.read("/api/operation", body: selection.operation("history_export_text"))
            let result = response["result"]
            try await verifyExport(result, for: selection)
            try Task.checkCancellation()
            guard selection.isSelected(in: model) else { throw DesktopError.stale }
            copy = result
        } catch {
            if !Task.isCancelled {
                copy = .null
                matches = nil
                notice = (error as? DesktopError ?? .stale).localizedDescription + " Choose Prepare export to try again."
            }
        }
    }
}

private extension J {
    func validHistoryPane(_ selection: Recording) -> Bool {
        let states = ["reserved", "opened", "unknown", "failed", "closed"]
        return historyStrings("id", "operation_id", "service_boot_id", "created_at", "updated_at")
            && self["session_id"].text == selection.session && self["transcript_epoch"].text == selection.epoch
            && (selection.generation.isEmpty || self["role_generation_id"].isNull
                || self["role_generation_id"].text == selection.generation)
            && states.contains(self["state"].text) && self["retry_allowed"].historyBool
            && (self["high_water_sequence"].number ?? -1) >= 0
            && historyOptionalStrings(["role_generation_id", "export_hash", "workspace_id", "surface_id", "failure_reason"])
    }
}

@MainActor
private struct HistoryPanes: View {
    @ObservedObject var model: DesktopModel
    let selection: Recording
    @State private var views = [J]()
    @State private var message = ""
    @State private var error = ""
    @State private var loading = true
    @State private var revision = ""
    @State private var refresh = 0

    private var ready: Bool {
        !loading && error.isEmpty && revision == model.state["revision"].text && model.pending == nil
            && model.storageAvailable && selection.isSelected(in: model)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label("Open recording in cmux", systemImage: "rectangle.split.2x1").font(.title3.bold())
            HistoryNote("A separate pane shows the output retained when it opens. It cannot send input to the agent.")
            if !message.isEmpty { historyText(message) }
            if !error.isEmpty {
                StudioBadge("Couldn’t check history panes", .error)
                historyText(error)
            }
            HStack {
                Button("Refresh history panes") { reload() }.desktopAction(.secondary).disabled(loading)
                if loading { ProgressView("Checking panes…").controlSize(.small) }
                else if model.pending != nil { Text("Check the saved request before opening another pane.") }
                else if !model.storageAvailable { Text("Can’t save this request on your Mac. Refresh the workspace before opening a pane.") }
                else if !ready { Text("Refresh history panes before opening one.") }
                else { action.desktopAction(.secondary) }
            }
            if ready && views.isEmpty { HistoryNote("No saved panes for this recording.") }
            ForEach(revision == model.state["revision"].text ? views : [], id: \.id) { view in
                StudioDisclosure(historyLabel(view["state"].text) + " · " + view["created_at"].localTime) {
                    historyFields(view, ["id", "operation_id", "state", "high_water_sequence", "export_hash",
                                         "service_boot_id", "workspace_id", "surface_id", "retry_allowed", "updated_at"])
                    if !view["failure_reason"].text.isEmpty { historyText(view["failure_reason"].text) }
                }
            }
        }
        .task(id: refresh) { await readViews(refresh) }
    }

    @ViewBuilder private var action: some View {
        if views.contains(where: { $0["state"] == "reserved" }) {
            Text("A pane is still opening. Refresh to check its result.")
        } else if let unknown = views.first(where: { $0["state"] == "unknown" }) {
            VStack(alignment: .leading) {
                Text("An earlier pane may be open. Check cmux before opening another.")
                Button("Open another history pane…") { submit(acknowledging: unknown.id) }
            }
        } else if let latest = views.first, latest["state"] == "failed", latest["retry_allowed"].flag {
            Button("Try opening the history pane again…") { submit(acknowledging: nil) }
        } else {
            Button("Open read-only history in cmux…") { submit(acknowledging: nil) }
        }
    }

    private func reload() {
        views = []
        error = ""
        loading = true
        refresh += 1
    }

    private func readViews(_ token: Int) async {
        let origin = model.state["revision"].text
        do {
            let response = try await model.read("/api/operation", body: selection.operation("history_pane_views"))
            guard !Task.isCancelled, token == refresh else { return }
            let records = response["result"].items
            guard records.allSatisfy({ $0.validHistoryPane(selection) }) else { throw DesktopError.invalid }
            error = ""
            views = records
            revision = origin
        } catch {
            guard !Task.isCancelled, token == refresh else { return }
            views = []
            self.error = (error as? DesktopError ?? .stale).localizedDescription
        }
        loading = false
    }

    private func submit(acknowledging unknown: String?) {
        guard ready, views.first(where: { $0["state"] == "unknown" })?.id == unknown,
              !views.contains(where: { $0["state"] == "reserved" }) else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let operation = UUID().uuidString
        var body = selection.operation("history_pane_open")
        body["operation_id"] = .string(operation)
        body["acknowledged_unknown_view_id"] = unknown.map(J.string) ?? .null
        let warning = unknown.map { "\nThe earlier pane \($0) may already be open. This request can create another pane." } ?? ""
        let detail = "Open saved output for “\(model.task["title"].text)” in a separate read-only cmux pane. It may contain private data."
            + "\nTicket \(selection.task)\nRun \(selection.attempt)\nSession \(selection.session)\nStart \(selection.epoch)" + warning
        model.submitHistoryPane(body, generation: selection.generation,
                                confirm: unknown == nil ? "Open read-only history" : "Open another history pane",
                                detail: detail) { response in
            let result = response["result"]
            message = result["message"].text
            reload()
        }
    }
}
