import AppKit
import SwiftUI
import UniformTypeIdentifiers

private func historyLabel(_ key: String) -> String {
    switch key {
    case "trip": return "TRIP"
    case "agy": return "Antigravity"
    case "unknown_provider_sessions": return "Other or unknown provider sessions"
    case "id": return "ID"
    case "adapter_id": return "Adapter ID"
    case "adapter": return "Adapter ID and hash"
    case "done": return "Completed"
    case "rework_request": return "Your rework request"
    case "role_result": return "Report"
    case "session.resume.rejected": return "Session resume refused"
    case "attempt.phase.changed": return "Workflow step changed"
    case "review.result.applied": return "Review result recorded"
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

private func historyNote(_ text: String) -> some View {
    historyText(text).font(.callout).foregroundColor(.secondary)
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
    }.font(.callout)
}

private enum HistorySection: String, CaseIterable {
    case tasks = "Tasks", activity = "Activity", reports = "Reports", output = "Recorded output"
    case search = "Search", comparisons = "Usage and comparisons"
}

private struct Recording: Hashable {
    let task: String
    let attempt: String
    let session: String
    let generation: String
    let epoch: String

    func matches(_ row: J) -> Bool {
        row.id == session && row["task_id"].text == task && row["attempt_id"].text == attempt
            && (generation.isEmpty || generation == row["role_generation_id"].text)
    }

    func operation(_ kind: String) -> J {
        ["kind": .string(kind), "session_id": .string(session), "transcript_epoch": .string(epoch)]
    }
}

@MainActor
struct HistoryView: View {
    @ObservedObject var model: DesktopModel
    @State private var section: HistorySection?
    @State private var showArchived = false
    @State private var recording: Recording?

    private var tab: HistorySection { section ?? (model.taskID.isEmpty ? .tasks : .activity) }
    private var scopedTasks: [J] {
        model.state["tasks"].items.filter { model.projectID.isEmpty || $0["project_id"].text == model.projectID }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Picker("History view", selection: Binding(get: { tab }, set: { section = $0 })) {
                ForEach(HistorySection.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }.pickerStyle(.segmented)
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    content
                }.frame(maxWidth: .infinity, alignment: .leading).padding(.bottom)
            }
            .id([tab.rawValue, model.state["incarnation"].text, model.projectID, model.taskID])
        }
        .padding(16)
        .onChange(of: model.taskID) { newID in
            if recording?.task != newID { recording = nil }
            if tab == .tasks && !newID.isEmpty { section = .activity }
        }
    }

    @ViewBuilder private var content: some View {
        switch tab {
        case .tasks: tasks
        case .activity, .reports:
            if model.task.isNull {
                if tab == .activity { recentActivity }
                else { Text("Select a task to read its reports.") }
            } else {
                taskHeader(model.task)
                if tab == .activity {
                    TaskTimeline(model: model, task: model.task, inspect: inspect)
                        .id(model.state["revision"].text)
                } else {
                    TaskReports(model: model, task: model.task)
                        .id(model.state["revision"].text)
                }
            }
        case .output:
            if let recording, model.taskID == recording.task {
                Button("Back to session list") {
                    self.recording = nil
                    model.sessionID = ""
                }
                if model.sessionID == recording.session {
                    RecordedSession(model: model, selection: recording) { epoch in
                        self.recording = Recording(task: recording.task, attempt: recording.attempt,
                                                   session: recording.session, generation: recording.generation, epoch: epoch)
                    }.id(recording.session)
                } else {
                    historyText("The session changed or left the recent window. No replacement was selected.")
                    historyNote("Session \(recording.session)  ·  Invocation \(recording.epoch)")
                    Button("Reopen this recorded selection") { inspect(recording) }
                }
            } else {
                sessionList
            }
        case .search: SavedSearch(model: model)
        case .comparisons: HistoryComparisons(model: model, inspect: inspect)
        }
    }

    private func taskHeader(_ task: J) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            historyText(task["title"].text).font(.title2.bold())
            historyNote(task.id + "  ·  " + historyLabel(task["lifecycle"].text) + (task["archived"].flag ? "  ·  Archived" : ""))
            HStack {
                CurrentTaskLink(model: model, taskID: task.id, projectID: task["project_id"].text)
                Button("Decisions and checks") {
                    guard model.task == task else {
                        model.showError(DesktopError.stale.localizedDescription)
                        return
                    }
                    model.navigate(.decisions)
                }
                Button("Recorded output") { section = .output }
            }
            UsageReading(usage: task["observed_usage"], label: "All attempts")
        }
    }

    private var tasks: some View {
        let rows = scopedTasks.filter { row in
            (["done", "cancelled"].contains(row["lifecycle"].text) && (showArchived || !row["archived"].flag))
                || (row["lifecycle"] == "backlog" && row["archived"].flag)
        }
        return VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Completed, cancelled and archived tasks").font(.headline)
                Spacer()
                Toggle("Show archived results", isOn: $showArchived)
            }
            historyNote("Archived drafts always appear. Open a task in Tickets to archive or restore it.")
            if rows.isEmpty { Text("No matching tasks in this project selection.") }
            LazyVStack(alignment: .leading, spacing: 10) {
                ForEach(rows, id: \.id) { row in
                    Divider()
                    historyText(row["title"].text).font(.headline)
                    historyNote(projectName(row) + "  ·  " + historyLabel(row["lifecycle"].text)
                        + (row["archived"].flag ? "  ·  Archived" : "") + "  ·  " + row.id)
                    HStack {
                        Button("Activity") { open(row, .activity) }
                            .accessibilityLabel("Activity for " + row["title"].text)
                        Button("Reports") { open(row, .reports) }
                            .accessibilityLabel("Reports for " + row["title"].text)
                        Button("Recorded output") { open(row, .output) }
                            .accessibilityLabel("Recorded output for " + row["title"].text)
                        CurrentTaskLink(model: model, taskID: row.id, projectID: row["project_id"].text)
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
        let visible = Dictionary(uniqueKeysWithValues: scopedTasks.map { ($0.id, $0) })
        let events = model.state["history"].items.filter {
            $0["entity_kind"] == "task" && visible[$0["entity_id"].text] != nil
        }
        return VStack(alignment: .leading, spacing: 10) {
            Text("Recent task changes").font(.headline)
            historyNote("Select a task to read its full timeline across attempts, including task notes and agent events.")
            if events.isEmpty { Text("No task changes in the recent activity window.") }
            ForEach(events, id: \.id) { event in
                if let task = visible[event["entity_id"].text] {
                    Divider()
                    Button(task["title"].text) { open(task, .activity) }
                    EventSummary(event: event)
                }
            }
        }
    }

    private var sessionList: some View {
        let readRecording = inspect
        let visible = Dictionary(uniqueKeysWithValues: scopedTasks.map { ($0.id, $0) })
        let sessions = model.state["active_sessions"].items.filter {
            visible[$0["task_id"].text] != nil && (model.taskID.isEmpty || $0["task_id"].text == model.taskID)
        }
        return LazyVStack(alignment: .leading, spacing: 10) {
            Text("Recorded sessions").font(.headline)
            historyNote("Select a task to narrow this list. For sessions outside the recent window, inspect executions in Usage and comparisons.")
            if sessions.isEmpty { Text("No sessions in this selection.") }
            ForEach(sessions, id: \.id) { row in
                Divider()
                historyText(visible[row["task_id"].text]?["title"].text ?? row["task_id"].text).font(.headline)
                historyText(historyLabel(row["role"].text) + "  ·  " + row.historySummary(["provider", "status", "generation", "updated_at"]))
                historyNote("Session " + row.id + "  ·  Attempt " + row["attempt_id"].text)
                Button("Read recorded output") {
                    readRecording(Recording(task: row["task_id"].text, attempt: row["attempt_id"].text,
                                            session: row.id, generation: row["role_generation_id"].text,
                                            epoch: row["transcript_epoch"].text))
                }.accessibilityLabel("Read " + historyLabel(row["role"].text) + " output for session " + row.id)
            }
        }
    }

    private func open(_ task: J, _ destination: HistorySection) {
        guard scopedTasks.contains(task) else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        model.openOverview(.history, revision: model.state["revision"].text, project: task["project_id"].text, task: task.id)
        guard model.taskID == task.id else { return }
        section = destination
        recording = nil
    }

    private var inspect: (Recording) -> Void {
        let revision = model.state["revision"]
        return { selection in
            let session = model.state["active_sessions"].items.first { $0.id == selection.session }
            guard model.page == .history, revision == model.state["revision"],
                  let task = scopedTasks.first(where: { $0.id == selection.task }),
                  !selection.attempt.isEmpty, !selection.session.isEmpty,
                  session.map(selection.matches) ?? true else {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            open(task, .output)
            guard model.taskID == task.id else { return }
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

    var body: some View {
        let revision = model.state["revision"].text
        if let task = model.state["tasks"].items.first(where: {
            $0.id == taskID && (projectID.isEmpty || $0["project_id"].text == projectID)
        }) {
            Button("Open current task in Tickets") {
                model.openOverview(.tickets, revision: revision, project: task["project_id"].text, task: taskID)
            }.accessibilityLabel("Open current task in Tickets, " + task["title"].text)
        } else {
            historyNote("Current task unavailable. Saved evidence remains separate.")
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
    var guidance = "Refresh and try the read again."
    @ViewBuilder var content: (J) -> Content

    @State private var cursors: [String] = []
    @State private var snapshot: String?
    @State private var page = J.null
    @State private var error = ""
    @State private var request = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if !error.isEmpty {
                historyText(error)
                historyNote(guidance)
                HStack {
                    Button("Retry read") { change(cursors) }
                    if !cursors.isEmpty { Button("Previous page") { change(Array(cursors.dropLast())) } }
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
                    }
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
            if case DesktopError.unsupported = error, path == "/api/history/source" {
                self.error = "The service could not return this exact source."
            } else {
                self.error = (error as? DesktopError ?? .stale).localizedDescription
            }
        }
    }
}

private let sourceKinds = ["task", "comment", "report", "review", "explorer_decision", "result_acceptance", "rework"]

private extension J {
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
        if key.validSourceKey {
            Button(expanded ? "Close saved source" : "Read saved " + historyLabel(key["kind"].text).lowercased()) {
                expanded.toggle()
            }
            if expanded {
                HistoryRead(model: model, path: "/api/history/source", query: key.fields.compactMapValues {
                    $0.isNull ? nil : $0.text
                }, check: { result in
                    let hit = result["hit"]
                    guard case .string = result["text"] else { return false }
                    return hit["source"] == key && hit.historyStrings("project_id") && result["truncated"].historyBool
                        && (project.isEmpty || hit["project_id"].text == project)
                }, guidance: "This exact source may be missing. Refresh the results. No current report can replace it.") { result in
                    let hit = result["hit"]
                    GroupBox {
                        VStack(alignment: .leading, spacing: 8) {
                            historyText(hit["task_title"].text).font(.headline)
                            historyNote(hit.historySummary(["project_name", "created_at", "archived"]))
                            historyFields(key, ["task_id", "attempt_id", "kind", "id"])
                            historyNote("Saved source read separately from the current task and comparison facts.")
                            if result["truncated"].flag { Text("Only an excerpt is available. The source was truncated.") }
                            historyText(result["text"].text.isEmpty ? "No text was recorded." : result["text"].text)
                            CurrentTaskLink(model: model, taskID: key["task_id"].text, projectID: hit["project_id"].text)
                        }
                    }
                }
            }
        } else {
            historyNote("Exact source unavailable. The saved reference is incomplete.")
        }
    }
}

private struct EventSummary: View {
    let event: J
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            historyText(historyLabel(event["event_code"].text)).font(.headline)
            historyNote(event["created_at"].localTime + "  ·  " + event.historyField("actor_kind")
                + "  ·  " + historyLabel(event["entity_kind"].text))
            if !event["attempt_id"].text.isEmpty { historyNote("Attempt " + event["attempt_id"].text) }
            if !event["body"].text.isEmpty { historyText(event["body"].text) }
            if event["detail_truncated"].flag { historyNote("The saved event detail was truncated.") }
            DisclosureGroup("Event details") {
                historyFields(event, ["id", "event_code", "actor_id", "entity_id"])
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
                historyNote("Older events without a recorded task association are unavailable.")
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
            HistoricalSource(model: model, key: ["task_id": .string(task.id), "attempt_id": attempt,
                                                  "kind": .string(source), "id": .string(entity)],
                             project: task["project_id"].text)
        } else if kind == "check_run" {
            if let check = model.state["checks"].items.first(where: { $0.id == entity && $0["attempt_id"] == attempt }) {
                DisclosureGroup("Recorded check") {
                    historyFields(check, ["suite_name", "check_id", "status", "exit_code", "freshness_state",
                                          "launch_state", "failure_category", "candidate_hash", "elapsed_millis"])
                }
            } else {
                historyNote("This check is outside the recent list. Inspect check evidence in Usage and comparisons.")
            }
        } else if kind == "session", !attempt.text.isEmpty {
            let session = model.state["active_sessions"].items.first { $0.id == entity }
            Button("Inspect saved session") {
                inspect(Recording(task: task.id, attempt: attempt.text, session: entity,
                                  generation: session?["role_generation_id"].text ?? "",
                                  epoch: session?["transcript_epoch"].text ?? ""))
            }
        }
    }
}

@MainActor
private struct TaskReports: View {
    @ObservedObject var model: DesktopModel
    let task: J

    var body: some View {
        let attempt = task["active_attempt"]
        if attempt.id.isEmpty {
            Text("This task has no attempt yet. Reports appear after work starts.")
        } else {
            historyNote("Latest attempt " + attempt.id + ". Use Search for earlier attempts.")
            HistoryRead(model: model, path: "/api/tasks/\(desktopSegment(task.id))/content", check: {
                $0["task_id"].text == task.id && $0["attempt_id"].text == attempt.id
                    && $0["content_revision"] == attempt["content_revision"]
                    && $0["records"].items.allSatisfy { row in
                        row.historyStrings("id", "created_at") && ["report", "rework_request"].contains(row["kind"].text)
                    }
            }) { page in
                let input = page["current_input"]
                if !input.isNull {
                    GroupBox("Current request for input") {
                        if input["state"] == "available", input["attempt_id"].text == attempt.id,
                           !input["report"].id.isEmpty, input["report"].id == input["result_id"].text {
                            historyText(input["report"]["summary"].text)
                        } else {
                            historyText("The exact question is unavailable. " + historyLabel(input["unavailable_reason"].text))
                        }
                    }
                }
                if page["truncated"].flag {
                    historyNote("The service omitted older or oversized records. Search history for saved excerpts.")
                } else if page["records"].items.isEmpty {
                    Text("No reports have been recorded for this attempt.")
                }
                ForEach(Array(page["records"].items.reversed()), id: \.id) { row in
                    Divider()
                    report(row, attempt: attempt)
                }
            }
            ForEach(model.state["controls"].items.filter {
                $0["kind"] == "transition_proposal" && $0["attempt_id"].text == attempt.id
            }, id: \.id) { proposal in
                DisclosureGroup("Recorded transition proposal · " + historyLabel(proposal["state"].text)) {
                    historyFields(proposal["payload"], ["source_phase", "phase", "expected_task_version", "plan_hash", "candidate_hash"])
                }
            }
        }
    }

    @ViewBuilder private func report(_ row: J, attempt: J) -> some View {
        let isReport = row["kind"] == "report"
        let title = isReport ? historyLabel(row["role"].text) + " · " + historyLabel(row["outcome"].text) : "Your rework request"
        historyText(title).font(.headline)
        historyNote(row["created_at"].localTime + "  ·  " + row.id)
        if !row["superseded_by_native_turn"].isNull {
            historyNote("Superseded by a later turn at " + row["superseded_by_native_turn"]["superseded_at"].localTime)
        }
        historyText(row["summary"].historyValue)
        let run = task["workflow"]["run"]
        let review = run["review"]
        if row["role"] == "single_agent_reviewer", row["outcome"] == "review_complete",
           run["attempt_id"].text == attempt.id, review["summary"] == row["summary"],
           !review["findings"].items.isEmpty {
            DisclosureGroup("Reviewer findings") {
                ForEach(Array(review["findings"].items.enumerated()), id: \.offset) { index, finding in
                    historyText("\(index + 1). " + finding.text)
                }
            }
        }
        if !row["plan"].text.isEmpty && row["plan"] != row["summary"] {
            DisclosureGroup("Plan") { historyText(row["plan"].text) }
        }
        HistoricalSource(model: model, key: ["task_id": .string(task.id), "id": .string(row.id),
            "kind": isReport ? "report" : "rework", "attempt_id": isReport ? attempt["id"] : attempt["parent_attempt_id"]],
            project: task["project_id"].text)
    }
}

private struct HistoryQuery: Identifiable {
    let id = UUID()
    let revision: String
    let filters: [String: String]
}

@MainActor
private struct SavedSearch: View {
    @ObservedObject var model: DesktopModel
    @State private var text = ""
    @State private var source = ""
    @State private var excludeArchived = false
    @State private var applied: HistoryQuery?

    private var needle: String { text.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var valid: Bool { (1...256).contains(needle.utf8.count) }
    private var filters: [String: String] {
        ["query": needle, "exclude_archived": String(excludeArchived), "kind": source,
         "project_id": model.projectID].filter { !$0.value.isEmpty }
    }

    private func search() {
        if valid { applied = HistoryQuery(revision: model.state["revision"].text, filters: filters) }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            historyNote("Search across all attempts in the project selection. Enter 1–256 UTF-8 bytes. Symbols are literal. Only ASCII letters ignore case.")
            HStack {
                TextField("Search saved history", text: $text).onSubmit(search)
                Button(applied == nil ? "Search" : "Refresh search", action: search).disabled(!valid)
            }
            HStack {
                Picker("Source", selection: $source) {
                    Text("All sources").tag("")
                    ForEach(sourceKinds, id: \.self) { key in Text(historyLabel(key)).tag(key) }
                }.frame(maxWidth: 320)
                Toggle("Exclude archived tasks", isOn: $excludeArchived)
            }
            if needle.utf8.count > 256 { Text("Shorten the search to 256 UTF-8 bytes or less.") }
            if let applied, filters == applied.filters {
                if applied.revision == model.state["revision"].text {
                    results(applied.filters).id(applied.id)
                } else {
                    Text("Saved history changed. Choose Refresh search.")
                }
            }
        }
        .onChange(of: filters) { _ in applied = nil }
    }

    private func results(_ query: [String: String]) -> some View {
        HistoryRead(model: model, path: "/api/history/search", query: query, collection: "results", check: {
            $0["results"].items.allSatisfy { hit in
                hit["source"].validSourceKey && hit.historyStrings("project_id") && hit["archived"].historyBool
                    && (query["project_id"] == nil || query["project_id"] == hit["project_id"].text)
                    && (query["kind"] == nil || query["kind"] == hit["source"]["kind"].text)
                    && (query["exclude_archived"] != "true" || !hit["archived"].flag)
            }
        }, guidance: "Refresh search before loading more saved sources.") { page in
            if page["results"].items.isEmpty { Text("No matching saved sources.") }
            ForEach(page["results"].items, id: \.historyHitKey) { hit in
                Divider()
                historyText(hit["task_title"].text).font(.headline)
                historyNote(historyLabel(hit["source"]["kind"].text) + "  ·  " + hit["project_name"].text
                    + "  ·  " + hit["created_at"].localTime + (hit["archived"].flag ? "  ·  Archived" : ""))
                historyText(hit["snippet"].text)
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
        if usage["status"] == "invalid" { return "Invalid observations · totals unavailable" }
        guard usage["status"] == "observed", let total = usage["counters"]["total_tokens"].number else {
            return "Usage unavailable"
        }
        return "\(total) observed tokens" + (usage["partial"] == false ? "" : " (partial)")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            DisclosureGroup(label + " · " + summary) {
                if usage["status"] == "observed" { tokenCounters(usage["counters"]) }
                historyFields(usage, ["observed_responses", "source", "last_observed_at"])
                historyNote("Cached input and reasoning are included in input and output. Billing totals and cost estimates are unavailable.")
            }
            if !usage["reason"].text.isEmpty { historyNote(usage["reason"].text) }
        }
    }
}

private func tokenCounters(_ value: J) -> some View {
    historyFields(value, ["total_tokens", "input_tokens", "cached_input_tokens", "cache_write_input_tokens",
                          "output_tokens", "reasoning_output_tokens"])
}

private struct CohortDate: View {
    let title: String
    @Binding var date: Date?
    private static let utc = TimeZone(secondsFromGMT: 0) ?? TimeZone.current

    static func day(_ date: Date?) -> String {
        guard let date else { return "" }
        let parts = Calendar(identifier: .gregorian).dateComponents(in: utc, from: date)
        return String(format: "%04d-%02d-%02d", parts.year ?? 0, parts.month ?? 0, parts.day ?? 0)
    }

    var body: some View {
        HStack {
            Toggle(title, isOn: Binding(get: { date != nil }, set: { date = $0 ? Date() : nil }))
            if let day = date {
                DatePicker(title + " (UTC)", selection: Binding(get: { date ?? day }, set: { date = $0 }),
                           displayedComponents: .date)
                    .environment(\.timeZone, Self.utc)
                    .labelsHidden().accessibilityLabel(title + " UTC")
            }
        }
    }
}

@MainActor
private struct HistoryComparisons: View {
    @ObservedObject var model: DesktopModel
    let inspect: (Recording) -> Void
    @State private var cohort = "session"

    var body: some View {
        Picker("Counting unit", selection: $cohort) {
            Text("Session usage").tag("session")
            Text("Tasks").tag("task")
            Text("Runs").tag("run")
        }.pickerStyle(.segmented).frame(maxWidth: 460)
        ComparisonFilters(model: model, cohort: cohort, inspect: inspect).id(cohort)
    }
}

@MainActor
private struct ComparisonFilters: View {
    @ObservedObject var model: DesktopModel
    let cohort: String
    let inspect: (Recording) -> Void
    @State private var choices = ["group_by": "project"]
    @State private var start: Date?
    @State private var end: Date?
    @State private var applied: HistoryQuery?

    private var sessions: Bool { cohort == "session" }
    private var filters: [String: String] {
        var result = choices.mapValues { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
        if !sessions { result["cohort"] = cohort }
        result["project_id"] = model.projectID
        result["start_date"] = CohortDate.day(start)
        result["end_date"] = CohortDate.day(end)
        return result.filter { !$0.value.isEmpty }
    }
    private var invalid: String? {
        if end != nil && CohortDate.day(start) > CohortDate.day(end) {
            return "Choose a Through date on or after From."
        }
        if filters.values.contains(where: { $0.utf8.count > 256 || $0.rangeOfCharacter(from: .controlCharacters) != nil }) {
            return "Each filter allows up to 256 UTF-8 bytes without control characters."
        }
        return nil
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
        VStack(alignment: .leading, spacing: 10) {
            historyNote("Includes archived tasks in the selected projects. Dates include both UTC days and use creation time. Cost estimates are unavailable.")
            if sessions {
                historyNote("Lifetime Codex observations for sessions created in this period may include later responses. Avoid adding groups with conflicting observations.")
            } else {
                historyNote("Execution filters match within a run. Outcomes cover the whole task or run. These observations cannot establish a provider ranking.")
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
                CohortDate(title: "From", date: $start)
                CohortDate(title: "Through", date: $end)
                Spacer()
                Button(applied == nil ? "Apply" : "Apply again") {
                    applied = HistoryQuery(revision: model.state["revision"].text, filters: filters)
                }.disabled(invalid != nil)
            }
            if let invalid { Text(invalid) }
            if let applied {
                if applied.revision != model.state["revision"].text {
                    Text("Saved state changed. Choose Apply again before reading more groups or evidence.")
                } else {
                    if applied.filters != filters { Text("Results keep the applied filters until you choose Apply again.") }
                    historyNote("Applied filters  ·  " + applied.filters.keys.sorted().map {
                        historyLabel($0) + " " + (applied.filters[$0] ?? "")
                    }.joined(separator: "  ·  "))
                    groups(applied.filters).id(applied.id)
                }
            }
        }
    }

    private func groups(_ query: [String: String]) -> some View {
        let path = sessions ? "/api/history/usage" : "/api/history/comparisons"
        return HistoryRead(model: model, path: path, query: query, collection: "groups", check: { page in
            guard page["groups"].items.allSatisfy({ !$0.historyKey.isEmpty }) else { return false }
            if sessions { return true }
            let selection = page["selection"]
            return page["cohort"].text == cohort && page.historyStrings("snapshot")
                && selection["cursor"].isNull && selection.fields.filter { !$0.value.isNull } == query.mapValues(J.string)
        }, guidance: "A saved comparison may have changed or be unavailable. Choose Apply again to start a new comparison.") { page in
            if !sessions {
                historyText(page.historySummary(["total_selected_units", "displayed_group_units"]) + " on this page")
                DisclosureGroup("Counting, timing and coverage") {
                    historyFields(page, ["date_basis", "outcome_scope", "usage_scope", "timing_scope", "wait_scope"])
                }
            }
            if page["groups"].items.isEmpty { Text("No matches for these filters.") }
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
        historyNote(group.historySummary(["sessions_with_observations", "sessions_without_observations"]))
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
        if page["selection"]["group_by"] == "project",
           let project = model.state["projects"].items.first(where: { $0.id == values.first }) {
            return project["display_name"].text
        }
        return values.joined(separator: ", ")
    }

    var body: some View {
        let counts = group["counts"]
        VStack(alignment: .leading, spacing: 9) {
            historyText(label).font(.title3.bold())
            historyNote("Recorded attribution · " + group["attribution"]["state"].historyValue + "  "
                + group["attribution"]["values"].items.map(\.text).joined(separator: ", "))
            historyText(counts.historySummary(["units", "accepted", "cancelled", "failed", "incomplete"]))
            historyNote("Acceptance requires a recorded decision.")
            DisclosureGroup("Changes, checks, timing and coverage") { metrics(counts) }
            historyNote(counts.historySummary(["matching_sessions", "sessions_with_usage", "sessions_without_usage"]))
            UsageReading(usage: group["usage"], label: "Matching executions")
            HStack {
                Picker("Evidence", selection: $metric) {
                    ForEach(evidenceMetrics, id: \.self) { value in
                        Text(value == "all" ? "All facts" : historyLabel(value)).tag(value)
                    }
                }.frame(maxWidth: 330)
                Button(expanded ? "Close evidence" : "Inspect evidence") { expanded.toggle() }
                    .accessibilityLabel((expanded ? "Close evidence for " : "Inspect evidence for ") + label)
            }
            if expanded {
                if let encoded = try? JSONEncoder().encode(page["selection"]), encoded.count <= 4096 {
                    evidence(String(decoding: encoded, as: UTF8.self)).id(metric)
                } else {
                    Text("The selection is too large for the evidence reader. Reduce the filters and choose Apply again.")
                }
            }
        }
    }

    private func metrics(_ counts: J) -> some View {
        VStack(alignment: .leading, spacing: 7) {
            historyText(counts.historySummary(["human_changes", "human_classification_unavailable"]))
            historyText(counts.historySummary(["provider_verdicts", "provider_negative_verdicts", "provider_classification_unavailable"]))
            historyText(counts.historySummary(["repairs_authorized", "repairs_started", "repair_classification_unavailable", "infrastructure_recoveries"]))
            historyNote("Counts can overlap. A repair start does not establish completion. Missing classifications remain unknown.")
            historyText(counts.historySummary(["selected_checks", "unknown_check_matrices", "checks_passed", "checks_failed",
                                              "checks_running", "checks_not_run", "checks_stale", "checks_unavailable"]))
            historyNote("An empty selection has zero checks. An unknown selection is unavailable. Accepted receipts stay pinned.")
            historyText(counts.historySummary(["complete_execution_epochs", "missing_execution_epochs",
                                              "ongoing_execution_epochs", "never_executed_epochs"]))
            ForEach(["elapsed_to_acceptance", "observed_execution_intervals", "known_partial_execution_intervals",
                     "recorded_recovery_waits", "check_execution"], id: \.self) { key in
                let duration = group[key]
                VStack(alignment: .leading, spacing: 2) {
                    historyText(historyLabel(key) + " (ms) · Sum " + duration["sum_millis"].historyValue
                        + " · Mean " + duration["mean_millis"].historyValue)
                    historyNote(duration.historySummary(["complete_samples", "unavailable_samples", "ongoing_samples"]))
                }
            }
        }
    }

    private func evidence(_ selection: String) -> some View {
        let query = ["selection": selection, "snapshot": page["snapshot"].text, "group": group.historyKey, "metric": metric]
        return HistoryRead(model: model, path: "/api/history/comparisons/evidence", query: query, collection: "rows", check: {
            $0["snapshot"] == page["snapshot"] && $0["rows"].items.allSatisfy(validRow)
        }, guidance: "Saved facts may have changed. Choose Apply again before inspecting another snapshot.") { result in
            let rows = result["rows"].items
            historyNote("\(rows.count) of \(result["total_rows"].historyValue) recorded facts on this page.")
            if rows.isEmpty { Text("No recorded facts for this metric. Missing evidence cannot establish zero.") }
            ForEach(rows, id: \.historyKey) { row in
                EvidenceRecord(model: model, row: row, project: page["selection"]["project_id"].text, inspect: inspect)
            }
        }
    }

    private func validRow(_ row: J) -> Bool {
        guard row.historyStrings("key", "unit_id", "task_id"), row.historyOptionalStrings(["attempt_id"]),
              row["recipe_attribution"].validHistoryOrigin, row["truncated"].historyBool,
              row["fact"].historyStrings("kind") else { return false }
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
        GroupBox {
            VStack(alignment: .leading, spacing: 8) {
                historyText(historyLabel(fact["kind"].text)).font(.headline)
                historyNote(row.historySummary(["unit_id", "task_id", "attempt_id"]))
                details(fact)
                if row["truncated"].flag { Text("The service truncated part of this fact.") }
                if row["recipe_attribution"].isNull {
                    historyNote("Recipe and schedule origin unavailable.")
                } else {
                    DisclosureGroup("Recorded recipe and schedule origin") {
                        historyFields(row["recipe_attribution"], ["recipe_title", "recipe_revision_id", "schedule_id",
                            "scheduled_for_utc", "occurrence_id", "authorization_id", "root_attempt_id",
                            "occurrence_outcome", "occurrence_reason"])
                        historyNote("Origin alone cannot establish execution or success.")
                    }
                }
                if !source.isNull {
                    if source["task_id"] == row["task_id"] && source["attempt_id"] == row["attempt_id"] {
                        HistoricalSource(model: model, key: source, project: project)
                    } else {
                        Text("The source reference does not match this task and attempt.")
                    }
                }
                links(fact)
                CurrentTaskLink(model: model, taskID: taskID, projectID: project)
            }
        }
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
            historyNote("Authorization alone cannot establish a repair start or completion.")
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
            Button("Read output for this invocation") {
                inspect(Recording(task: row["task_id"].text, attempt: row["attempt_id"].text,
                                  session: binding["session_id"].text, generation: binding["role_generation_id"].text,
                                  epoch: binding["transcript_epoch"].text))
            }
        }
        if fact["kind"] == "recovery", let target = model.state["attention"].items.map({ $0["target"] }).first(where: {
            $0["kind"] == "recovery_record" && $0["recovery_id"] == fact["recovery_id"]
                && $0["task_id"] == row["task_id"] && $0["attempt_id"] == row["attempt_id"]
                && (project.isEmpty || $0["project_id"].text == project)
        }) {
            Button("Review current recovery in Decisions") { model.navigate(.decisions, target: target) }
        }
    }
}

@MainActor
private struct RecordedSession: View {
    @ObservedObject var model: DesktopModel
    let selection: Recording
    let selectEpoch: (String) -> Void
    @State private var discovered: [String] = []
    @State private var gapCount: Int?
    @State private var finding = false
    @State private var error = ""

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
        let prior = !latest.isEmpty && epoch != latest
        let ended = ["exited", "launch_failed"].contains(session["status"].text)
        VStack(alignment: .leading, spacing: 10) {
            historyText(model.task["title"].text).font(.headline)
            historyNote("Session " + selection.session + "  ·  Attempt " + selection.attempt)
            if session.isNull {
                historyNote("Historical session outside the recent window. Current status and capture coverage are unavailable.")
            } else {
                historyText(session.historySummary(["role", "provider", "status", "capture_state"]))
                if session["capture_state"] == "failed" { Text("Recording stopped early. Later output may be missing.") }
                if prior { Text("You are reading a previous invocation. Select the latest one to change the reader.") }
                DisclosureGroup("Session details and usage") {
                    historyFields(session, ["role_generation_id", "generation", "generation_status", "updated_at",
                                            "transcript_epoch", "exit_code", "readiness"])
                    UsageReading(usage: session["observed_usage"]["session"], label: "Entire session")
                    UsageReading(usage: session["observed_usage"]["current_turn"], label: "Latest accepted turn")
                }
            }
            HStack {
                Picker("Invocation", selection: Binding(get: { epoch }, set: { selectEpoch($0) })) {
                    if epoch.isEmpty { Text("Choose an invocation").tag("") }
                    ForEach(epochs, id: \.self) { value in
                        Text(verbatim: value + (latest == value ? " (latest)" : "")).tag(value)
                    }
                }
                Button(finding ? "Finding…" : "Find earlier invocations") { finding = true }.disabled(finding)
            }
            if let gapCount {
                historyNote("\(discovered.count) invocations with retained frames. \(gapCount) gap markers. Older invocations may have been removed.")
            }
            if !error.isEmpty { historyText(error) }
            if UUID(uuidString: epoch) != nil {
                VStack(alignment: .leading, spacing: 12) {
                    PagedOutput(model: model, selection: selection, final: ended || prior)
                    Divider()
                    SavedOutput(model: model, selection: selection)
                    Divider()
                    HistoryPanes(model: model, selection: selection)
                }.id(selection)
            } else {
                Text("No readable invocation selected. Find earlier invocations to look for retained output.")
            }
        }
        .task(id: finding) { if finding { await discover() } }
    }

    private func discover() async {
        defer { finding = false }
        error = ""
        var epochs = [String]()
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
                    else if UUID(uuidString: value) != nil && !epochs.contains(value) { epochs.append(value) }
                }
                if !page["has_more"].flag { break }
                guard let next = page["next_sequence"].number, page.historyStrings("next_epoch"),
                      seen.insert(page["next_epoch"].text + "/" + String(next)).inserted else { throw DesktopError.invalid }
                after = next
                afterEpoch = page["next_epoch"]
            }
            discovered = epochs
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
            } else if let bytes = Data(base64Encoded: frame["data"].text) {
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
            historyNote("Recorded output only. Reading does not send input or take keyboard control.")
            if !output.isEmpty { OutputText(text: output, title: "Recorded output").frame(height: 265) }
            historyText("Through frame \(through). " + (more ? "More saved output is available." :
                final ? "This invocation has ended." : "The invocation may still produce output."))
            if gaps > 0 { Text("\(gaps) gap markers. Missing output cannot be restored.") }
            if !error.isEmpty {
                historyText(error)
                historyNote("Retry this page or prepare the complete retained export below.")
            }
            if load != nil {
                ProgressView("Loading output…").controlSize(.small)
            } else {
                HStack {
                    Button("Reload from start") {
                        through = 0
                        output = ""
                        gaps = 0
                        more = false
                        load = .page
                    }
                    if !error.isEmpty { Button("Retry page") { load = .page } }
                    if more {
                        Button("Load more output") { load = .page }
                        Button("Load all remaining output") { load = .all }
                    } else if !final && error.isEmpty {
                        Button("Check for newer output") { load = .all }
                    }
                }
            }
        }
        .task(id: load) { if let load { await fetch(load) } }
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
            if !Task.isCancelled { self.error = (error as? DesktopError ?? .stale).localizedDescription }
        }
    }
}

private struct OutputText: NSViewRepresentable {
    let text: String
    let title: String

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        if let view = scroll.documentView as? NSTextView {
            view.isEditable = false
            view.isRichText = false
            view.usesFindBar = true
            view.font = .monospacedSystemFont(ofSize: 12, weight: .regular)
            view.setAccessibilityLabel(title)
            view.textContainerInset = NSSize(width: 8, height: 8)
        }
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let view = scroll.documentView as? NSTextView, view.string != text else { return }
        view.string = text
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
    @State private var copy = J.null
    @State private var preparing = false
    @State private var showing = false
    @State private var exporting = false
    @State private var query = ""
    @State private var search = ""
    @State private var matches: OutputMatches?
    @State private var notice = ""

    private var name: String {
        "llmrelay-output-\(selection.session.prefix(8))-\(selection.epoch.prefix(8))-frame-\(copy["high_water_sequence"].historyValue).txt"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Search and export the retained invocation").font(.headline)
            historyNote("Preparing an export creates a private plain-text copy in LLMRelay. Search and Save use that exact copy, including output beyond the pages loaded above. Keep exported files private.")
            HStack {
                Button(copy.isNull ? "Prepare export" : "Refresh export") { preparing = true }
                    .disabled(preparing || exporting)
                if preparing { ProgressView("Preparing export…").controlSize(.small) }
                if !copy.isNull {
                    Button(showing ? "Hide export" : "Show complete export") { showing.toggle() }
                    Button("Save text file…") { exporting = true }.disabled(preparing || exporting)
                }
            }
            if !notice.isEmpty { historyText(notice) }
            if !copy.isNull { savedCopy }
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
                Text("No output is retained for this invocation.")
            } else if !retention["complete"].flag {
                Text("Some output was removed. LLMRelay retains up to 10 MiB per session.")
            }
            historyText("Export through frame " + copy["high_water_sequence"].historyValue)
            DisclosureGroup("Export details") {
                historyFields(copy, ["session_id", "transcript_epoch", "export_hash"])
                historyFields(retention, ["first_retained_sequence", "high_water_sequence", "gap_count", "complete"])
            }
            if showing { OutputText(text: copy["text"].text, title: "Complete retained export").frame(height: 285) }
            HStack {
                TextField("Search the entire export", text: $query).onSubmit { search = needle }
                Button("Search export") { search = needle }.disabled(needle.isEmpty)
            }
            if !search.isEmpty {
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
        .onChange(of: query) { _ in
            search = ""
            matches = nil
        }
        .task(id: [search, copy["export_hash"].text]) {
            guard !search.isEmpty else { return }
            matches = nil
            do {
                let result = try await OutputMatches.find(search, in: copy["text"].text)
                try Task.checkCancellation()
                matches = result
            } catch {
                if !Task.isCancelled { notice = "The search stopped. Search the export again." }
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
            if result["export_hash"] != copy["export_hash"] { matches = nil }
            copy = result
        } catch {
            if !Task.isCancelled {
                notice = (error as? DesktopError ?? .stale).localizedDescription
                if !copy.isNull { notice += " The previous verified copy is still selected." }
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
            && model.storageAvailable && model.taskID == selection.task && model.sessionID == selection.session
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Read-only history in cmux").font(.headline)
            historyNote("A separate pane shows the output retained when it opens. It cannot send input to the agent.")
            if !message.isEmpty { historyText(message) }
            if !error.isEmpty { historyText(error) }
            HStack {
                Button("Refresh history panes") { reload() }.disabled(loading)
                if loading { ProgressView("Checking panes…").controlSize(.small) }
                else if model.pending != nil { Text("Check the saved request before opening another pane.") }
                else if !model.storageAvailable { Text("Private request storage is unavailable. Refresh the workspace.") }
                else if !ready { Text("Refresh history panes before opening one.") }
                else { action }
            }
            if ready && views.isEmpty { historyNote("No history panes recorded for this invocation.") }
            ForEach(views, id: \.id) { view in
                DisclosureGroup(historyLabel(view["state"].text) + " · " + view["created_at"].localTime) {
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
        let detail = "Open the retained output for this invocation in a separate read-only cmux pane."
            + "\nTask \(selection.task)\nAttempt \(selection.attempt)\nSession \(selection.session)\nInvocation \(selection.epoch)" + warning
        model.submitHistoryPane(body, generation: selection.generation,
                                confirm: unknown == nil ? "Open read-only history" : "Open another history pane",
                                detail: detail) { response in
            let result = response["result"]
            let view = result["view"]
            message = result["message"].text
            views = [view] + views.filter { $0.id != view.id }
            reload()
        }
    }
}
