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

private enum MemorySection: String, CaseIterable {
    case notes = "Notes", lessons = "Lessons", ledger = "Ledger"
}

@MainActor
struct ProjectLedgerView: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    var taskID: String? = nil

    var body: some View {
        let key = [model.identity?.instanceKey ?? "", model.identity?.incarnation ?? "", model.projectID]
        if model.projectID.isEmpty || model.project.isNull {
            VStack(alignment: .leading, spacing: studio.gap) {
                Text("Memory").font(studio.title).accessibilityAddTraits(.isHeader)
                Label("Choose a project to see its notes, lessons and ledger.", systemImage: "folder")
            }.padding(studio.inset).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        } else if let taskID {
            LedgerContents(model: model, taskID: taskID).id(key + [taskID])
        } else {
            LedgerContents(model: model, taskID: nil).id(key)
        }
    }
}

@MainActor
private struct LedgerContents: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let taskID: String?
    @State private var query = ""
    @State private var filter = LedgerFilter.all
    @State private var filterDate = false
    @State private var date = Date()
    @State private var allTasks = false
    @State private var focusedID: String?
    @State private var selectedID: String?
    @State private var page: J = .null
    @State private var older: [Int64] = []
    @State private var reload = 0
    @State private var loading = false
    @State private var failure: String?
    @State private var correcting: J = .null
    @State private var requestedCorrection: String?
    @State private var note = ""
    @State private var section = MemorySection.ledger
    private var lessons: Bool { section == .lessons }
    @State private var destination: LessonDestination?
    @State private var showReceipts = false
    @State private var loadedKey: J = .null

    private var project: String { model.projectID }
    private var entries: [J] { loadedKey == readKey ? page["entries"].items : [] }
    private var selected: J? {
        guard let selectedID else { return entries.first }
        return entries.first { $0.id == selectedID }
    }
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
        [selection, .int(Int64(reload)), older.last.map(J.int) ?? .null, model.state["revision"],
         .string(model.lessonGeneration.uuidString), .string(section.rawValue)]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            if taskID == nil {
                HStack {
                    Text("Memory").font(studio.title).accessibilityAddTraits(.isHeader)
                    Picker("Project memory", selection: model.guardedSelection($section)) {
                        ForEach(MemorySection.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                    }.pickerStyle(.segmented).labelsHidden().accessibilityLabel("Project memory")
                        .frame(maxWidth: 340)
                        .disabled(!correcting.isNull || model.busy || model.confirmation != nil || model.pending != nil)
                    Spacer()
                    Button("Project settings") {
                        open(.projects)
                        if model.page == .projects { model.projectSetupPanel = "Repository" }
                    }.desktopAction(.secondary)
                    Button("Open board") { open(.board) }.desktopAction(.secondary)
                }.padding(.horizontal, studio.inset).padding(.top, studio.gap)
                if section == .notes {
                    MemoryNotes(model: model)
                } else if lessons {
                    LessonBrowser(model: model, destination: destination) { source, correct in
                        guard model.canDiscardEdits() else { return }
                        older.removeAll()
                        focusedID = source.lessonEntry
                        requestedCorrection = correct ? source.lessonEntry : nil
                        section = .ledger
                    }.id(destination?.id ?? model.lessonGeneration)
                } else {
                    projectLedger
                }
            } else {
                taskContext
                if !correcting.isNull { correctionEditor.studioCard() }
                VStack(alignment: .leading, spacing: studio.gap) { filters }.studioCard()
                ledgerResults
                paging
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .protectEdits(model, name: "finding correction", when: !note.isEmpty)
        .onChange(of: selection) { _ in older.removeAll(); selectedID = nil; page = .null }
        .onChange(of: older) { _ in selectedID = nil }
        .onChange(of: model.lessonGeneration) { _ in
            destination = nil
            requestedCorrection = nil
            selectedID = nil
            focusedID = nil
            older.removeAll()
            page = .null
        }
        .onChange(of: section) { next in
            if next != .ledger { loadedKey = .null; requestedCorrection = nil }
            if next != .lessons { destination = nil }
        }
        .task(id: model.lessonDestination?.id) {
            if taskID == nil, let target = model.takeLessonDestination(projectID: project) {
                destination = target
                section = .lessons
            }
        }
        .task(id: readKey) {
            if section == .ledger && model.lessonDestination == nil { await refresh() }
        }
    }

    private var projectLedger: some View {
        let current = selected
        return LibrarySplit(minimumListWidth: 318) {
            VStack(alignment: .leading, spacing: studio.gap) {
                filters
                LazyVStack(alignment: .leading, spacing: studio.rowGap) {
                    ForEach(entries, id: \.id) { item in
                        let title = item["withheld"].flag ? "Source unavailable or withheld" : entryText(item)
                        let kind = item["kind"] == "knowledge" ? "Approved note" : item["kind"].text.capitalized
                        LibraryRow(title: title, subtitle: "\(kind) · #\(item["sequence"].number ?? 0) · \(item["created_at"].localTime)",
                                   selected: item.id == current?.id) {
                            guard entries.contains(item) else { return }
                            selectedID = item.id
                        }
                    }
                }
                paging
            }.disabled(!correcting.isNull)
        } detail: {
            ScrollView {
                VStack(alignment: .leading, spacing: studio.gap) {
                    if !correcting.isNull {
                        correctionEditor
                    } else {
                        Text("Ledger").font(studio.title).accessibilityAddTraits(.isHeader)
                        Text("Recheck earlier findings before use. Only approved instructions direct new work.")
                            .font(studio.secondary).foregroundColor(studio.muted)
                        ledgerResults
                    }
                }.frame(maxWidth: .infinity, alignment: .leading).padding(1)
            }.id(correcting.isNull ? ["entry", current?.id ?? ""] : ["correction", correcting.id])
        }
    }

    @ViewBuilder private var ledgerResults: some View {
        if let failure {
            HStack {
                Label(failure, systemImage: "exclamationmark.triangle").foregroundColor(studio.colors.bad)
                Button("Try again") { reload += 1 }.desktopAction(.secondary)
            }
        } else if entries.isEmpty {
            if loading || loadedKey != readKey { ProgressView("Loading entries…").controlSize(.small) }
            else if !page.isNull {
                VStack(alignment: .leading, spacing: studio.gap) {
                    if focusedID != nil {
                        Label("Entry unavailable. Go back to results to choose another entry.", systemImage: "doc")
                    } else if !page["next"].isNull {
                        Label("No matches on this page. Try Older entries.", systemImage: "magnifyingglass")
                    } else if filtering {
                        Label("No entries match these filters.", systemImage: "magnifyingglass")
                    } else {
                        Label("No ledger entries yet", systemImage: "clock").font(.headline)
                        Text("Findings, decisions and checks appear here as tasks run.").foregroundColor(studio.muted)
                    }
                }.studioCard()
            }
        } else if taskID == nil {
            if let selected { card(selected) }
            else { Text("Choose an entry to review its source.") }
        } else {
            LazyVStack(alignment: .leading, spacing: studio.gap) {
                ForEach(entries, id: \.id) { item in card(item) }
            }
        }
    }

    @ViewBuilder private var paging: some View {
        if !older.isEmpty { Button("Newer entries") { older = Array(older.dropLast()) }.desktopAction(.secondary).disabled(loading) }
        if loadedKey == readKey, let next = page["next"].number {
            Button("Older entries") { older.append(next) }.desktopAction(.secondary).disabled(loading)
        }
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
                failure = "Shorten your search to 256 bytes or less."
                return
            }
            if !request["query"].text.isEmpty { try await Task.sleep(nanoseconds: 180_000_000) }
            let response = try await model.read("/api/ledger/read", body: request)
            try Task.checkCancellation()
            guard requested == readKey else { return }
            page = response
            loadedKey = requested
            if let target = requestedCorrection, target == focusedID {
                requestedCorrection = nil
                if let entry = response["entries"].items.first, entry.id == target, entry["kind"] == "assessment",
                   !entry["withheld"].flag, !entry["archived"].flag, entry["superseded_by"].isNull,
                   correcting.isNull {
                    correcting = entry
                }
            }
        } catch is CancellationError {
        } catch {
            guard !Task.isCancelled, requested == readKey else { return }
            failure = "Couldn’t load ledger entries. Check that the service is running."
        }
    }

    @ViewBuilder private var taskContext: some View {
        let context = DecisionContext(model, page: .inbox)
        TaskComments(context: context)
        Button("Review shared notes and attachments") {
            guard context.current else { model.showError(DesktopError.stale.localizedDescription); return }
            open(.automation, task: context.task.id)
            if model.page == .automation && model.taskID == context.task.id {
                model.requestedAutomationSection = .task
            }
        }.desktopAction(.secondary)
        HStack {
            Text("Task instructions").font(.headline)
            Spacer()
            if context.canGuideManager {
                Button("Clarify task with Manager") { open(.decisions, task: model.taskID) }.desktopAction(.secondary)
            }
        }
        if !model.task["description"].text.isEmpty {
            Text(verbatim: model.task["description"].text).textSelection(.enabled)
        }
        ForEach(page["deliveries"].items, id: \.id) { item in
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Text("Manager · Revision \(item["revision"].number ?? 1)").bold()
                    Text(desktopWords(item["state"].text)).foregroundColor(studio.muted)
                    Spacer()
                    Text(item["created_at"].localTime).font(.caption).foregroundColor(studio.muted)
                }
                Text(verbatim: item["body"].isNull ? "Text withheld" : item["body"].text).textSelection(.enabled)
                if !item["acknowledged_at"].isNull {
                    Label("Acknowledged by Manager · \(item["acknowledged_at"].localTime)", systemImage: "checkmark.circle")
                        .font(.caption).foregroundColor(studio.muted)
                }
            }
        }
        if page["older_deliveries"].flag { Text("Only the latest 20 messages are shown.").font(.caption) }
        if let taskID {
            StudioDisclosure("Lesson delivery for this task", isExpanded: $showReceipts) {
                LessonBrowser(model: model, receivingTask: taskID).id(model.lessonGeneration)
            }
        }
        Divider()
        HStack {
            Text("Findings").font(.headline)
            Spacer()
            Picker("Scope", selection: $allTasks) {
                Text("This task").tag(false)
                Text("Whole project").tag(true)
            }.pickerStyle(.segmented).labelsHidden().frame(maxWidth: 260)
        }
    }

    private var filtering: Bool {
        !query.isEmpty || filter != .all || filterDate
    }

    @ViewBuilder private var filters: some View {
        if focusedID != nil {
            Button("Back to results") { focusedID = nil; requestedCorrection = nil }.desktopAction(.navigation)
        } else {
            HStack {
                Label("Search ledger", systemImage: "magnifyingglass").font(.headline)
                Spacer()
                Button { reload += 1 } label: { Image(systemName: "arrow.clockwise") }
                    .desktopAction(.secondary).desktopIcon("Refresh ledger")
            }
            TextField("Task, agent, file or decision", text: $query).textFieldStyle(.roundedBorder).desktopFind()
            Picker("Entry type", selection: $filter) {
                ForEach(LedgerFilter.allCases, id: \.self) { scope in Text(scope.label).tag(scope) }
            }
            HStack {
                Button { filterDate.toggle() } label: { Label("Date", systemImage: "calendar") }
                    .desktopAction(.secondary).help("Filter by date")
                if filtering {
                    Button("Clear filters") {
                        query = ""
                        filter = .all
                        filterDate = false
                    }.desktopAction(.navigation)
                }
            }
            if filterDate {
                DatePicker("Entries on", selection: $date, displayedComponents: .date).fixedSize()
                Button("Any date") { filterDate = false }
            }
        }
    }

    private func author(_ item: J) -> String {
        switch item["kind"].text {
        case "assessment":
            let provider = item["provider"].text
            return (provider == "agy" ? "Antigravity" : provider.capitalized) + " · " + desktopWords(item["role"].text).capitalized
        case "check": return "Argus Prime"
        default: return "You"
        }
    }

    private func evidence(_ item: J) -> String {
        var parts = [String]()
        let revision = item["base_revision"].text
        if !revision.isEmpty {
            if page["head"].isNull { parts.append("Project version unavailable") }
            else if page["head"].text != revision { parts.append("Earlier revision") }
            parts.append(String(revision.prefix(8)))
        }
        if item["workspace"] == "isolated_worktree" { parts.append("Separate workspace · check before reuse") }
        if item["workspace"] == "main_checkout" { parts.append("Original folder") }
        if !item["task_title"].isNull { parts.append(item["task_title"].text) }
        parts.append(contentsOf: item["files"].items.map(\.text))
        return parts.joined(separator: " · ")
    }

    private func entryText(_ item: J) -> String {
        item["kind"] == "decision" ? desktopWords(item["text"].text).capitalized : item["text"].text
    }

    private func card(_ item: J) -> some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                StudioBadge(item["kind"] == "knowledge" ? "Approved note" : item["kind"].text.capitalized)
                if !item["withheld"].flag { Text(author(item)).bold() }
                Text("#\(item["sequence"].number ?? 0)").font(.caption).foregroundColor(studio.muted)
                Spacer()
                Text(item["created_at"].localTime).font(.caption).foregroundColor(studio.muted)
            }
            if item["withheld"].flag {
                Text("Source unavailable or withheld for privacy.").foregroundColor(studio.muted)
            } else {
                Text(verbatim: entryText(item))
                    .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                if !evidence(item).isEmpty {
                    Label(evidence(item), systemImage: "point.3.connected.trianglepath.dotted")
                        .font(studio.secondary).foregroundColor(studio.muted).textSelection(.enabled)
                }
                if item["citation_unavailable"].flag {
                    let status = item["superseded_by"].present ? "Corrected" : "Withdrawn"
                    Text("\(status) · You can’t reference this entry. Future hints and references exclude identical lessons for this file.")
                        .font(.caption).foregroundColor(studio.muted)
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
                        if model.state.canAddTask(to: project) {
                            Button("Reference in new task") { cite(item) }
                                .disabled(model.newTicketBlock != nil || item["citation_unavailable"].flag)
                                .help(model.newTicketBlock ?? "Include a historical reference in the draft. Recheck it before use.")
                        }
                    }
                }
                .desktopAction(.navigation)
                StudioDisclosure("Source details") {
                    VStack(alignment: .leading) {
                        Text("Ledger entry \(item.id)")
                        if !item["attempt_id"].isNull { Text("Attempt \(item["attempt_id"].text)") }
                        if !item["candidate_hash"].isNull { Text("Candidate \(item["candidate_hash"].text)") }
                        if !item["status"].isNull { Text(desktopWords(item["status"].text)) }
                    }.textSelection(.enabled)
                }.font(.caption).foregroundColor(studio.muted)
            }
        }.studioCard()
    }

    private func cite(_ item: J) {
        let citation = LedgerCitation(id: item.id, projectID: project, title: String(item["text"].text.prefix(90)))
        model.newTicket()
        if model.creatingTicket && model.projectID == citation.projectID { model.ledgerCitation = citation }
    }

    private var correctionEditor: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Correct entry #\(correcting["sequence"].number ?? 0)").font(.headline)
            Text(verbatim: correcting["text"].text).foregroundColor(studio.muted).textSelection(.enabled)
            Text("Correction").fontWeight(.semibold)
            TextEditor(text: $note).frame(minHeight: studio.bodySize * 6).border(studio.border)
                .accessibilityLabel("Correction")
            Text("Shared with this project’s agents. Leave out passwords and tokens. \(note.utf8.count)/1,024 bytes.")
                .font(.caption).foregroundColor(studio.muted)
            HStack {
                Button("Cancel") { note = ""; correcting = .null }.desktopAction(.secondary)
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
                }.desktopAction(.primary).disabled(note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || note.utf8.count > 1024 || model.busy)
            }
        }
    }
}

private let withdrawalEffects = """
Identical observations on the same path stay out of future hints and citations. History and independently written notes remain. Linked notes may need a new preview, queued work may pause and schedules may need approval again. This cannot recall responses sent or already on their way.
"""

private enum LessonScope: Equatable {
    case list, recurring, compare
    case source(J, String?)
    case explain(J, String)
}

@MainActor
private struct LessonBrowser: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let receivingTask: String?
    let history: ((J, Bool) -> Void)?
    @State private var scope: LessonScope
    @State private var sourceTask: String?
    @State private var query = ""
    @State private var path: String?
    @State private var selected: [J] = []
    @State private var highlightedID: String?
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
    private var highlighted: J? {
        guard let highlightedID else { return rows.first }
        return rows.first { $0.lessonEntry == highlightedID }
    }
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
        Group {
            if receivingTask == nil {
                LibrarySplit(minimumListWidth: 318) {
                    controls
                    if loadedKey == readKey, failure == nil {
                        if scope == .list || scope == .recurring { lessonList }
                        paging
                    }
                } detail: {
                    ScrollView {
                        VStack(alignment: .leading, spacing: studio.gap) {
                            Text(scope == .recurring ? "Repeated lessons" : "Lessons")
                                .font(studio.title).accessibilityAddTraits(.isHeader)
                            if scope == .list || scope == .recurring {
                                Text(scope == .recurring
                                     ? "Choose Draft project note on a verified source. For a guide, select sources from at least two independent tasks, then choose Compare → Draft guide."
                                     : "Open Repeated lessons for note and guide suggestions. Choose a task and check sharing to see what was sent.")
                                    .font(studio.secondary).foregroundColor(studio.muted)
                            }
                            response
                        }.frame(maxWidth: .infinity, alignment: .leading).padding(1)
                    }.id(highlighted?.lessonEntry)
                }
            } else {
                VStack(alignment: .leading, spacing: studio.gap) {
                    response
                    if loadedKey == readKey, failure == nil { paging }
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .onChange(of: request) { _ in highlightedID = nil }
        .onChange(of: cursors) { _ in highlightedID = nil }
        .task(id: readKey) { await load() }
    }

    @ViewBuilder private var response: some View {
        if request["query"].text.utf8.count > 256 {
            Text("Shorten the search to 256 bytes.").foregroundColor(studio.colors.warning)
        } else if loadedKey != readKey {
            ProgressView("Loading lessons…").controlSize(.small)
        } else if let failure {
            Text(failure).foregroundColor(studio.colors.warning)
            Button("Reload first page") { restart() }.desktopAction(.secondary)
        } else {
            results
        }
    }

    private var lessonList: some View {
        let current = highlighted?.lessonEntry
        return LazyVStack(alignment: .leading, spacing: studio.rowGap) {
            ForEach(rows, id: \.lessonEntry) { row in
                let source = scope == .recurring ? (row["sources"].items.first ?? .null) : row
                let chosen = scope == .list && selected.contains(source.lessonIdentity) ? "Selected for comparison · " : ""
                LibraryRow(title: source["observation"].text, subtitle: chosen + source["path"].text,
                           selected: row.lessonEntry == current) {
                    guard loadedKey == readKey, rows.contains(row) else { return }
                    highlightedID = row.lessonEntry
                }
            }
        }
    }

    @ViewBuilder private var paging: some View {
        HStack {
            if !cursors.isEmpty { Button("Previous page") { cursors = Array(cursors.dropLast()) } }
            if !page["next"].isNull { Button("Next page") { cursors.append(page["next"]) } }
        }.desktopAction(.navigation)
        Button("Refresh lessons") { restart() }.desktopAction(.secondary)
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
            }.accessibilityAddTraits(scope == .list && path == nil && sourceTask == nil && query.isEmpty ? .isSelected : [])
            Button("Repeated lessons") {
                sourceTask = nil
                browse(.recurring)
            }.accessibilityAddTraits(scope == .recurring ? .isSelected : [])
        }.desktopAction(.secondary)
        HStack {
            Button("Compare (\(selected.count))") { browse(.compare) }
                .disabled(selected.isEmpty).accessibilityAddTraits(scope == .compare ? .isSelected : [])
            if !selected.isEmpty {
                Button("Clear selection") {
                    selected.removeAll()
                    if scope == .compare { browse(.list) }
                }
            }
        }
        .desktopAction(.navigation)
        if scope == .list || scope == .recurring {
            Label("Search lessons", systemImage: "magnifyingglass").font(.headline)
            TextField("Observation, file or task ID", text: $query)
                .textFieldStyle(.roundedBorder).desktopFind()
                .accessibilityLabel("Search observations, file paths or source task IDs")
                .onChange(of: query) { _ in cursors.removeAll() }
                .onSubmit { restart() }
            if let sourceTask { Text("Source task · \(taskName(sourceTask))").font(.callout) }
            if path != nil {
                Text("Same file only · choose All lessons to search other files.").font(.callout)
            }
        } else {
            Button("Back to lessons") { browse(.list) }.desktopAction(.navigation)
        }
        Text("Check sharing with").font(.headline)
        Picker("Check sharing with", selection: Binding(get: { receiver }, set: { task in
            receiver = task
            if case .explain(let identity, _) = scope {
                browse(task.isEmpty ? .source(identity, nil) : .explain(identity, task))
            }
        })) {
            Text("Choose a task").tag("")
            ForEach(tickets) { ticket in
                Text(verbatim: ticket.task["title"].text + " · " + String(ticket.id.prefix(8))).tag(ticket.id)
            }
        }.labelsHidden().accessibilityLabel("Check sharing with").lineLimit(1)
        if tickets.isEmpty {
            Text("No tasks to check yet.").foregroundColor(studio.muted)
        }
    }

    @ViewBuilder private var results: some View {
        if !page["controls"]["enabled"].flag {
            Label("Automatic memory is off. Saved history remains available.", systemImage: "pause.circle")
                .font(.callout).foregroundColor(studio.muted)
        }
        if page["unavailable"].flag {
            Label("This lesson is unavailable. Refresh lessons to check again.", systemImage: "exclamationmark.triangle").foregroundColor(studio.colors.warning)
        } else if rows.isEmpty {
            Label(emptyMessage, systemImage: "book.closed").studioCard()
        } else if receivingTask != nil {
            ForEach(rows, id: \.id) { receipt in receiptCard(receipt) }
        } else if scope == .list || scope == .recurring {
            Text("Select up to 16 verified sources across files and pages. Choose Compare to review them or stop using them together.")
                .font(.caption).foregroundColor(studio.muted)
            if let highlighted {
                if scope == .recurring {
                    Text("We group identical lessons for the same file across tasks from up to 20 recent entries. Lessons awaiting delivery or file verification don’t count. Choose Compare same file to check different wording.")
                        .font(.caption).foregroundColor(studio.muted)
                    Text("\(highlighted["tasks"].number ?? 0) tasks · \(highlighted["support"].number ?? 0) with no known or possible prior sharing on record")
                        .font(.headline)
                    ForEach(highlighted["sources"].items, id: \.lessonEntry) { item in sourceCard(item) }
                } else {
                    sourceCard(highlighted)
                }
            } else {
                Text("Choose a lesson to review its source.")
            }
        } else {
            if scope == .compare {
                VStack(alignment: .leading, spacing: studio.gap) { batchActions }.studioCard()
            }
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
        if !query.isEmpty || path != nil || sourceTask != nil { return "No lessons match. Choose All lessons to clear filters." }
        return "No lessons yet. Open Memory → Ledger for earlier findings."
    }

    @ViewBuilder private var explanation: some View {
        switch page["match"].text {
        case "served":
            StudioBadge("Sent", .success)
            Text("A reply to the agent included this lesson. We can’t tell whether the agent followed the advice.")
        case "selected_unconfirmed":
            StudioBadge("Selected, delivery unknown", .pending)
            Text("The lesson was selected. We can’t confirm that the agent received it.")
        case "no_selection":
            StudioBadge("No selection recorded")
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
            Text("Each run can use up to three hints. We don’t know why this lesson was left out.")
                .font(.caption).foregroundColor(studio.muted)
        default:
            StudioBadge("Unknown", .pending)
            Text("The available records cannot establish whether this lesson was selected.")
        }
    }

    private func taskName(_ id: String) -> String {
        guard let ticket = tickets.first(where: { $0.id == id }) else { return id }
        return ticket.task["title"].text + " · " + id
    }

    private func receiptCard(_ receipt: J) -> some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("\(desktopWords(receipt["role"].text).capitalized) · \(WorkspaceTicket.providerName(receipt["provider"].text))").font(.headline)
            Text(verbatim: "Attempt " + receipt["attempt_id"].text).font(.caption).textSelection(.enabled)
            if receipt["served_at"].isNull {
                Text("Delivery unknown · reserved \(receipt["reserved_at"].localTime)").foregroundColor(studio.colors.warning)
            } else {
                Text("Lesson response sent · \(receipt["served_at"].localTime)").foregroundColor(studio.muted)
            }
            ForEach(Array(receipt["items"].items.enumerated()), id: \.offset) { _, item in
                Divider()
                if item["availability"] == "unavailable" {
                    Text("Lesson unavailable").foregroundColor(studio.muted)
                } else {
                    sourceDetails(item)
                    Text(matchReason(item)).font(.callout)
                    Text(verbatim: "Receipt revision · " + item["revision"].text).font(.caption).textSelection(.enabled)
                    Button("View source or correct it") {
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
        Text("Draft guide links the selected sources for review. You write the steps, save a draft and approve it separately.")
        Text("\(support.count) tasks may count as independent evidence. Check that at least two support the same steps before drafting a guide.")
            .font(.callout).foregroundColor(studio.muted)
        HStack {
            Button("Draft guide") { model.openLessonDraft(projectID: project, sources: rows, guide: true) }
                .desktopAction(.primary).disabled(support.count < 2 || model.busy || model.readOnly || model.pending != nil)
            Button("Stop using selected lessons…") { stop(rows) }.desktopAction(.destructive).disabled(model.busy)
        }
    }

    private func sourceCard(_ item: J) -> some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            sourceDetails(item)
            Divider()
            HStack {
                Button("View finding") { history?(item, false) }.desktopAction(.secondary)
                Button("Add correction") { history?(item, true) }.desktopAction(.secondary)
                Button("Stop using…") { stop([item]) }.desktopAction(.destructive).disabled(model.busy)
            }
            if item["availability"] == "awaiting_proof" {
                Button("Check source file…") {
                    model.submitMemory(projectID: project, revision: revision,
                        change: ["action": "verify", "target": item.lessonIdentity],
                        confirm: "Check source file",
                        detail: "Check the accepted file and save proof if it matches.\n\n" + targetDescription(item))
                }.desktopAction(.primary).disabled(model.busy)
            }
            if item["availability"] == "available" {
                HStack {
                    let chosen = selected.contains(item.lessonIdentity)
                    Button(chosen ? "Remove from selection" : "Select for comparison") {
                        if chosen {
                            selected.removeAll { $0 == item.lessonIdentity }
                            if selected.isEmpty && scope == .compare { browse(.list) }
                        } else { selected.append(item.lessonIdentity) }
                    }.desktopAction(.secondary).disabled(!chosen && selected.count >= 16)
                        .accessibilityAddTraits(chosen ? .isSelected : [])
                    Button("Draft project note") {
                        model.openLessonDraft(projectID: project, sources: [item], guide: false)
                    }.desktopAction(.primary).disabled(model.busy || model.readOnly || model.pending != nil)
                        .accessibilityLabel("Draft project note from " + taskName(item["task_id"].text))
                }
                Text("Review the linked source in a new draft. Nothing is approved or attached automatically.")
                    .font(.callout).foregroundColor(studio.muted)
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
                    .help("Choose a task in Check sharing with to see if a reply included this lesson.")
            }.desktopAction(.navigation)
        }.taskPanel()
    }

    @ViewBuilder private func sourceDetails(_ item: J) -> some View {
        let task = item["task_id"].text
        Text(verbatim: item["observation"].text).font(.headline).textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
        Label { Text(verbatim: item["path"].text).textSelection(.enabled) } icon: { Image(systemName: "doc") }
        Text(verbatim: "Source task · " + taskName(task)).font(.callout).textSelection(.enabled)
        DeliveryStatus(model: model, task: model.state.row("tasks", task),
                       attemptID: item["attempt_id"].text, snapshotID: item["snapshot_id"].text)
        Text("\(desktopWords(item["role"].text).capitalized) · \(WorkspaceTicket.providerName(item["provider"].text)) · Accepted \(item["accepted_at"].localTime)")
            .font(.caption).foregroundColor(studio.muted)
        Text(verbatim: "Check · " + (item["check_name"].present ? item["check_name"].text : item["check_id"].text))
        if item["availability"] == "available" {
            StudioBadge("Verified source", .success)
        }
        Text(availability(item)).font(.callout).foregroundColor(studio.muted)
        if item["exposure"].present {
            Text(exposure(item)).font(.callout).bold()
        }
        StudioDisclosure("Evidence details") {
            VStack(alignment: .leading) {
                Text("Ledger entry \(item.lessonEntry)")
                Text("Source attempt \(item["attempt_id"].text)")
                Text("Check \(item["check_id"].text)")
                Text("Run \(item["run_id"].text)")
                Text("Snapshot \(item["snapshot_id"].text)")
            }.font(.caption).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
        }
        Button("Open source task") { model.openLessonTask(projectID: project, taskID: task) }
            .desktopAction(.navigation).accessibilityLabel("Open source task \(taskName(task))")
    }

    private func availability(_ item: J) -> String {
        switch item["availability"].text {
        case "available": return "Reuse depends on the task’s files and memory settings."
        case "awaiting_delivery": return "This lesson needs verified integration. Check the source task’s merge in Changes, then refresh."
        case "awaiting_proof": return "File not verified. Choose Check source file before comparing or drafting."
        default: return "Verification unavailable. Refresh lessons to check again."
        }
    }

    private func exposure(_ item: J) -> String {
        switch item["exposure"].text {
        case "none": return "No record of a matching hint"
        case "confirmed": return "A matching hint was sent to this task. This finding doesn’t count as independent evidence."
        default: return "A matching hint may have been sent. This finding doesn’t count as independent evidence."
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
