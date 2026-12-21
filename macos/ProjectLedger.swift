import SwiftUI

struct LedgerCitation: Equatable, Codable {
    let id: String
    let projectID: String
    let title: String

    // Only pass the stable ID. The service resolves it against the active
    // project, so a draft cannot smuggle quoted findings into another project.
    var requestReference: String { "\n\n[Project ledger \(id)] Historical reference. Recheck before relying on it." }
}

extension DesktopModel {
    func ledgerCitationForDraft(projectID: String) -> LedgerCitation? {
        guard !projectID.isEmpty, ledgerCitation?.projectID == projectID else { return nil }
        return ledgerCitation
    }
}

private enum LedgerFilter: String, CaseIterable {
    case all, assessment, correction, decision, check, knowledge

    var label: String {
        switch self {
        case .all: return "All entries"
        case .assessment: return "Assessments"
        case .correction: return "Corrections"
        case .decision: return "Decisions"
        case .check: return "Checks"
        case .knowledge: return "Approved notes"
        }
    }
}

@MainActor
struct ProjectLedgerView: View {
    @ObservedObject var model: DesktopModel
    var taskID: String? = nil

    var body: some View {
        if model.projectID.isEmpty || model.project.isNull {
            Text("Choose a project to see its lessons and notes.").foregroundColor(.secondary)
        } else if let taskID {
            LedgerContents(model: model, taskID: taskID).id([model.projectID, taskID])
        } else {
            ScrollView {
                LedgerContents(model: model, taskID: nil)
                    .id(model.projectID)
                    .padding(28).frame(maxWidth: 1080)
            }
        }
    }
}

@MainActor
private struct LedgerContents: View {
    @ObservedObject var model: DesktopModel
    let taskID: String?
    @State private var query = ""
    @State private var filter = LedgerFilter.all
    @State private var filterDate = false
    @State private var date = Date()
    @State private var allTasks = false
    @State private var focusedID: String?
    @State private var page: J = .null
    @State private var entries: [J] = []
    @State private var older: [Int64] = []
    @State private var reload = 0
    @State private var loading = false
    @State private var failure: String?
    @State private var correcting: J = .null
    @State private var requestedCorrection: String?
    @State private var note = ""
    @State private var lessons = false
    @State private var destination: LessonDestination?
    @State private var showReceipts = false
    @State private var historyGeneration: UUID?

    private var project: String { model.projectID }
    private var selection: J {
        var request: J = ["project_id": .string(project), "task_id": .null]
        if let taskID, !allTasks { request["task_id"] = .string(taskID) }
        if let focusedID {
            request["entry_id"] = .string(focusedID)
            return request
        }
        if filter != .all { request["kind"] = .string(filter.rawValue) }
        request["query"] = .string(query.trimmingCharacters(in: .whitespacesAndNewlines))
        if filterDate, let day = Calendar.current.dateInterval(of: .day, for: date) {
            request["from_date"] = .string(day.start.ISO8601Format())
            request["until"] = .string(day.end.ISO8601Format())
        }
        return request
    }

    private var readKey: J {
        [selection, .int(Int64(reload)), .int(older.last ?? 0), model.state["revision"],
         .string(model.lessonGeneration.uuidString), .bool(lessons)]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if taskID == nil {
                HStack {
                    Text("Project memory").font(.title2.bold())
                    Spacer()
                    Button("Notes you attach") { open(.automation) }
                        .help("Create notes and choose which versions to share with an agent.")
                    Button("Open board") { open(.board) }
                }
                Text("Agents can share lessons across tasks in \(model.project["display_name"].text). You decide which notes to attach.")
                    .foregroundColor(.secondary)
                Picker("Project memory", selection: $lessons) {
                    Text("History").tag(false)
                    Text("Lessons").tag(true)
                }.pickerStyle(.segmented).labelsHidden().frame(maxWidth: 300)
                    .disabled(!correcting.isNull)
                Text(lessons ? "Inspect what agents learned. Choose a task to check whether it received a lesson." :
                    "These are earlier findings. Recheck them before use. Only approved instructions direct new work.")
                    .font(.callout).foregroundColor(.secondary)
            } else { taskContext }
            if !correcting.isNull { correctionEditor }
            if lessons {
                LessonBrowser(model: model, destination: destination) { source, correct in
                    older.removeAll()
                    focusedID = source.lessonEntry
                    requestedCorrection = correct ? source.lessonEntry : nil
                    lessons = false
                }
                .id(destination?.id ?? model.lessonGeneration)
            } else { history }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .protectEdits(model, name: "ledger correction", when: !note.isEmpty)
        .onChange(of: selection) { _ in older.removeAll(); entries = []; page = .null }
        .onChange(of: model.lessonGeneration) { _ in
            destination = nil
            requestedCorrection = nil
            older.removeAll()
            entries = []
            page = .null
        }
        .onChange(of: lessons) { showingLessons in
            if showingLessons { requestedCorrection = nil }
            else { destination = nil }
        }
        .task(id: model.lessonDestination?.id) {
            if taskID == nil, let target = model.takeLessonDestination(projectID: project) {
                destination = target
                lessons = true
            }
        }
        .task(id: readKey) {
            if !lessons && model.lessonDestination == nil { await refresh() }
        }
    }

    @ViewBuilder private var history: some View {
        filters
        if let failure {
            HStack {
                Text(failure).foregroundColor(.orange)
                Button("Try again") { reload += 1 }
            }
        } else if historyGeneration != model.lessonGeneration || entries.isEmpty {
            if loading { ProgressView().controlSize(.small) }
            else if !page.isNull {
                Text(page["next"].isNull ? "No matching entries. Clear the filters or check again after a task runs."
                    : "No matches in this group. Try older entries.")
                    .foregroundColor(.secondary)
            }
        } else {
            LazyVStack(alignment: .leading, spacing: 12) {
                ForEach(entries, id: \.id) { item in card(item) }
            }
        }
        HStack {
            if !older.isEmpty { Button("Newer entries") { older.removeLast() } }
            if let next = page["next"].number { Button("Older entries") { older.append(next) } }
        }.disabled(loading)
    }

    private func open(_ destination: DesktopPage, task: String = "") {
        model.openOverview(destination, revision: model.state["revision"].text, project: project, task: task)
    }

    private func refresh() async {
        let requested = readKey
        var request = selection
        if let before = older.last { request["before"] = .int(before) }
        loading = true
        failure = nil
        defer { if requested == readKey { loading = false } }
        do {
            guard request["query"].text.utf8.count <= 256 else {
                failure = "Use a shorter search."
                return
            }
            if !request["query"].text.isEmpty { try await Task.sleep(nanoseconds: 180_000_000) }
            let response = try await model.read("/api/ledger/read", body: request)
            try Task.checkCancellation()
            guard requested == readKey else { return }
            page = response
            historyGeneration = model.lessonGeneration
            entries = response["entries"].items
            if let target = requestedCorrection, target == focusedID {
                requestedCorrection = nil
                if let entry = entries.first, entry.id == target, entry["kind"] == "assessment",
                   !entry["withheld"].flag, !entry["archived"].flag, entry["superseded_by"].isNull,
                   correcting.isNull {
                    correcting = entry
                }
            }
        } catch is CancellationError {
        } catch {
            guard !Task.isCancelled, requested == readKey else { return }
            failure = "Couldn’t load the ledger. Check that the service is running."
        }
    }

    @ViewBuilder private var taskContext: some View {
        let context = DecisionContext(model, page: .inbox)
        HStack {
            Text("Task instructions").font(.headline)
            Spacer()
            if context.canGuideManager {
                Button("Clarify with Manager") { open(.decisions, task: model.taskID) }
            }
        }
        if !model.task["description"].text.isEmpty {
            Text(verbatim: model.task["description"].text).textSelection(.enabled)
        }
        ForEach(page["deliveries"].items, id: \.id) { item in
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Text("Manager · Revision \(item["revision"].number ?? 1)").bold()
                    Text(desktopWords(item["state"].text)).foregroundColor(.secondary)
                    Spacer()
                    Text(item["created_at"].localTime).font(.caption).foregroundColor(.secondary)
                }
                Text(verbatim: item["body"].isNull ? "Text withheld" : item["body"].text).textSelection(.enabled)
                if !item["acknowledged_at"].isNull {
                    Label("Acknowledged by Manager · \(item["acknowledged_at"].localTime)", systemImage: "checkmark.circle")
                        .font(.caption).foregroundColor(.secondary)
                }
            }
        }
        if page["older_deliveries"].flag { Text("Only the latest 20 messages are shown.").font(.caption) }
        if let taskID {
            DisclosureGroup("Lesson delivery history", isExpanded: $showReceipts) {
                if showReceipts {
                    LessonBrowser(model: model, receivingTask: taskID)
                        .id(model.lessonGeneration)
                }
            }
        }
        Divider()
        HStack {
            Text("Shared findings").font(.headline)
            Spacer()
            Picker("Scope", selection: $allTasks) {
                Text("This task").tag(false)
                Text("Whole project").tag(true)
            }.pickerStyle(.segmented).labelsHidden().frame(maxWidth: 260)
        }
    }

    @ViewBuilder private var filters: some View {
        if focusedID != nil {
            Button("Back to results") { focusedID = nil; requestedCorrection = nil }
        } else {
            HStack {
                TextField("Find a task, agent, file or decision", text: $query)
                    .textFieldStyle(.roundedBorder)
                Picker("Entry type", selection: $filter) {
                    ForEach(LedgerFilter.allCases, id: \.self) { scope in Text(scope.label).tag(scope) }
                }.labelsHidden().frame(width: 156)
                Button { filterDate.toggle() } label: { Image(systemName: "calendar") }.help("Filter by date")
                Button { reload += 1 } label: { Image(systemName: "arrow.clockwise") }.help("Refresh ledger")
            }
            if filterDate {
                HStack {
                    DatePicker("Entries on", selection: $date, displayedComponents: .date).fixedSize()
                    Button("Any date") { filterDate = false }
                }
            }
        }
    }

    private func author(_ item: J) -> String {
        switch item["kind"].text {
        case "assessment":
            let provider = item["provider"].text
            return (provider == "agy" ? "Antigravity" : provider.capitalized) + " · " + desktopWords(item["role"].text).capitalized
        case "check": return "AgentPane"
        default: return "You"
        }
    }

    private func evidence(_ item: J) -> String {
        var parts = [String]()
        let revision = item["base_revision"].text
        if !revision.isEmpty {
            if page["head"].isNull { parts.append("Checkout unavailable") }
            else if page["head"].text != revision { parts.append("Earlier revision") }
            parts.append(String(revision.prefix(8)))
        }
        if item["workspace"] == "isolated_worktree" { parts.append("Separate workspace · check before reuse") }
        if item["workspace"] == "main_checkout" { parts.append("Original folder") }
        if !item["task_title"].isNull { parts.append(item["task_title"].text) }
        parts.append(contentsOf: item["files"].items.map(\.text))
        return parts.joined(separator: " · ")
    }

    private func card(_ item: J) -> some View {
        VStack(alignment: .leading, spacing: 11) {
            HStack {
                Text(item["kind"].text.capitalized).font(.caption.bold()).foregroundColor(.blue)
                    .padding(.horizontal, 8).padding(.vertical, 4).background(Color.blue.opacity(0.12)).cornerRadius(5)
                if !item["withheld"].flag { Text(author(item)).bold() }
                Text("#\(item["sequence"].number ?? 0)").font(.caption).foregroundColor(.secondary)
                Spacer()
                Text(item["created_at"].localTime).font(.caption).foregroundColor(.secondary)
            }
            if item["withheld"].flag {
                Text("Source unavailable or withheld for privacy.").foregroundColor(.secondary)
            } else {
                Text(verbatim: item["kind"] == "decision" ? desktopWords(item["text"].text).capitalized : item["text"].text)
                    .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                if !evidence(item).isEmpty {
                    Label(evidence(item), systemImage: "point.3.connected.trianglepath.dotted")
                        .font(.callout).foregroundColor(.secondary).textSelection(.enabled)
                }
                if item["citation_unavailable"].flag {
                    let status = item["superseded_by"].present ? "Corrected" : "Withdrawn"
                    Text("\(status) · Unavailable for citation. Identical lessons on this path stay out of future hints and citations.")
                        .font(.caption).foregroundColor(.secondary)
                }
                HStack {
                    if !item["task_id"].isNull && item["task_id"].text != taskID {
                        Button("Open task") { open(.inbox, task: item["task_id"].text) }
                    }
                    if let id = item.fields["supersedes"], !id.isNull {
                        Button("Original entry") { focusedID = id.text }
                    }
                    if !item["superseded_by"].isNull {
                        Button("View correction") { focusedID = item["superseded_by"].text }
                    } else if item["kind"] == "assessment" || item["kind"] == "correction" {
                        if !item["archived"].flag {
                            Button("Add correction") { correcting = item }.disabled(!correcting.isNull)
                        }
                        if model.state.workflowForProject(project).canCreateTasks {
                            Button("Use in new task") { cite(item) }
                                .disabled(model.newTicketBlock != nil || item["citation_unavailable"].flag)
                        }
                    }
                }
                DisclosureGroup("Source details") {
                    VStack(alignment: .leading) {
                        Text("Ledger entry \(item.id)")
                        if !item["attempt_id"].isNull { Text("Attempt \(item["attempt_id"].text)") }
                        if !item["candidate_hash"].isNull { Text("Candidate \(item["candidate_hash"].text)") }
                        if !item["status"].isNull { Text(desktopWords(item["status"].text)) }
                    }.textSelection(.enabled)
                }.font(.caption).foregroundColor(.secondary)
            }
        }.padding(16).frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 10))
            .overlay(RoundedRectangle(cornerRadius: 10).stroke(Color.secondary.opacity(0.20)))
    }

    private func cite(_ item: J) {
        let citation = LedgerCitation(id: item.id, projectID: project, title: String(item["text"].text.prefix(90)))
        model.newTicket()
        if model.creatingTicket && model.projectID == citation.projectID { model.ledgerCitation = citation }
    }

    private var correctionEditor: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Correct entry #\(correcting["sequence"].number ?? 0)").font(.headline)
            Text(verbatim: correcting["text"].text).lineLimit(3).foregroundColor(.secondary)
            TextEditor(text: $note).frame(height: 68).border(Color.secondary.opacity(0.3))
                .accessibilityLabel("Correction")
            Text("Shared with this project’s agents. Leave out passwords and tokens. \(note.utf8.count)/1,024 bytes.")
                .font(.caption).foregroundColor(.secondary)
            HStack {
                Button("Cancel") { note = ""; correcting = .null }
                Button("Save correction…") {
                    let body: J = ["kind":"ledger_correction", "operation_id":.string(UUID().uuidString),
                                   "project_id":.string(project),"entry_id":correcting["id"],"text":.string(note)]
                    model.submit("/api/ledger/correction", body: body, confirm: "Add correction",
                        detail: "\(model.project["display_name"].text) · Entry \(correcting.id)\nKeep the original finding and link this correction. If it has a lesson, withdraw that lesson and its repeats. \(withdrawalEffects)\n\n" + note) { _ in
                        guard correcting["id"] == body["entry_id"],
                              note.utf8.elementsEqual(body["text"].text.utf8) else { return }
                        correcting = .null
                        note = ""
                        query = ""
                        focusedID = nil
                        filter = .all
                        filterDate = false
                        older.removeAll()
                        reload += 1
                    }
                }.disabled(note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || note.utf8.count > 1024 || model.busy)
            }
        }
    }
}

private let withdrawalEffects = """
Identical observations on the same path stay out of future hints and citations. History and independently written notes remain. Linked knowledge may need a new preview, queued work may pause and schedules may need approval again. This cannot recall an in-flight or previous response.
"""

private enum LessonScope: Equatable {
    case list, recurring, compare
    case source(J, String?)
    case explain(J, String)
}

@MainActor
private struct LessonBrowser: View {
    @ObservedObject var model: DesktopModel
    let receivingTask: String?
    let history: ((J, Bool) -> Void)?
    @State private var scope: LessonScope
    @State private var sourceTask: String?
    @State private var query = ""
    @State private var path: String?
    @State private var selected: [J] = []
    @State private var receiver = ""
    @State private var cursors: [J] = []
    @State private var reload = 0
    @State private var loadedKey: J = .null
    @State private var page: J = .null
    @State private var failure: String?

    init(model: DesktopModel, receivingTask: String? = nil, destination: LessonDestination? = nil,
         history: ((J, Bool) -> Void)? = nil) {
        self.model = model
        self.receivingTask = receivingTask
        self.history = history
        _sourceTask = State(initialValue: destination?.taskID)
        _scope = State(initialValue: destination?.source.map { .source($0, destination?.receiptRevision) } ?? .list)
    }

    private var project: String { model.projectID }
    private var rows: [J] { page["items"].items }
    private var revision: J { page["controls"]["revision"] }
    private var tickets: [WorkspaceTicket] { model.workspaceIndex.byProject[project] ?? [] }

    private var request: J {
        var body: J = ["project_id": .string(project)]
        if let receivingTask {
            body["view"] = "context"
            body["task_id"] = .string(receivingTask)
            return body
        }
        switch scope {
        case .list, .recurring:
            body["view"] = scope == .list ? "lessons" : "recurring"
            if let path { body["path"] = .string(path) }
            if let sourceTask { body["task_id"] = .string(sourceTask) }
            let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
            if !term.isEmpty { body["query"] = .string(term) }
        case .source(let identity, _):
            body["view"] = "lessons"
            body["entry_id"] = identity["entry_id"]
        case .compare:
            body["view"] = "compare"
            body["entries"] = .array(selected)
        case .explain(let identity, let task):
            body["view"] = "explain"
            body["entry_id"] = identity["entry_id"]
            body["task_id"] = .string(task)
        }
        return body
    }

    private var readKey: J {
        [request, cursors.last ?? .null, .int(Int64(reload)), model.state["revision"],
         .string(model.lessonGeneration.uuidString)]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if receivingTask == nil { controls }
            if request["query"].text.utf8.count > 256 {
                Text("Shorten the search to 256 bytes.").foregroundColor(.orange)
            } else if loadedKey != readKey {
                ProgressView("Loading lessons…").controlSize(.small)
            } else if let failure {
                Text(failure).foregroundColor(.orange)
                Button("Retry from the start") { restart() }
            } else {
                results
                HStack {
                    if !cursors.isEmpty { Button("Previous page") { cursors.removeLast() } }
                    if !page["next"].isNull { Button("Next page") { cursors.append(page["next"]) } }
                    Spacer()
                    Button("Refresh lessons") { restart() }
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .task(id: readKey) { await load() }
    }

    private func restart() {
        cursors.removeAll()
        reload += 1
    }

    private func load() async {
        let key = readKey
        var body = request
        guard body["query"].text.utf8.count <= 256 else { return }
        if let before = cursors.last { body["before"] = before }
        page = .null
        loadedKey = .null
        failure = nil
        do {
            if body["query"].present { try await Task.sleep(nanoseconds: 200_000_000) }
            let response = try await model.read("/api/ledger/lessons", body: body)
            guard !Task.isCancelled, key == readKey else { return }
            switch scope {
            case .source(let identity, _), .explain(let identity, _):
                if !response["unavailable"].flag && response["items"].items.first?.lessonIdentity != identity {
                    throw DesktopError.stale
                }
            default: break
            }
            page = response
        } catch is CancellationError {
            return
        } catch {
            guard !Task.isCancelled, key == readKey else { return }
            failure = (error as? DesktopError ?? .unavailable).localizedDescription
        }
        loadedKey = key
    }

    private func browse(_ next: LessonScope) {
        cursors.removeAll()
        scope = next
    }

    @ViewBuilder private var controls: some View {
        HStack {
            Button("All lessons") {
                path = nil
                sourceTask = nil
                query = ""
                browse(.list)
            }
            Button("Recurring") {
                sourceTask = nil
                browse(.recurring)
            }
            Button("Compare (\(selected.count))") { browse(.compare) }.disabled(selected.isEmpty)
            if !selected.isEmpty {
                Button("Clear selection") {
                    selected.removeAll()
                    if scope == .compare { browse(.list) }
                }
            }
        }
        if scope == .list || scope == .recurring {
            TextField("Search observations, file paths or source task IDs", text: $query)
                .textFieldStyle(.roundedBorder)
                .onChange(of: query) { _ in cursors.removeAll() }
                .onSubmit { restart() }
            if let sourceTask { Text("Source task · \(taskName(sourceTask))").font(.callout) }
            if path != nil {
                Text("Same file only · choose All lessons to search other files.").font(.callout)
            }
            if scope == .recurring {
                Text("Recent lessons only · older lessons may be omitted. We check up to 20 recent candidates and group identical observations on the same path across tasks. Lessons awaiting delivery or file proof do not count. For different wording, choose Compare same file.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Text("Select up to 16 verified sources across files and pages. Compare to review or withdraw them together.")
                .font(.caption).foregroundColor(.secondary)
        } else {
            Button("Back to lessons") { browse(.list) }
        }
        Picker("Was this shared with a task?", selection: Binding(get: { receiver }, set: { task in
            receiver = task
            if case .explain(let identity, _) = scope {
                browse(task.isEmpty ? .source(identity, nil) : .explain(identity, task))
            }
        })) {
            Text("Choose a task").tag("")
            ForEach(tickets) { ticket in
                Text(verbatim: ticket.task["title"].text + " · " + String(ticket.id.prefix(8))).tag(ticket.id)
            }
        }.lineLimit(1)
    }

    @ViewBuilder private var results: some View {
        if !page["controls"]["enabled"].flag {
            Label("Automatic memory is off. Saved history remains available.", systemImage: "pause.circle")
                .font(.callout).foregroundColor(.secondary)
        }
        if page["unavailable"].flag {
            Text("This lesson is unavailable.").foregroundColor(.secondary)
        } else if rows.isEmpty {
            Text(emptyMessage).foregroundColor(.secondary)
        } else if receivingTask != nil {
            ForEach(rows, id: \.id) { receipt in receiptCard(receipt) }
        } else if scope == .recurring {
            ForEach(rows, id: \.lessonEntry) { group in
                DisclosureGroup {
                    ForEach(group["sources"].items, id: \.lessonEntry) { item in sourceCard(item) }
                } label: {
                    VStack(alignment: .leading, spacing: 5) {
                        if let first = group["sources"].items.first {
                            Text(verbatim: first["observation"].text).font(.headline)
                            Text(verbatim: first["path"].text)
                        }
                        Text("\(group["tasks"].number ?? 0) tasks · \(group["support"].number ?? 0) without recorded or uncertain exposure")
                            .font(.caption).foregroundColor(.secondary)
                    }
                }
                Divider()
            }
        } else {
            if scope == .compare { batchActions }
            if case .source(_, let revision?) = scope {
                Text(verbatim: "Receipt revision · " + revision).font(.caption).textSelection(.enabled)
            }
            if case .explain(_, let task) = scope {
                Text("Shared with \(taskName(task))?").font(.headline)
                explanation
                Button("View task context") {
                    model.openLessonTask(projectID: project, taskID: task, tab: .context)
                }
            }
            ForEach(rows, id: \.lessonEntry) { item in sourceCard(item) }
        }
    }

    private var emptyMessage: String {
        if !page["next"].isNull { return "No matches on this page. Try the next page." }
        if receivingTask != nil { return "No lesson responses recorded for this task." }
        if scope == .recurring { return "No repeated lessons in this window. Try All lessons for older sources." }
        return "No visible lessons match. Choose All lessons to clear filters."
    }

    @ViewBuilder private var explanation: some View {
        switch page["match"].text {
        case "served": Text("A reply to the agent included this lesson. We can’t tell whether the agent followed the advice.")
        case "selected_unconfirmed": Text("The lesson was selected. We can’t confirm that the agent received it.")
        case "no_selection":
            Text("There’s no record that this lesson was selected for the task.")
            let facts = page["match_facts"]
            if facts["latest_attempt_id"].present {
                VStack(alignment: .leading, spacing: 4) {
                    Text("Latest attempt · \(facts["latest_attempt_id"].text)").textSelection(.enabled)
                    if case .bool(let later) = facts["accepted_later"] {
                        Text(later ? "The lesson was accepted after this attempt was created."
                                   : "The lesson was already accepted when this attempt was created.")
                    }
                    if let count = facts["frozen_count"].number, (0...3).contains(count) {
                        Text("Hints saved for this attempt · \(count) of 3")
                    }
                }.font(.callout)
            }
            Text("Each attempt can select up to three hints. The source below shows current availability. The records do not explain why this lesson was absent.")
                .font(.caption).foregroundColor(.secondary)
        default: Text("The available records cannot establish whether this lesson was selected.")
        }
    }

    private func taskName(_ id: String) -> String {
        guard let ticket = tickets.first(where: { $0.id == id }) else { return id }
        return ticket.task["title"].text + " · " + id
    }

    private func receiptCard(_ receipt: J) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("\(desktopWords(receipt["role"].text).capitalized) · \(WorkspaceTicket.providerName(receipt["provider"].text))").font(.headline)
            Text(verbatim: "Attempt " + receipt["attempt_id"].text).font(.caption).textSelection(.enabled)
            if receipt["served_at"].isNull {
                Text("Delivery unknown · reserved \(receipt["reserved_at"].localTime)").foregroundColor(.orange)
            } else {
                Text("Local response sent · \(receipt["served_at"].localTime)").foregroundColor(.secondary)
            }
            ForEach(Array(receipt["items"].items.enumerated()), id: \.offset) { _, item in
                Divider()
                if item["availability"] == "unavailable" {
                    Text("Lesson unavailable").foregroundColor(.secondary)
                } else {
                    sourceDetails(item)
                    Text(matchReason(item)).font(.callout)
                    Text(verbatim: "Receipt revision · " + item["revision"].text).font(.caption).textSelection(.enabled)
                    Button("Open source and correction options") {
                        model.openLessons(projectID: project, source: item, receiptRevision: item["revision"].text)
                    }
                }
            }
        }.taskPanel()
    }

    private func matchReason(_ item: J) -> String {
        switch item["reason"].text {
        case "path": return "Matched the file path"
        case "terms": return "Matched task terms"
        default: return "Reason unavailable"
        }
    }

    @ViewBuilder private var batchActions: some View {
        let support = Set(rows.filter { $0["exposure"] == "none" }.map { $0["task_id"].text })
        Text("Compare selected sources").font(.headline)
        Text("\(support.count) distinct tasks without recorded or uncertain exposure. A receipt cannot establish influence. Check that at least two qualifying tasks support the same procedure before drafting a guide.")
            .font(.callout).foregroundColor(.secondary)
        HStack {
            Button("Draft guide") { model.openLessonDraft(projectID: project, sources: rows, guide: true) }
                .disabled(support.count < 2)
            Button("Stop using selection…") { stop(rows) }.disabled(model.busy)
        }
    }

    private func sourceCard(_ item: J) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            sourceDetails(item)
            HStack {
                Button("Open report") { history?(item, false) }
                Button("Add correction") { history?(item, true) }
                Button("Stop using…") { stop([item]) }.disabled(model.busy)
            }
            if item["availability"] == "awaiting_proof" {
                Button("Verify evidence…") {
                    model.submitMemory(projectID: project, revision: revision,
                        change: ["action": "verify", "target": item.lessonIdentity],
                        confirm: "Verify evidence",
                        detail: "Check the accepted file and save proof if it matches.\n\n" + targetDescription(item))
                }.disabled(model.busy)
            }
            if item["availability"] == "available" {
                HStack {
                    let chosen = selected.contains(item.lessonIdentity)
                    Button(chosen ? "Remove from selection" : "Select for Compare") {
                        if chosen {
                            selected.removeAll { $0 == item.lessonIdentity }
                            if selected.isEmpty && scope == .compare { browse(.list) }
                        } else { selected.append(item.lessonIdentity) }
                    }.disabled(!chosen && selected.count >= 16)
                    Button("Draft project note") {
                        model.openLessonDraft(projectID: project, sources: [item], guide: false)
                    }
                }
            }
            HStack {
                Button("Compare same file") {
                    path = item["path"].text
                    sourceTask = nil
                    query = ""
                    if item["availability"] == "available" && !selected.contains(item.lessonIdentity) && selected.count < 16 {
                        selected.append(item.lessonIdentity)
                    }
                    browse(.list)
                }
                Button("Check sharing") { browse(.explain(item.lessonIdentity, receiver)) }
                    .disabled(!tickets.contains { $0.id == receiver })
                    .help("Choose a task above to see if a reply included this lesson.")
            }
        }.taskPanel()
    }

    @ViewBuilder private func sourceDetails(_ item: J) -> some View {
        let task = item["task_id"].text
        Text(verbatim: item["observation"].text).font(.headline).textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
        Label { Text(verbatim: item["path"].text).textSelection(.enabled) } icon: { Image(systemName: "doc") }
        Text(verbatim: "Source task · " + taskName(task)).font(.callout).textSelection(.enabled)
        Text("\(desktopWords(item["role"].text).capitalized) · \(WorkspaceTicket.providerName(item["provider"].text)) · Accepted \(item["accepted_at"].localTime)")
            .font(.caption).foregroundColor(.secondary)
        Text(verbatim: "Check · " + (item["check_name"].present ? item["check_name"].text : item["check_id"].text))
        Text(availability(item)).font(.callout).foregroundColor(.secondary)
        if item["exposure"].present {
            Text(exposure(item)).font(.callout).bold()
        }
        DisclosureGroup("Evidence details") {
            VStack(alignment: .leading) {
                Text("Ledger entry \(item.lessonEntry)")
                Text("Source attempt \(item["attempt_id"].text)")
                Text("Check \(item["check_id"].text)")
                Text("Run \(item["run_id"].text)")
                Text("Snapshot \(item["snapshot_id"].text)")
            }.font(.caption).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
        }
        Button("Open source task") { model.openLessonTask(projectID: project, taskID: task) }
            .accessibilityLabel("Open source task \(taskName(task))")
    }

    private func availability(_ item: J) -> String {
        switch item["availability"].text {
        case "available": return "Verified source · matching still depends on the receiving checkout and memory settings."
        case "awaiting_delivery": return "Accepted · waiting for Apply or delivery confirmation."
        default: return "Unverified file · a fresh match can still check it. Verify evidence before comparing or drafting."
        }
    }

    private func exposure(_ item: J) -> String {
        switch item["exposure"].text {
        case "none": return "No matching exposure recorded"
        case "confirmed": return "Possible echo · matching response confirmed. Excluded from support."
        default: return "Possible echo · exposure uncertain. Excluded from support."
        }
    }

    private func targetDescription(_ item: J) -> String {
        "\(item["path"].text) · \(item["task_id"].text)\n\(item["observation"].text)\nEntry \(item.lessonEntry)"
    }

    private func stop(_ sources: [J]) {
        let targets = sources.map(targetDescription).joined(separator: "\n\n")
        model.submitMemory(projectID: project, revision: revision,
            change: ["action": "stop", "targets": .array(sources.map(\.lessonIdentity))],
            confirm: "Stop using", detail: "Withdraw all \(sources.count) selected sources together. \(withdrawalEffects)\n\n\(targets)")
    }
}

private extension J {
    var lessonEntry: String { self["entry_id"].text }
}
