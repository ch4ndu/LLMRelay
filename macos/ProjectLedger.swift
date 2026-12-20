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
            Text("Choose a project to see its ledger.").foregroundColor(.secondary)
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
    @State private var note = ""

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
        [selection, .int(Int64(reload)), .int(older.last ?? 0), model.state["revision"]]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if taskID == nil {
                HStack {
                    Text("Project ledger").font(.largeTitle.bold())
                    Spacer()
                    Button("Open board") { open(.board) }
                }
                Text("Shared findings in \(model.project["display_name"].text). Recheck earlier findings before using them. Only approved instructions direct new work.")
                    .foregroundColor(.secondary)
            } else {
                taskContext
            }
            filters
            if !correcting.isNull { correctionEditor }
            if let failure {
                HStack {
                    Text(failure).foregroundColor(.orange)
                    Button("Try again") { reload += 1 }
                }
            } else if entries.isEmpty {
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
        .frame(maxWidth: .infinity, alignment: .leading)
        .protectEdits(model, name: "ledger correction", when: !note.isEmpty)
        .onChange(of: selection) { _ in older.removeAll(); entries = []; page = .null }
        .task(id: readKey) { await refresh() }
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
            entries = response["entries"].items
        } catch is CancellationError {
        } catch {
            guard requested == readKey else { return }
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
            Button("Back to results") { focusedID = nil }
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
                        Button("Use in new task") { cite(item) }.disabled(model.newTicketBlock != nil)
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
            Text("Shared with this project’s agents. Leave out passwords and tokens. \(note.utf8.count)/1,024 bytes.")
                .font(.caption).foregroundColor(.secondary)
            HStack {
                Button("Cancel") { note = ""; correcting = .null }
                Button("Save correction…") {
                    let body: J = ["kind":"ledger_correction", "operation_id":.string(UUID().uuidString),
                                   "project_id":.string(project),"entry_id":correcting["id"],"text":.string(note)]
                    model.submit("/api/ledger/correction", body: body, confirm: "Add correction",
                        detail: "Keep the original finding and link this correction to it.\n\n" + note) { _ in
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
