import Foundation
import SwiftUI

enum AutomationSection: String, CaseIterable {
    case notes = "Project notes"
    case task = "Task notes"
    case templates = "Templates"
    case schedules = "Schedules"
}

@MainActor
struct AutomationView: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel

    var body: some View {
        if model.project.isNull {
            let section = model.requestedAutomationSection ?? model.ticketFilters.automation
            VStack(alignment: .leading, spacing: studio.gap) {
                Text(section.rawValue).font(studio.title).accessibilityAddTraits(.isHeader)
                if model.state["projects"].items.isEmpty {
                    Text("Add a project to use this section.")
                    Button("Add project…") { model.addProject() }.disabled(model.pending != nil)
                } else {
                    Label("Choose a project above to see its \(section.rawValue.lowercased()).", systemImage: "folder")
                }
            }.padding(studio.inset).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        } else {
            AutomationWorkspace(scope: AutomationScope(model))
                .id([model.identity?.instanceKey ?? "", model.identity?.incarnation ?? "", model.projectID])
        }
    }
}

@MainActor
private struct AutomationScope {
    let model: DesktopModel
    let page: DesktopPage
    let identity: DesktopIdentity?
    let lessonGeneration: UUID
    let state, project, task: J

    init(_ model: DesktopModel) {
        self.model = model
        page = model.page
        identity = model.identity
        lessonGeneration = model.lessonGeneration
        state = model.state
        project = model.project
        task = model.task
    }

    var current: Bool {
        (page == .automation || page == .ledger) && model.page == page &&
            model.identity == identity && model.projectID == project.id
            && model.lessonGeneration == lessonGeneration
            && model.taskID == task.id && model.state["revision"] == state["revision"]
            && model.project == project && model.task == task
    }

    var tripConfig: J { project["trip"]["active_config_revision_id"] }
    var checkedTeam: [String: TicketRole]? {
        let settings = project["settings"]
        guard execution.tripReady, tripConfig.identifier, settings["trip_config_revision_id"] == tripConfig else { return nil }
        return TeamPreset.choices(settings["roles"])
    }
    var ready: Bool { checkedTeam != nil }

    func rows(_ key: String) -> [J] {
        state[key].items.filter { $0["project_id"] == project["id"] }
    }

    func submit(_ body: J, _ title: String, _ detail: String, path: String = "/api/command",
                success: ((J) -> Void)? = nil) {
        guard current else { model.showError(DesktopError.stale.localizedDescription); return }
        if path == "/api/knowledge/command" && !fitsKnowledgeRequest(body) {
            model.showError("This note and its sources exceed 32 KiB. Shorten the note or remove a source.")
            return
        }
        let heading = "\(project["display_name"].text) · \(project["repository_path"].text)"
        model.submit(path, body: body, confirm: title, detail: "\(heading)\n\n\(detail)", onSuccess: success)
    }

    func knowledge(_ read: J) async throws -> J {
        guard current else { throw DesktopError.stale }
        return try await model.read("/api/knowledge/read", body: ["project_id": project["id"], "read": read])
    }

    func mutateNote(_ mutation: J, _ title: String, _ detail: String, success: @escaping (J) -> Void) {
        let request: J = ["operation_id": .string(UUID().uuidString), "project_id": project["id"], "mutation": mutation]
        submit(["kind": "mutate", "request": request], title, detail, path: "/api/knowledge/command", success: success)
    }
}

@MainActor
private struct AutomationWorkspace: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    @State private var section = AutomationSection.notes
    @State private var note: ProjectNoteEdit?
    @State private var taskEdit: TaskNoteEdit?
    @State private var editing: J?
    @State private var destination: AutomationSection?
    @State private var scheduleRecipe = ""

    private var tab: Binding<AutomationSection> {
        Binding(get: { section }, set: { next in
            if next != section { leaveEditor(for: next) }
        })
    }

    private func leaveEditor(for next: AutomationSection) {
        // The shared discard prompt covers every tracked edit. Closing a record
        // inside Automation must leave the project note and task notes open.
        if editing != nil && (note?.dirty == true || taskEdit != nil) {
            destination = next
            return
        }
        guard editing == nil || scope.model.canDiscardEdits() else { return }
        if next != .notes, let request = scope.model.lessonDraft {
            scope.model.cancelLessonDraft(request)
        }
        editing = nil
        section = next
    }

    private func discardRecord() { leaveEditor(for: section) }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Picker("Automation section", selection: tab) {
                ForEach(AutomationSection.allCases, id: \.self) {
                    Text($0.rawValue).tag($0)
                }
            }.pickerStyle(.segmented).labelsHidden().accessibilityLabel("Automation section")
                .padding(.horizontal, studio.inset).padding(.top, studio.gap)
            if scope.model.pending != nil {
                Label("Choose “Check request status” and review the result before sending another change.", systemImage: "clock")
                    .foregroundColor(studio.colors.warning).padding(.horizontal, studio.inset)
            }
            if section != .notes, note?.dirty == true {
                StudioBadge("Unsaved edits in Project notes", .pending).padding(.horizontal, studio.inset)
            }
            if section != .task, taskEdit != nil {
                StudioBadge("Unsaved edits in Task notes", .pending).padding(.horizontal, studio.inset)
            }
            if editing == nil, let draft = scope.model.recipeSetupReturn[scope.project.id] {
                HStack {
                    Text("Your unsaved template stays here until you quit Argus Prime.")
                    Button("Resume template") {
                        section = .templates
                        editing = draft.base
                    }.desktopAction(.primary)
                }.padding(.horizontal, studio.inset)
            }
            switch section {
            case .notes: ProjectNotes(scope: scope, draft: $note)
            case .task:
                AutomationScroll {
                    if scope.task.isNull || scope.task["project_id"] != scope.project["id"] {
                        Label("Choose a task", systemImage: "checklist").font(.headline)
                        Text("Use the Task menu above to review saved notes or attach an approved version to a draft or rework.")
                    } else {
                        TaskNotes(scope: scope, edit: $taskEdit).id([scope.task.id, scope.task["version"].digits,
                                                   scope.task["knowledge"]["preparation"]["version"].digits])
                    }
                }.padding(.horizontal, studio.inset).padding(.bottom, studio.gap)
            case .templates:
                Recipes(scope: scope, editing: $editing, discard: discardRecord) { recipe in
                    guard scope.current, scope.canCreate(recipe), editing == nil else { return }
                    scheduleRecipe = recipe.revisionID
                    section = .schedules
                    editing = .null
                }
            case .schedules:
                DraftSchedules(scope: scope, editing: $editing, discard: discardRecord, selection: $scheduleRecipe) { create in
                    guard scope.current, editing == nil else { return }
                    section = .templates
                    if create { editing = .null }
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .groupBoxStyle(AutomationCardStyle())
        .onAppear {
            section = scope.model.ticketFilters.automation
            showRequestedSection()
            showLessonDraft()
        }
        .onChange(of: scope.model.requestedAutomationSection) { _ in showRequestedSection() }
        .onChange(of: section) { if scope.current { scope.model.ticketFilters.automation = $0 } }
        .onChange(of: scope.model.lessonDraft?.id) { _ in showLessonDraft() }
        .onChange(of: scope.task.id) { _ in taskEdit = nil }
        .protectEdits(scope.model, name: "project note", when: note?.dirty == true)
        .protectEdits(scope.model, name: "task notes", when: taskEdit != nil)
        .alert("Discard edits in \(section.rawValue)?", isPresented: Binding(
            get: { destination != nil }, set: { if !$0 { destination = nil } }
        ), presenting: destination) { next in
            Button("Keep editing", role: .cancel) {}
            Button("Discard edits", role: .destructive) {
                guard scope.current, !scope.model.busy, !scope.model.readOnly else { return }
                editing = nil
                section = next
            }
        } message: { _ in
            Text("Only this editor will close. Your unsaved edits in Project notes and Task notes will stay open.")
        }
    }

    private func showRequestedSection() {
        guard scope.current, let next = scope.model.requestedAutomationSection else { return }
        scope.model.requestedAutomationSection = nil
        if section != next { leaveEditor(for: next) }
    }

    private func showLessonDraft() {
        guard let request = scope.model.lessonDraft, request.projectID == scope.project.id else { return }
        guard note == nil, editing == nil else {
            scope.model.cancelLessonDraft(request)
            scope.model.showError("Save or discard your edits, then select the lessons again.")
            return
        }
        section = .notes
    }
}

private struct AutomationCardStyle: GroupBoxStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.content.studioCard()
    }
}

private struct AutomationScroll<Content: View>: View {
    @Environment(\.studio) private var studio
    var separateCards = false
    @ViewBuilder let content: () -> Content

    var body: some View {
        ScrollView {
            let stack = VStack(alignment: .leading, spacing: studio.gap, content: content)
                .frame(maxWidth: .infinity, alignment: .leading)
            Group {
                if separateCards { stack } else { stack.studioCard() }
            }.padding(1).padding(.trailing, studio.gap)
        }
    }
}

private extension J {
    var digits: String { number.map { String($0) } ?? "—" }
    var words: String { desktopWords(text) }
    var stringList: String { items.map(\.text).joined(separator: ", ") }
    var list: Bool { if case .array = self { return true }; return false }
    var stringValue: Bool { if case .string = self { return true }; return false }
    var identifier: Bool { text.fits(128) }
    var digest: Bool { text.utf8.count == 64 && text.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) } }
    var freshness: Bool { ["verified", "needs_revalidation", "source_unavailable", "user_assertion"].contains(text) }
    var warns: Bool { self == "source_unavailable" || self == "needs_revalidation" }
}

private extension String {
    var trimmed: String { trimmingCharacters(in: .whitespacesAndNewlines) }
    var isGuideCategory: Bool { trimmed.utf8.allSatisfy { $0 < 128 } && trimmed.lowercased() == "guide" }
    func fits(_ bytes: Int) -> Bool { !trimmed.isEmpty && !contains("\0") && utf8.count <= bytes }
}

private func fitsKnowledgeRequest(_ request: J) -> Bool {
    let encoder = JSONEncoder()
    encoder.outputFormatting = .withoutEscapingSlashes
    guard let data = try? encoder.encode(request) else { return false }
    return data.count <= 32 * 1024
}

private func noteText(_ value: String) -> some View {
    Text(verbatim: value).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
        .frame(maxWidth: .infinity, alignment: .leading)
}

private func noteEditor(_ label: String, _ value: Binding<String>) -> some View {
    VStack(alignment: .leading, spacing: 4) {
        Text(label)
        TextEditor(text: value).font(.body).frame(minHeight: 88).accessibilityLabel(label)
            .overlay(RoundedRectangle(cornerRadius: 4).stroke(Color.secondary.opacity(0.35)).allowsHitTesting(false))
    }
}

@MainActor
private struct AutomationRead<Content: View>: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    let key: J
    let load: @MainActor () async throws -> J
    @ViewBuilder let content: (J) -> Content
    @State private var completed: J = .null
    @State private var result: J = .null
    @State private var failure = ""
    @State private var retry = 0

    var body: some View {
        let request: J = [scope.state["revision"], scope.project["id"], scope.task["id"],
                          .string(scope.lessonGeneration.uuidString), key, .int(Int64(retry))]
        VStack(alignment: .leading, spacing: 8) {
            if completed != request {
                ProgressView("Loading…").controlSize(.small)
            } else if !failure.isEmpty {
                VStack(alignment: .leading) {
                    Label(failure, systemImage: "exclamationmark.triangle").foregroundColor(studio.colors.bad)
                    Button("Reload") { retry += 1 }.desktopAction(.secondary)
                }
            } else {
                content(result)
            }
        }
        .task(id: request) {
            do {
                let response = try await load()
                guard !Task.isCancelled, scope.current else { return }
                result = response
                failure = ""
            } catch {
                guard !Task.isCancelled, scope.current else { return }
                result = .null
                failure = (error as? DesktopError ?? .stale).localizedDescription
            }
            completed = request
        }
    }
}

private func validEntry(_ entry: J, project: J) -> Bool {
    entry["id"].identifier && entry["project_id"] == project["id"] && (entry["version"].number ?? 0) > 0
        && ["latest_draft_id", "approved_revision_id", "archived_at"].allSatisfy {
            entry.fields[$0] != nil && (entry[$0].isNull || entry[$0].identifier)
        }
}

@MainActor
private struct NoteSearch: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    let approvedOnly: Bool
    var selectedEntry: J = .null
    var resetReview: (() -> Void)? = nil
    let open: (J, J) -> Void
    @State private var query = ""
    @State private var drafts = true
    @State private var archived = false
    @State private var guidesOnly = false
    @State private var cursors: [J] = []
    @State private var searchText = ""
    @State private var refresh = 0

    private var filter: J {
        ["query": .string(searchText), "include_drafts": .bool(!approvedOnly && drafts),
         "include_archived": .bool(!approvedOnly && archived), "guides_only": .bool(guidesOnly),
         "after_entry_id": cursors.last ?? .null, "limit": 50]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(approvedOnly ? "Find approved notes" : "Search project notes", systemImage: "magnifyingglass")
                .font(.headline)
            HStack {
                TextField("Title, text or tags", text: $query).desktopFind()
                    .onSubmit { if query.utf8.count <= 512 { search() } }
                Button("Search", action: search).desktopAction(.secondary).disabled(query.utf8.count > 512)
            }
            HStack {
                if approvedOnly {
                    Toggle("Guides only", isOn: $guidesOnly).onChange(of: guidesOnly) { _ in search() }
                } else {
                    Toggle("Drafts", isOn: $drafts).onChange(of: drafts) { _ in cursors = [] }
                    Toggle("Archived", isOn: $archived).onChange(of: archived) { _ in cursors = [] }
                }
            }
            if query.utf8.count > 512 {
                Text("Limit the search to 512 bytes.")
            } else if query == searchText {
                AutomationRead(scope: scope, key: [filter, .int(Int64(refresh))], load: page) { hits in
                    if hits.items.isEmpty {
                        if guidesOnly {
                            Text("No matching guides. Try another search or turn off Guides only.")
                        } else if !searchText.isEmpty || !cursors.isEmpty {
                            Text("No matches here. Clear the search and choose Search to start again.")
                        } else if approvedOnly {
                            Text("No approved notes yet. Open Project notes to save a draft, review its sources and approve a version.")
                        } else {
                            Text("No notes in this view. Choose New note or change the Drafts and Archived filters.")
                        }
                    }
                    ForEach(hits.items, id: \.idForSearch) { hit in
                        result(hit, first: hit.idForSearch == hits.items.first?.idForSearch)
                    }
                    HStack {
                        if !cursors.isEmpty { Button("Previous notes") { cursors = Array(cursors.dropLast()) } }
                        if hits.items.count == 50, let last = hits.items.last {
                            Button("Next notes") { cursors.append(last["entry"]["id"]) }
                        }
                    }.desktopAction(.navigation)
                }
            }
        }
        .onChange(of: query) { _ in resetReview?() }
        .onChange(of: filter) { _ in resetReview?() }
    }

    @ViewBuilder private func result(_ hit: J, first: Bool) -> some View {
        let entry = hit["entry"]
        let draft = hit["revision_id"] == entry["latest_draft_id"]
        let version = draft ? "Draft" : "Approved"
        let status = entry["archived_at"].isNull ? version : "Archived · " + version
        let review = {
            guard scope.current else { return }
            open(entry, hit["revision_id"])
        }
        if approvedOnly {
            HStack {
                Text(verbatim: hit["title"].text).font(.headline)
                Spacer()
                StudioBadge(status, draft ? .pending : .success)
                Button("Review", action: review).desktopAction(.navigation)
                    .accessibilityLabel("Review \(hit["title"].text)")
            }
        } else {
            LibraryRow(title: hit["title"].text, subtitle: status, selected: entry["id"] == selectedEntry, action: review)
                .accessibilityLabel("Review \(hit["title"].text), \(status)")
                .onAppear { if first && selectedEntry.isNull { review() } }
        }
    }

    private func search() {
        cursors = []
        searchText = query
        refresh += 1
    }

    private func page() async throws -> J {
        let result = try await scope.knowledge(["kind": "search", "search": filter])
        var seen = Set<String>()
        guard result.list, result.items.count <= 50, result.items.allSatisfy({ hit in
            let entry = hit["entry"]
            let expected = filter["include_drafts"].flag && !entry["latest_draft_id"].isNull
                ? entry["latest_draft_id"] : entry["approved_revision_id"]
            return validEntry(entry, project: scope.project) && seen.insert(entry.id).inserted
                && (filter["include_archived"].flag || entry["archived_at"].isNull)
                && expected.identifier && hit["revision_id"] == expected && hit["title"].stringValue
        }) else { throw DesktopError.invalid }
        return result
    }
}

private extension J {
    var idForSearch: String { self["entry"].id }
    var sourceName: String {
        switch self["kind"].text {
        case "lesson": return "Project lesson"
        case "user_assertion": return "Your statement"
        case "repository": return "Committed file · \(self["path"].text)"
        case "historical": return self["source"]["kind"] == "task" ? "Task" : self["source"]["kind"].words.capitalized
        case "finding": return "Finding · \(self["field"].words)"
        default: return "Unsupported source"
        }
    }

    var selectorLabel: String {
        let source = self["source"], parent = self["parent"]
        switch self["kind"].text {
        case "lesson": return "Lesson \(self["entry_id"].text)\nFingerprint \(self["fingerprint"].text)"
        case "user_assertion": return "Your statement"
        case "repository": return "Committed file \(self["path"].text) · \(self["commit"].text)"
        case "historical":
            let label = source["kind"] == "task" ? "Task" : source["kind"].words.capitalized
            return "\(label) \(source.id) · task \(source["task_id"].text)"
                + (source["attempt_id"].isNull ? "" : " · run \(source["attempt_id"].text)")
        case "finding":
            let identity = parent["kind"] == "explorer" ? "Explorer \(parent["decision_id"].text)"
                : "Review \(parent["delivery_id"].text) · report \(parent["role_result_id"].text)"
            let index = self["index"].number.map { " [\($0)]" } ?? ""
            return "\(identity) · \(self["field"].text)\(index) · run \(parent["attempt_id"].text)\n\(self["content_hash"].text)"
        default: return "Unsupported source"
        }
    }
}

private func provenance(_ source: J) -> some View {
    let repository = source["repository_scope"]
    return VStack(alignment: .leading, spacing: 4) {
        noteText(source["selector"].sourceName)
        StudioDisclosure("Source details") {
            noteText(source["selector"].selectorLabel)
            noteText("Identity \(source["identity_hash"].text)\nContent \(source["content_hash"].text)").font(.caption.monospaced())
            if !repository.isNull {
                noteText("\(repository["repository_path"].text) · \(repository["repository_identity"].text) · \(repository["registered_revision"].text)")
            }
        }
    }
}

@MainActor
struct MemoryNotes: View {
    @ObservedObject var model: DesktopModel
    @State private var draft: ProjectNoteEdit?

    var body: some View {
        ProjectNotes(scope: AutomationScope(model), draft: $draft)
            .groupBoxStyle(AutomationCardStyle())
            .protectEdits(model, name: "project note", when: draft?.dirty == true)
    }
}

@MainActor
private struct ProjectNotes: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    @Binding var draft: ProjectNoteEdit?
    @State private var entry: J = .null
    @State private var revision: J = .null
    @State private var refresh = 0
    @State private var review: LessonReview?
    @State private var failedRequest: UUID?
    @State private var retry = 0

    var body: some View {
        LibrarySplit {
            Button {
                guard scope.current, draft == nil, scope.model.lessonDraft == nil else { return }
                draft = ProjectNoteEdit(["project": scope.project])
            } label: {
                Label("New note", systemImage: "plus")
            }.desktopAction(entry.isNull ? .primary : .secondary).disabled(draft != nil || scope.model.lessonDraft != nil)
            NoteSearch(scope: scope, approvedOnly: false, selectedEntry: draft?.entry["id"] ?? entry,
                       resetReview: closeReview) { item, id in
                guard draft == nil, scope.model.lessonDraft == nil else { return }
                open(item, id)
            }.disabled(draft != nil || scope.model.lessonDraft != nil)
        } detail: {
            detail
        }
        .onChange(of: scope.lessonGeneration) { _ in closeReview() }
    }

    private func closeReview() {
        entry = .null
        revision = .null
    }

    @ViewBuilder private var detail: some View {
        if let opened = draft {
            // SwiftUI may still read a text binding as the saved editor leaves the screen.
            let fields = Binding(get: { draft ?? opened }, set: { updated in
                if draft?.id == opened.id { draft = updated }
            })
            NoteDraft(scope: scope, draft: fields, review: $review, cancel: {
                guard let original = draft, original.id == opened.id else { return }
                review = nil
                draft = nil
                open(original.entry, original.revisionID)
            }) { saved, submitted in
                guard var current = draft, current.id == opened.id else { return }
                guard validEntry(saved, project: scope.project), saved["latest_draft_id"].identifier,
                      saved["archived_at"] == J.null, saved["approved_revision_id"] == opened.entry["approved_revision_id"],
                      saved["latest_draft_id"] != saved["approved_revision_id"] else {
                    scope.model.showError("We couldn’t confirm whether the note was saved. Refresh your notes before trying again.")
                    return
                }
                if current.fields != submitted {
                    current.entry = saved
                    current.revisionID = saved["latest_draft_id"]
                    current.original = submitted
                    draft = current
                    return
                }
                review = nil
                draft = nil
                open(saved, saved["latest_draft_id"])
            }
            .id(opened.id)
        } else if let request = scope.model.lessonDraft, request.projectID == scope.project.id {
            VStack(alignment: .leading, spacing: 10) {
                if failedRequest == request.id {
                    Text("Couldn’t verify all selected lessons. Retry or return to Lessons to review the selection.")
                    Button("Retry") { failedRequest = nil; retry += 1 }
                } else {
                    ProgressView("Checking lesson sources…")
                }
                Button("Cancel") { scope.model.cancelLessonDraft(request) }.keyboardShortcut(.cancelAction)
            }
            .task(id: J.array([.string(request.id.uuidString), scope.state["revision"], .int(Int64(retry))])) {
                guard scope.current, draft == nil, failedRequest != request.id else { return }
                do {
                    let rows = try await scope.model.consumeLessonDraft(request)
                    guard !Task.isCancelled, draft == nil, scope.model.lessonDraft == nil else { return }
                    guard scope.current else {
                        scope.model.showError("The workspace changed. Select the lessons again.")
                        return
                    }
                    var edit = ProjectNoteEdit(["project": scope.project])
                    edit.fields.selectors = rows.map {
                        ["kind": "lesson", "entry_id": $0["entry_id"], "fingerprint": $0["fingerprint"]]
                    }
                    if request.guide {
                        edit.fields.category = "guide"
                        edit.fields.tags = "guide"
                        edit.fields.statement = ProjectNoteEdit.template
                    }
                    review = LessonReview(scope: scope, rows: rows)
                    draft = edit
                } catch {
                    guard !Task.isCancelled, scope.current, scope.model.lessonDraft == request else { return }
                    failedRequest = request.id
                }
            }
        } else {
            AutomationScroll(separateCards: true) {
                if revision.identifier {
                    Button("Back to notes", action: closeReview).desktopAction(.navigation)
                    NoteDetail(scope: scope, entryID: entry, revisionID: revision, refresh: refresh,
                               mode: .manage(open: open, edit: { detail in
                                   guard scope.current, draft == nil, scope.model.lessonDraft == nil,
                                         detail["project"] == scope.project, detail["entry"]["id"] == entry,
                                         detail["revision"]["id"] == revision, detail["entry"]["archived_at"] == J.null
                                   else { scope.model.showError(DesktopError.stale.localizedDescription); return }
                                   draft = ProjectNoteEdit(detail)
                               }))
                } else {
                    Text("Project notes").font(studio.title).accessibilityAddTraits(.isHeader)
                    Text("Choose a note, then Edit as new draft. Saving a draft leaves the approved version and existing attachments unchanged.")
                    Label("Approve a version, then attach it in Task notes. Notes grant no extra access.", systemImage: "lock")
                    Text("For suggestions, open Memory → Lessons → Repeated lessons. Draft a project note from one verified lesson or compare independent sources to draft a guide.")
                        .font(.callout)
                }
            }.id([entry.text, revision.text])
        }
    }

    private func open(_ item: J, _ id: J) {
        entry = item["id"]
        revision = id
        refresh += 1
    }
}

@MainActor
private struct NoteDetail: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    let entryID, revisionID: J
    let refresh: Int
    enum Mode {
        case manage(open: (J, J) -> Void, edit: (J) -> Void)
        case choose(allowsDecisions: Bool, select: (J) -> Void)
    }
    let mode: Mode
    @State private var reload = 0

    var body: some View {
        AutomationRead(scope: scope, key: [entryID, revisionID, .int(Int64(refresh)), .int(Int64(reload))], load: load) { detail in
            let entry = detail["entry"], revision = detail["revision"], observation = detail["observation"]
            VStack(alignment: .leading, spacing: 10) {
                Text(verbatim: revision["title"].text).font(studio.title).accessibilityAddTraits(.isHeader)
                noteText([revision["category"].text, revision["tags"].stringList, revision["author"].actorName,
                          revision["created_at"].localTime].filter { !$0.isEmpty }.joined(separator: " · "))
                Text(status(entry)).font(.headline)
                if case .manage(_, let edit) = mode, entry["archived_at"].isNull {
                    Button("Edit as new draft") { edit(detail) }.desktopAction(.primary)
                        .disabled(scope.model.busy || scope.model.pending != nil || scope.model.readOnly)
                    Text("Save a draft to review your changes. Only separate approval changes the version available for future attachments.")
                        .font(.callout)
                }
                noteText(revision["statement"].text)
                Divider()
                StudioDisclosure("Version details") {
                    noteText("Entry \(entry.id) · version \(entry["version"].digits)\nRevision \(revisionID.text)\nContent \(revision["content_hash"].text)").font(.caption)
                }
                freshness(observation)
                if revision["sources"].items.contains(where: { $0["selector"]["kind"] == "lesson" }) {
                    Button("Refresh lesson availability") { reload += 1 }
                    if revision["category"].text.isGuideCategory {
                        Text("Guide · Review the steps and supporting checks. Attaching a guide grants no permissions.")
                            .font(.callout)
                    }
                }
                sources(revision, observation: observation)
                switch mode {
                case .choose(let allowsDecisions, let select):
                    if entry["archived_at"].isNull && entry["approved_revision_id"] == revisionID {
                        NoteChoice(entry: entry, observation: observation, select: select)
                            .id([entryID.text, revisionID.text, entry["version"].digits, observation["fingerprint"].text])
                        if allowsDecisions && revision["sources"].items.contains(where: { $0["selector"]["kind"] != "user_assertion" }) {
                            Text(needsDecisionCheck(revision, observation: observation)
                                 ? "To use this note as a decision, recheck its sources first. Then select this version again."
                                 : "Recheck these sources if they changed since the last check. Then select this version again.")
                                .font(.callout)
                            Button("Recheck sources for decision…") {
                                recheck(detail, forDecision: true) { reload += 1 }
                            }.desktopAction(.secondary).disabled(scope.model.pending != nil)
                        }
                    } else {
                        Text("This version is no longer available. Choose the approved version again.")
                    }
                case .manage(let open, _):
                    if entry["archived_at"].isNull { maintenance(detail, open: open) }
                    history(entry, open: open)
                }
            }
        }
    }

    private func status(_ entry: J) -> String {
        if !entry["archived_at"].isNull { return "Archived \(entry["archived_at"].localTime)" }
        if entry["approved_revision_id"] == revisionID { return "Approved · Select this version in Task notes." }
        return entry["latest_draft_id"] == revisionID ? "Latest draft" : "Earlier version"
    }

    private func load() async throws -> J {
        guard entryID.identifier, revisionID.identifier else { throw DesktopError.stale }
        let revision = try await scope.knowledge(["kind": "revision", "entry_id": entryID, "revision_id": revisionID])
        let observation = try await scope.knowledge(["kind": "freshness", "entry_id": entryID, "revision_id": revisionID])
        let entry = try await scope.knowledge(["kind": "entry", "entry_id": entryID])
        let facts = observation["sources"], sources = revision["sources"].items
        guard validEntry(entry, project: scope.project), entry["id"] == entryID,
              revision["entry_id"] == entryID, revision["id"] == revisionID, revision["content_hash"].digest,
              revision["title"].text.fits(256), revision["statement"].text.fits(8192), revision["category"].text.fits(64),
              revision["tags"].list, revision["tags"].items.allSatisfy({ $0.text.fits(64) }),
              (1...16).contains(sources.count), sources.allSatisfy({
                  let selector = $0["selector"]
                  guard $0["identity_hash"].digest, $0["content_hash"].digest else { return false }
                  if selector["kind"] == "lesson" {
                      return selector["entry_id"].identifier && selector["fingerprint"].digest
                  }
                  return ["historical", "finding", "repository", "user_assertion"].contains(selector["kind"].text)
              }), observation["revision_id"] == revisionID, observation["state"].freshness,
              observation["checked_at"].identifier, observation["fingerprint"].digest, facts.list
        else { throw DesktopError.invalid }
        if observation.fields["sources_omitted"] != nil {
            guard facts.items.isEmpty, observation["sources_omitted"].number == Int64(sources.count) else { throw DesktopError.invalid }
        } else {
            guard facts.items.count == sources.count, zip(facts.items, sources).allSatisfy({ fact, source in
                fact["identity_hash"] == source["identity_hash"] && fact["original_content_hash"] == source["content_hash"]
                    && fact["state"].freshness && fact["reason"].stringValue
            }) else { throw DesktopError.invalid }
        }
        return ["entry": entry, "revision": revision, "observation": observation, "project": scope.project]
    }

    @ViewBuilder private func freshness(_ observation: J) -> some View {
        let state = observation["state"] == "user_assertion" ? "your statement" : observation["state"].words
        Text("Sources · \(state) · checked \(observation["checked_at"].localTime)").font(.headline)
        if !observation["restore_operation_id"].isNull {
            Text("This note was restored. Open Project notes and choose Recheck sources before selecting this version.")
        } else if observation["state"].warns {
            Text("A source changed or is unavailable. Recheck the sources or review the warning before using this version.")
        }
        if !observation["sources_omitted"].isNull {
            Text("The service omitted details for \(observation["sources_omitted"].digits) sources due to size.")
        }
        ForEach(observation["sources"].items, id: \.sourceID) { fact in
            let unavailable = fact["lesson_available"] == false
            if unavailable {
                Label {
                    noteText(fact["reason"].text)
                } icon: {
                    Image(systemName: "exclamationmark.triangle")
                }
            } else {
                switch fact["state"].text {
                case "user_assertion": Text("You supplied this information. There’s no outside source to check.")
                case "verified": Text("The source matches the saved version. Review the note for accuracy.")
                case "needs_revalidation": Text("Check this source again before using the note.")
                default: Text("This source is unavailable. Review the details before using the note.")
                }
            }
            if !unavailable || fact["observed_content_hash"].digest {
                StudioDisclosure("Source check details") {
                    if !unavailable { noteText(fact["reason"].text) }
                    if fact["observed_content_hash"].digest {
                        noteText(fact["observed_content_hash"].text).font(.caption.monospaced())
                    }
                    if fact["committed_file_v1"]["commit"].commitID {
                        noteText("Checked for decision use at commit \(fact["committed_file_v1"]["commit"].text)").font(.caption)
                    }
                }
            }
        }
    }

    private func sources(_ revision: J, observation: J) -> some View {
        let sources = revision["sources"].items
        return ForEach(sources.indices, id: \.self) { index in
            let source = sources[index]
            GroupBox {
                VStack(alignment: .leading, spacing: 6) {
                    if source["selector"]["kind"] == "lesson" {
                        Text("Source \(index + 1)").font(.headline)
                    }
                    provenance(source)
                    if observation["sources"].items.contains(where: { $0.sourceID == source.sourceID && $0["lesson_available"] == false }) {
                        Text("Lesson unavailable").foregroundColor(studio.muted)
                    } else if source["selector"]["kind"] != "user_assertion" {
                        ExactSource(scope: scope, request: ["kind": "source", "entry_id": entryID,
                            "revision_id": revisionID, "index": .int(Int64(index))], source: source)
                            .id([entryID.text, revisionID.text, source.sourceID, scope.lessonGeneration.uuidString])
                    }
                }
            }
        }
    }

    private func needsDecisionCheck(_ revision: J, observation: J) -> Bool {
        let files = revision["sources"].items.filter { $0["selector"]["kind"] == "repository" }.count
        let checked = observation["sources"].items.filter { $0["committed_file_v1"]["commit"].commitID }.count
        return observation["state"].warns || checked < files
    }

    private func reviewTarget(_ detail: J) -> String {
        let entry = detail["entry"]
        return "\(detail["revision"]["title"].text)\nEntry \(entry.id) · version \(entry["version"].digits)\nRevision \(revisionID.text)"
    }

    private func recheck(_ detail: J, forDecision: Bool, checked: @escaping () -> Void) {
        let fingerprint = detail["observation"]["fingerprint"]
        var request: J = ["kind": "revalidate", "project_id": scope.project["id"], "operation_id": .string(UUID().uuidString),
            "entry_id": entryID, "revision_id": revisionID, "expected_version": detail["entry"]["version"],
            "expected_observation": fingerprint]
        if forDecision { request["decision"] = "v1" }
        let title = forDecision ? "Recheck sources for decision" : "Recheck sources"
        let effect = "Check the original sources again. The note and approval stay the same."
            + (forDecision ? " Committed files are checked at the project’s current commit. This doesn’t attach the note." : "")
        scope.submit(request, title, "\(effect)\n\(reviewTarget(detail))\nObservation \(fingerprint.text)",
                     path: "/api/knowledge/command") { _ in checked() }
    }

    @ViewBuilder private func maintenance(_ detail: J, open: @escaping (J, J) -> Void) -> some View {
        let entry = detail["entry"], observation = detail["observation"], revision = detail["revision"]
        let target = reviewTarget(detail)
        HStack {
            Button("Recheck sources…") {
                recheck(detail, forDecision: false) { open(entry, revisionID) }
            }.desktopAction(.secondary)
            DesktopHelp("Source checks", "Checks apply to this version only. If the sources change, review the new result before selecting the note again.")
        }
        if entry["latest_draft_id"] == revisionID {
            let unavailable = observation["sources"].items.contains { $0["lesson_available"] == false }
            let previous = entry["approved_revision_id"]
            let action = previous.isNull ? "Approve this version" : "Replace approved version"
            let effect = previous.isNull
                ? "Approval lets you attach this version to tasks. Nothing is sent now."
                : "Future selections use this version. Existing attachments stay the same. Nothing is sent now."
            Text(unavailable ? "Approval requires every linked lesson. Check the sources again or edit the draft." : effect)
            Button(action + "…") {
                let mutation: J = ["kind": "approve", "entry_id": entryID, "expected_version": entry["version"],
                                   "revision_id": revisionID, "replaces_revision_id": previous]
                let replacing = previous.isNull ? "" : "\nReplaces \(previous.text)"
                let review = "\(effect)\(replacing)\n\(target)\n\(observation["state"].words)\n\n\(revision["statement"].text)\n\n"
                    + revision["sources"].items.map { $0["selector"].selectorLabel }.joined(separator: "\n")
                scope.mutateNote(mutation, action, review) { open($0, revisionID) }
            }.desktopAction(.primary).disabled(unavailable)
        }
        Divider()
        let effect = "Archiving removes every version from future selections. Existing attachments and history stay."
        Text(effect)
        Button("Archive entire note…") {
            let mutation: J = ["kind": "archive", "entry_id": entryID, "expected_version": entry["version"]]
            scope.mutateNote(mutation, "Archive entire note", "\(effect)\n\(target)") { open($0, revisionID) }
        }.desktopAction(.destructive)
    }

    @ViewBuilder private func history(_ entry: J, open: @escaping (J, J) -> Void) -> some View {
        HStack {
            if entry["latest_draft_id"].identifier && entry["latest_draft_id"] != revisionID {
                Button("Open latest draft") { open(entry, entry["latest_draft_id"]) }
            }
            if entry["approved_revision_id"].identifier && entry["approved_revision_id"] != revisionID {
                Button("Open approved version") { open(entry, entry["approved_revision_id"]) }
            }
        }
        StudioDisclosure("Version history") {
            NoteHistory(scope: scope, entry: entry) { open(entry, $0) }
        }
    }
}

private extension J {
    var sourceID: String { self["identity_hash"].text }
}

@MainActor
private struct NoteHistory: View {
    let scope: AutomationScope
    let entry: J
    let open: (J) -> Void
    @State private var after: Int64 = 0

    var body: some View {
        let request: J = ["kind": "history", "entry_id": entry["id"], "after_version": .int(after)]
        AutomationRead(scope: scope, key: request, load: {
            let result = try await scope.knowledge(request)
            guard result.list, result.items.count <= 50, result.items.allSatisfy({
                ($0["entry_version"].number ?? 0) > after && ($0["entry_version"].number ?? 0) <= (entry["version"].number ?? 0)
            }) else { throw DesktopError.invalid }
            return result
        }) { events in
            ForEach(events.items.indices, id: \.self) { index in
                let event = events.items[index]
                HStack {
                    noteText("Version \(event["entry_version"].digits) · \(event["kind"].words) · \(event["actor"].actorName) · \(event["created_at"].localTime)")
                    if event["revision_id"].identifier {
                        Button("Open version") { open(event["revision_id"]) }
                            .accessibilityLabel("Open note at version \(event["entry_version"].digits)")
                            .desktopAction(.navigation)
                    }
                }
                if event["revision_id"].identifier || event["replaced_revision_id"].identifier {
                    StudioDisclosure("Version details") {
                        noteText("Revision \(event["revision_id"].text)")
                        if event["replaced_revision_id"].identifier { noteText("Replaced \(event["replaced_revision_id"].text)") }
                    }
                }
            }
            HStack {
                if after > 0 { Button("First page") { after = 0 } }
                if events.items.count == 50, let last = events.items.last?["entry_version"].number {
                    Button("Next page") { after = last }
                }
            }
        }
    }
}

private func evidenceText(_ value: J) -> String {
    switch value {
    case .object(let fields):
        return fields.keys.sorted().map { "\(desktopWords($0).capitalized) · \(value[$0].displayField($0) ?? evidenceText(value[$0]))" }
            .joined(separator: "\n")
    case .array(let items): return items.map(evidenceText).joined(separator: "\n")
    case .bool(let flag): return flag ? "Yes" : "No"
    case .null: return "—"
    case .string(let text): return text
    case .int(let n): return String(n)
    case .double(let d): return String(d)
    }
}

@MainActor
private struct ExactSource: View {
    let scope: AutomationScope
    let request, source: J
    @State private var showing = false

    var body: some View {
        Button(showing ? "Close source" : (source["selector"]["kind"] == "lesson" ? "Review lesson" : "View original source")) { showing.toggle() }
            .accessibilityLabel("\(showing ? "Close" : "Open") \(source["selector"].sourceName)")
        if showing {
            AutomationRead(scope: scope, key: request, load: {
                let result = try await scope.knowledge(request)
                guard result["source"] == source, result["text"].stringValue,
                      desktopDigest(result["text"].text) == source["content_hash"].text else { throw DesktopError.stale }
                return result
            }) { value in
                Text("Original source checked \(value["checked_at"].localTime)")
                noteText(value["text"].text)
            }
        }
    }
}

@MainActor
private struct LessonReview {
    let generation: UUID
    let revision: J
    let rows: [J]

    init(scope: AutomationScope, rows: [J]) {
        generation = scope.lessonGeneration
        revision = scope.state["revision"]
        self.rows = rows
    }

    var support: Int {
        Set(rows.filter { $0["exposure"] == "none" }.map { $0["task_id"].text }).count
    }

    func reference(_ row: J, sourceNumber: Int) -> some View {
        let check = row["check_name"].text.isEmpty ? row["check_id"].text : row["check_name"].text
        return GroupBox {
            VStack(alignment: .leading, spacing: 4) {
                Text("Source \(sourceNumber)").font(.headline)
                noteText(row["observation"].text)
                noteText("\(row["path"].text) · \(check)")
                noteText("Task \(row["task_id"].text) · \(row["accepted_at"].localTime)").font(.caption)
                switch row["exposure"].text {
                case "none": Text("No delivery of a matching hint recorded.")
                case "confirmed": Text("This task received a matching hint. It can’t count as independent evidence for a guide.")
                default: Text("This task may have received a matching hint. It can’t count as independent evidence for a guide.")
                }
            }
        }
    }
}

// Keep only the open edit in this project’s workspace. Changing tabs may rebuild the editor.
private struct ProjectNoteEdit {
    let id = UUID()
    static let template = """
    When to use

    Prerequisites

    Steps

    Supporting checks

    When to stop
    """

    struct Fields: Equatable {
        var title, statement, category, tags: String
        var selectors: [J]
        var commit = ""
        var path = ""
    }

    let project: J
    var entry, revisionID: J
    var original: Fields
    var fields: Fields
    var dirty: Bool { fields != original }

    init(_ source: J) {
        project = source["project"]
        entry = source["entry"]
        let version = source["revision"]
        revisionID = version["id"]
        original = Fields(title: version["title"].text, statement: version["statement"].text,
                          category: version.isNull ? "note" : version["category"].text,
                          tags: version["tags"].stringList, selectors: version["sources"].items.map { $0["selector"] })
        fields = original
    }
}

@MainActor
private struct NoteDraft: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    @Binding var draft: ProjectNoteEdit
    @Binding var review: LessonReview?
    let cancel: () -> Void
    let saved: (J, ProjectNoteEdit.Fields) -> Void

    @State private var fileIssue = ""
    @State private var pendingFile: String?
    @State private var reload = 0
    @State private var failed: J = .null
    private var fields: ProjectNoteEdit.Fields { draft.fields }
    private var lessons: [J] { fields.selectors.filter { $0["kind"] == "lesson" }.map(\.lessonIdentity) }
    private var guide: Bool { !lessons.isEmpty && fields.category.isGuideCategory }
    private var reviewKey: J {
        [.string(scope.lessonGeneration.uuidString), scope.state["revision"], .array(lessons), .int(Int64(reload))]
    }
    private var currentReview: LessonReview? {
        guard let review, review.generation == scope.lessonGeneration, review.revision == scope.state["revision"],
              review.rows.map(\.lessonIdentity) == lessons else { return nil }
        return review
    }
    private var tagList: [String] { fields.tags.components(separatedBy: ",").map(\.trimmed).filter { !$0.isEmpty } }
    private var issue: String? {
        if pendingFile != nil { return "Checking the committed file…" }
        guard ["id", "repository_path", "repository_identity", "base_revision"].allSatisfy({
            draft.project[$0] == scope.project[$0]
        }) else { return "The project folder or revision changed. Copy your edits and reopen the note." }
        if !lessons.isEmpty && currentReview == nil { return "Verify the linked lessons before saving." }
        if guide && (currentReview?.support ?? 0) < 2 {
            return "A guide needs independent evidence from two tasks. Choose another category to save a regular note."
        }
        if fields.title.trimmed.isEmpty { return "Add a title." }
        if !fields.title.fits(256) { return "Use a title of up to 256 bytes without null characters." }
        if fields.statement.trimmed.isEmpty { return "Write the note." }
        if guide && fields.statement.trimmed == ProjectNoteEdit.template { return "Write the procedure before saving." }
        if !fields.statement.fits(8192) { return "Use note text of up to 8,192 bytes without null characters." }
        if !fields.category.fits(64) { return "Enter a category of up to 64 bytes without null characters." }
        if tagList.count > 16 { return "Use up to 16 tags." }
        if !tagList.allSatisfy({ $0.fits(64) }) { return "Use up to 64 bytes per tag without null characters." }
        if !fields.path.isEmpty || !fields.commit.isEmpty { return "Add the committed file or clear both file fields." }
        if fields.selectors.isEmpty { return "Choose where the note came from." }
        if fields.selectors.count > 16 { return "Use up to 16 sources." }
        if scope.model.pending != nil { return "Choose “Check request status” before saving this note." }
        return nil
    }

    var body: some View {
        AutomationScroll {
            Text(guide ? "Guide draft" : (draft.entry.isNull ? "New note" : "New draft of this note")).font(.headline)
            Text("Review the linked sources and save a draft. Approval is separate. Existing attachments keep their original version.")
            Label("Only the version you attach is shared with an agent. Leave out passwords and tokens.", systemImage: "lock")
            VStack(alignment: .leading, spacing: 8) {
                Text("Note title").fontWeight(.semibold)
                TextField("Note title", text: $draft.fields.title)
                noteEditor(guide ? "Procedure" : "Note text", $draft.fields.statement)
                    .frame(minHeight: guide ? 200 : 88)
                if guide && fields.statement.trimmed.isEmpty {
                    Button("Insert guide template") { draft.fields.statement = ProjectNoteEdit.template }
                }
                StudioDisclosure("Category and tags") {
                    Text("Category").fontWeight(.semibold)
                    TextField("Category", text: $draft.fields.category)
                    Text("Tags").fontWeight(.semibold)
                    TextField("Separate tags with commas", text: $draft.fields.tags)
                }
            }
            if !lessons.isEmpty {
                lessonReview
            } else if fields.category.isGuideCategory {
                Text("Without linked lessons this is an ordinary note. It won’t appear under Guides only.")
            }
            Divider()
            HStack {
                Label("Where did this come from?", systemImage: "link").font(.headline)
                DesktopHelp("Note limits", "Use 1–16 sources from lessons, project history, reports, findings, confirmed messages, committed files or your own statement. UTF-8 limits are 256 bytes for the title, 8,192 for the note text, 64 for the category and 64 per tag. Use up to 16 tags. The whole request must fit in 32 KiB.")
            }
            ForEach(fields.selectors.indices, id: \.self) { index in
                let selector = fields.selectors[index]
                HStack {
                    if selector["kind"] == "user_assertion" {
                        noteText(selector.sourceName)
                    } else {
                        StudioDisclosure(selector.sourceName) { noteText(selector.selectorLabel) }
                    }
                    Button("Remove source \(index + 1)") { draft.fields.selectors.remove(at: index) }
                        .accessibilityLabel("Remove source \(index + 1) · \(selector.sourceName)")
                }
            }
            if fields.selectors.count == 16 { Text("Remove a source before adding another.") }
            HStack {
                Button("I wrote it") { draft.fields.selectors.append(["kind": "user_assertion"]) }.desktopAction(.secondary)
                    .disabled(fields.selectors.count >= 16 || fields.selectors.contains { $0["kind"] == "user_assertion" })
                Button("Choose a file…", action: chooseFile).desktopAction(.secondary)
                    .disabled(fields.selectors.count >= 16 || pendingFile != nil)
                    .task(id: pendingFile) { if let pendingFile { await checkFile(pendingFile) } }
                Text("\(fields.selectors.count) of 16 sources").foregroundColor(studio.muted)
            }
            if !fileIssue.isEmpty { Text(fileIssue).foregroundColor(studio.colors.warning) }
            if fields.selectors.contains(where: { $0["kind"] != "user_assertion" }) {
                Text("Review each source before approving. File links include only committed content.")
                    .font(.callout)
            }
            repository
            DisclosureGroup("Other sources") {
                NoteSourcePicker(scope: scope, selectors: $draft.fields.selectors).id(scope.task.id)
            }
        }
        Divider()
        if let issue { Label(issue, systemImage: "info.circle").font(.callout).foregroundColor(studio.colors.warning) }
        HStack {
            Button(draft.dirty ? "Discard note edits…" : "Cancel") {
                if !draft.dirty || scope.model.canDiscardEdits() { cancel() }
            }.desktopAction(draft.dirty ? .destructive : .secondary).keyboardShortcut(.cancelAction)
            Spacer()
            if draft.dirty { StudioBadge("Unsaved note", .pending) }
            Button("Save note draft…", action: save).desktopAction(.primary).keyboardShortcut("s").disabled(issue != nil)
        }
    }

    private var lessonReview: some View {
        let key = reviewKey
        return VStack(alignment: .leading, spacing: 8) {
            Text("Lesson references").font(.headline)
            Text("Write the note in your own words. Only approved text and source references go into the attachment.")
                .font(.callout)
            if let current = currentReview {
                if guide {
                    Text("\(current.support) supporting tasks · Check that these lessons support one procedure.")
                }
                ForEach(fields.selectors.indices, id: \.self) { index in
                    let selector = fields.selectors[index]
                    if selector["kind"] == "lesson", let row = current.rows.first(where: { $0.lessonIdentity == selector.lessonIdentity }) {
                        current.reference(row, sourceNumber: index + 1)
                    }
                }
                Button("Refresh lessons") { review = nil; reload += 1 }
            } else if failed == key {
                Text("One or more lessons are unavailable or could not be checked. Your edits are still here.")
                Button("Retry lesson check") { reload += 1 }
            } else {
                ProgressView("Checking lessons…")
            }
        }
        .task(id: key) {
            guard currentReview == nil, scope.current else { return }
            review = nil
            failed = .null
            do {
                let response = try await scope.model.read("/api/ledger/lessons", body: [
                    "project_id": scope.project["id"], "view": "compare", "entries": .array(lessons)
                ])
                guard !Task.isCancelled, scope.current, key == reviewKey else { return }
                review = LessonReview(scope: scope, rows: response["items"].items)
            } catch {
                guard !Task.isCancelled, scope.current, key == reviewKey else { return }
                failed = key
            }
        }
    }

    private func chooseFile() {
        let root = URL(fileURLWithPath: scope.project["repository_path"].text, isDirectory: true).resolvingSymlinksInPath()
        let panel = NSOpenPanel()
        panel.directoryURL = root
        panel.message = "Choose a UTF-8 text file up to 64 KB at commit \(scope.project["base_revision"].text.prefix(10)). Local edits won’t be included."
        panel.resolvesAliases = false
        guard panel.runModal() == .OK, let url = panel.url else { return }
        fileIssue = ""
        let components = url.standardizedFileURL.pathComponents
        let path = components.dropFirst(root.pathComponents.count).joined(separator: "/")
        guard scope.current, draft.project["base_revision"] == scope.project["base_revision"],
              components.starts(with: root.pathComponents), url.resolvingSymlinksInPath().pathComponents == components,
              !path.isEmpty, !path.contains("\\"), path.fits(512), !components.contains(".git"),
              path.rangeOfCharacter(from: .controlCharacters) == nil, fields.selectors.count < 16 else {
            fileIssue = "Choose a file inside this project. Avoid links and hidden Git data."
            return
        }
        pendingFile = path
    }

    private func checkFile(_ path: String) async {
        let commit = scope.project["base_revision"]
        let request: J = ["kind": "note_file", "project_id": scope.project["id"], "base_revision": commit, "path": .string(path)]
        defer { if !Task.isCancelled && pendingFile == path { pendingFile = nil } }
        do {
            _ = try await scope.model.read("/api/project-inspection", body: request)
            guard !Task.isCancelled, pendingFile == path else { return }
            guard scope.current, draft.project == scope.project else {
                fileIssue = "The project changed. Check its folder and choose the file again."
                return
            }
            let source: J = ["kind": "repository", "commit": commit, "path": .string(path)]
            guard !fields.selectors.contains(source) else { fileIssue = "This source is already listed."; return }
            guard fields.selectors.count < 16 else { fileIssue = "Remove a source first."; return }
            draft.fields.selectors.append(source)
        } catch {
            guard !Task.isCancelled else { return }
            fileIssue = "Couldn’t verify this file at \(commit.text.prefix(10)). Choose a committed UTF-8 text file up to 64 KB or enter a commit and path manually."
        }
    }

    private var repository: some View {
        let commit = fields.commit, path = fields.path
        let allowed = [40, 64].contains(commit.utf8.count) && commit.allSatisfy(\.isHexDigit)
            && path.fits(512) && !path.contains("\\") && path.rangeOfCharacter(from: .controlCharacters) == nil
            && !path.components(separatedBy: "/").contains { ["", ".", "..", ".git"].contains($0) }
        let selector: J = ["kind": "repository", "commit": .string(commit), "path": .string(path)]
        return StudioDisclosure("Enter a commit and path manually") {
            Text("Full commit ID").fontWeight(.semibold)
            TextField("Full commit ID", text: $draft.fields.commit)
            Text("File path from the project folder").fontWeight(.semibold)
            TextField("Path inside the project", text: $draft.fields.path)
            if !allowed {
                Text("Use a 40- or 64-digit commit ID and a file path inside the project, up to 512 bytes.")
            } else if fields.selectors.contains(selector) {
                Text("This source is already listed.")
            }
            HStack {
                Button("Add committed file") {
                    draft.fields.selectors.append(selector)
                    draft.fields.commit = ""
                    draft.fields.path = ""
                }.disabled(!allowed || fields.selectors.count >= 16 || fields.selectors.contains(selector))
                Button("Clear file fields") { draft.fields.commit = ""; draft.fields.path = "" }
            }
        }
    }

    private func save() {
        let entry = draft.entry
        guard issue == nil, entry.isNull || (validEntry(entry, project: scope.project) && entry["archived_at"].isNull) else {
            scope.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let body: J = ["title": .string(fields.title), "statement": .string(fields.statement), "category": .string(fields.category),
                       "tags": .array(tagList.map(J.string)), "sources": .array(fields.selectors)]
        let mutation: J = ["kind": "draft", "entry_id": entry["id"], "expected_version": entry["version"], "body": body]
        let target = entry.isNull ? "New note" : "Entry \(entry.id) · version \(entry["version"].digits)\nBased on \(draft.revisionID.text)"
        let detail = "Save a draft for review. The approved version stays the same.\n\(target)\n"
            + "\(fields.title) · \(fields.category) · \(tagList.joined(separator: ", "))\n\(fields.statement)\n\n"
            + fields.selectors.map(\.selectorLabel).joined(separator: "\n")
        let submitted = fields
        scope.mutateNote(mutation, "Save note draft", detail) { saved($0, submitted) }
    }
}

@MainActor
private struct NoteSourcePicker: View {
    let scope: AutomationScope
    @Binding var selectors: [J]
    @State private var mode = ""
    @State private var query = ""
    @State private var search = ""
    @State private var cursor: J = .null

    var body: some View {
        Picker("Add from", selection: $mode) {
            Text("Choose a source").tag("")
            Text("Project history").tag("history")
            Text("Selected task’s reports and findings").tag("task")
        }.onChange(of: mode) { _ in cursor = .null }
        switch mode {
        case "history": history
        case "task": reports
        default: EmptyView()
        }
    }

    private func add(_ selector: J, label: String, excerpt: String) -> some View {
        GroupBox {
            VStack(alignment: .leading, spacing: 6) {
                noteText(label)
                noteText(excerpt)
                StudioDisclosure("Source details") { noteText(selector.selectorLabel) }
                Button("Add source") { selectors.append(selector) }.desktopAction(.secondary)
                    .accessibilityLabel("Add source from \(label)")
                    .disabled(selectors.count >= 16 || selectors.contains(selector))
                if selectors.contains(selector) { Text("Already added").font(.caption) }
            }
        }
    }

    @ViewBuilder private var history: some View {
        Text("Search project history").fontWeight(.semibold)
        HStack {
            TextField("Find historical sources", text: $query).desktopFind()
            Button("Find sources") { cursor = .null; search = query.trimmed }
                .disabled(!query.trimmed.fits(256))
        }
        if query.trimmed.utf8.count > 256 { Text("Shorten the search to 256 bytes.") }
        if search == query.trimmed && !search.isEmpty {
            AutomationRead(scope: scope, key: [.string(search), cursor], load: historicalHits) { page in
                Text("Search shows excerpts. Saving links the whole source.")
                if page["results"].items.isEmpty { Text("No matching sources.") }
                ForEach(page["results"].items.indices, id: \.self) { index in
                    let hit = page["results"].items[index]
                    let selector: J = ["kind": "historical", "source": hit["source"]]
                    add(selector, label: "\(hit["task_title"].text) · \(selector.sourceName)", excerpt: hit["snippet"].text)
                }
                paging(page)
            }
        }
    }

    private func historicalHits() async throws -> J {
        var filters = ["query": search, "project_id": scope.project.id, "exclude_archived": "false"]
        if !cursor.isNull { filters["cursor"] = cursor.text }
        let page = try await scope.model.read(desktopPath("/api/history/search", filters))
        guard page["results"].list, page["results"].items.allSatisfy({ hit in
            let source = hit["source"]
            return hit["project_id"] == scope.project["id"] && source["task_id"].identifier && source["id"].identifier
                && source.fields["attempt_id"] != nil && (source["attempt_id"].isNull || source["attempt_id"].identifier)
                && ["task", "report", "comment", "review", "explorer_decision", "result_acceptance", "rework"].contains(source["kind"].text)
        }) else { throw DesktopError.invalid }
        return page
    }

    private func paging(_ page: J) -> some View {
        HStack {
            if !cursor.isNull { Button("First page") { cursor = .null } }
            if !page["next_cursor"].text.isEmpty { Button("Next page") { cursor = page["next_cursor"] } }
        }
    }

    @ViewBuilder private var reports: some View {
        let attempt = scope.task["active_attempt"]["id"]
        if !attempt.identifier || scope.task["project_id"] != scope.project["id"] {
            Text(scope.page == .ledger
                 ? "To use a task’s reports, open Tasks → Project notes and choose a task with a recorded run before editing."
                 : "Choose a task with a recorded run.")
        } else {
            Text(verbatim: "Source task · " + scope.task["title"].text).font(.headline)
            AutomationRead(scope: scope, key: attempt, load: { try await taskReports(scope) }) { content in
                let reports = content["records"].items.filter { $0["kind"] == "report" && $0["id"].identifier }
                if content["truncated"].flag { Text("Earlier records were omitted. Use Project history to search for them.") }
                if reports.isEmpty { Text("No reports for this run.") }
                ForEach(reports, id: \.id) { report in
                    let source: J = ["task_id": scope.task["id"], "attempt_id": attempt, "kind": "report", "id": report["id"]]
                    add(["kind": "historical", "source": source], label: "\(report["role"].words) report",
                        excerpt: report["summary"].text)
                    reviewerFindings(report, attempt: attempt)
                }
            }
            ForEach(scope.state["trip_explorer"].items.filter { $0["attempt_id"] == attempt && !$0["outcome"].isNull }, id: \.id) { decision in
                let parent: J = ["kind": "explorer", "decision_id": decision["id"], "attempt_id": attempt]
                let source: J = ["task_id": scope.task["id"], "attempt_id": attempt, "kind": "explorer_decision", "id": decision["id"]]
                add(["kind": "historical", "source": source], label: "Explorer decision", excerpt: "Explorer decision details")
                finding(parent, "summary", nil, decision["outcome"]["summary"])
                let evidence = decision["outcome"]["evidence"].items
                ForEach(0..<min(256, evidence.count), id: \.self) { index in
                    finding(parent, "evidence", index, evidence[index])
                }
            }
        }
    }

    @ViewBuilder private func reviewerFindings(_ report: J, attempt: J) -> some View {
        let run = scope.task["workflow"]["run"], review = run["review"]
        if run["attempt_id"] == attempt, review["delivery_id"].identifier, report["role"] == "single_agent_reviewer",
           report["outcome"] == "review_complete", review["summary"] == report["summary"] {
            let parent: J = ["kind": "single_agent_review", "delivery_id": review["delivery_id"],
                             "role_result_id": report["id"], "attempt_id": attempt]
            let findings = review["findings"].items
            ForEach(0..<min(256, findings.count), id: \.self) { index in
                finding(parent, "findings", index, findings[index])
            }
        }
    }

    @ViewBuilder private func finding(_ parent: J, _ field: String, _ index: Int?, _ value: J) -> some View {
        if !value.isNull {
            if let text = try? findingText(value), text.utf8.count <= 65536 {
                let selector: J = ["kind": "finding", "parent": parent, "field": .string(field),
                                   "index": index.map { .int(Int64($0)) } ?? .null, "content_hash": .string(desktopDigest(text))]
                add(selector, label: selector.sourceName, excerpt: evidenceText(value))
            } else {
                Text("The complete finding is unavailable or exceeds 64 KiB. Choose a smaller source.")
            }
        }
    }
}

private func findingText(_ value: J) throws -> String {
    if value.stringValue { return value.text }
    let encoder = JSONEncoder()
    encoder.outputFormatting = .withoutEscapingSlashes
    // The host hashes structured evidence in UTF-8 key order, including nested objects.
    func encode(_ item: J) throws -> String {
        switch item {
        case .object(let fields):
            let keys = fields.keys.sorted { $0.utf8.lexicographicallyPrecedes($1.utf8) }
            let pairs = try keys.map { try encode(.string($0)) + ":" + encode(item[$0]) }
            return "{" + pairs.joined(separator: ",") + "}"
        case .array(let array): return "[" + (try array.map(encode)).joined(separator: ",") + "]"
        default: return String(decoding: try encoder.encode(item), as: UTF8.self)
        }
    }
    return try encode(value)
}

@MainActor
private func taskReports(_ scope: AutomationScope) async throws -> J {
    let content = try await scope.model.read("/api/tasks/\(desktopSegment(scope.task.id))/content")
    let attempt = scope.task["active_attempt"]
    guard content["attempt_id"] == attempt["id"], content["attempt_id"].identifier,
          content["content_revision"] == attempt["content_revision"]
    else { throw DesktopError.stale }
    return content
}

private struct NoteChoice: View {
    let entry, observation: J
    let select: (J) -> Void
    @State private var acknowledged = false

    var body: some View {
        if observation["state"].warns && observation["restore_operation_id"].isNull {
            Toggle("I reviewed the source warning for this version.", isOn: $acknowledged)
        }
        Button("Select this version") {
            select(["entry_id": entry["id"], "revision_id": observation["revision_id"],
                    "expected_entry_version": entry["version"], "observation_fingerprint": observation["fingerprint"],
                    "acknowledged_warning": .bool(acknowledged)])
        }.desktopAction(.primary).disabled(!observation["restore_operation_id"].isNull || (observation["state"].warns && !acknowledged))
    }
}

private extension J {
    var supportedPreset: Bool {
        let preset = self["preset"], definition = self["definition_id"]
        return (preset.isNull || preset == "single_agent") && self["reviewer_profile_revision_id"].isNull
            && definition != "agentpane-repository-research-v1" && definition != "agentpane-build-and-review-v1"
    }

    var validSelection: Bool {
        self["entry_id"].identifier && self["revision_id"].identifier && (self["expected_entry_version"].number ?? 0) > 0
            && self["observation_fingerprint"].digest && (self["acknowledged_warning"] == true || self["acknowledged_warning"] == false)
            && (fields["decision"] == nil || usesDecision)
    }

    var usesDecision: Bool { self["decision"] == "v1" }
    var commitID: Bool { [40, 64].contains(text.utf8.count) && text.allSatisfy(\.isHexDigit) }

    // The service rejects a null marker, so an ordinary selection must omit the field.
    func usedAsDecision(_ use: Bool) -> J {
        var values = fields
        if use { values["decision"] = "v1" } else { values.removeValue(forKey: "decision") }
        return .object(values)
    }
}

private struct TaskNoteEdit {
    let scope: J
    let saved: [J]
    let selection: [J]
}

private struct KnowledgeTarget {
    let task: J
    let continuation: J
    let result: J
    let review: J

    var preparation: J { task["knowledge"]["preparation"] }
    var draft: Bool { continuation.isNull }
    var editScope: J { [task["id"], consumer["parent_attempt_id"], continuation] }
    var allowsDecisions: Bool {
        (task["workflow"].isNull || task["workflow"]["family"] == "trip") && task["recipe_provenance"]["schedule_id"].isNull
    }
    var consumer: J {
        ["kind": "task", "task_id": task["id"], "parent_attempt_id": draft ? .null : task["active_attempt"]["id"],
         "continuation": continuation, "parent_binding_id": result]
    }

    func request(_ selection: [J]) -> J {
        ["project_id": task["project_id"], "consumer": consumer, "expected_consumer_version": task["version"],
         "user_text": task["knowledge"]["preview_user_text"], "selection": .array(selection)]
    }

    var summary: String {
        let title = "\(task["title"].text) · task \(task.id) · version \(task["version"].digits)"
        if draft { return title + (task["lifecycle"] == "ready" ? "\nThis task is already queued." : "\nThis task stays in Drafts.") }
        let parent = "\(continuation.words) · parent \(task["active_attempt"].id)\nResult \(result.text)"
        return "\(title)\n\(parent)" + (review.isNull ? "" : "\nReview \(review.text)")
            + (preparation.isNull ? "" : "\nPreparation version \(preparation["version"].digits)")
    }

    func command(request: J, fingerprint: J, proceed: Bool) -> J {
        let operation = J.string(UUID().uuidString)
        if draft {
            return ["kind": "set_task_knowledge", "operation_id": operation, "request": request, "preview_fingerprint": fingerprint]
        }
        let input: J = ["operation_id": operation, "project_id": task["project_id"], "task_id": task["id"],
            "parent_attempt_id": consumer["parent_attempt_id"], "continuation_kind": continuation,
            "expected_task_version": task["version"], "expected_preparation_version": preparation["version"],
            "parent_result_binding_id": result, "parent_review_binding_id": review,
            "selection": request["selection"], "preview_fingerprint": fingerprint,
            "action": proceed ? "save_and_continue_rework" : "save_only"]
        return ["kind": "prepare_next_run_knowledge", "request": input]
    }
}

@MainActor
private struct TaskNotes: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    @Binding var edit: TaskNoteEdit?
    @State private var reportID = ""

    private var task: J { scope.task }
    private var notes: J { task["knowledge"] }
    private var attempt: J { task["active_attempt"] }
    private var run: J { task["workflow"]["run"] }
    private var preparation: J { notes["preparation"] }
    private var retired: Bool {
        let origin = task["recipe_provenance"]
        return !task["workflow"].supportedPreset || !run.supportedPreset || !origin.supportedPreset
            || scope.rows("recipe_schedules").contains { schedule in
                (origin["schedule_id"] == schedule["id"] && schedule["mode"] != "create_draft")
                    || schedule["occurrences"].items.contains { $0["task_id"] == task["id"] && !$0["authorization_id"].isNull }
            }
    }

    private var target: KnowledgeTarget? {
        if attempt.isNull {
            guard preparation.isNull, task["lifecycle"] == "backlog" || task["lifecycle"] == "ready" else { return nil }
            return KnowledgeTarget(task: task, continuation: .null, result: .null, review: .null)
        }
        guard attempt["id"].identifier else { return nil }
        let single = task["workflow"]["family"] == "single_agent"
        if !preparation.isNull {
            let kind = preparation["continuation_kind"], review = preparation["parent_review_binding_id"]
            guard preparation["parent_attempt_id"] == attempt["id"], preparation["parent_result_binding_id"].identifier,
                  preparation["expected_task_version"] == task["version"], (preparation["version"].number ?? 0) > 0,
                  (kind == "single_agent_rework" && single && review.isNull)
                    || (kind == "trip_rework" && !single && review.isNull)
                    || (kind == "terminal_replan" && !single && review.identifier) else { return nil }
            return KnowledgeTarget(task: task, continuation: kind, result: preparation["parent_result_binding_id"], review: review)
        }
        if single {
            guard run["attempt_id"] == attempt["id"], run["available_actions"].items.contains("request_rework"),
                  run["result"]["id"].identifier else { return nil }
            return KnowledgeTarget(task: task, continuation: "single_agent_rework", result: run["result"]["id"], review: .null)
        }
        guard task["lifecycle"] == "awaiting_review", attempt["accepted_snapshot_id"].identifier else { return nil }
        return KnowledgeTarget(task: task, continuation: "trip_rework", result: attempt["accepted_snapshot_id"], review: .null)
    }

    private var terminalReview: J? {
        guard preparation.isNull, run.isNull, attempt["phase"] == "needs_input", attempt["candidate_hash"].isNull,
              let review = task["reviews"].items.last, review["id"].identifier, review["delivery_state"] == "finished",
              ["code", "final"].contains(review["kind"].text),
              ["request_changes", "needs_rework"].contains(review["verdict"].text) else { return nil }
        return review
    }

    private var editScope: J? {
        guard !retired, !task.mainCheckout || attempt.isNull, !task["archived"].flag, notes["preview_user_text"].digest else { return nil }
        if let target { return target.editScope }
        guard terminalReview != nil else { return nil }
        return KnowledgeTarget(task: task, continuation: "terminal_replan", result: .null, review: .null).editScope
    }

    private var stranded: TaskNoteEdit? {
        guard let edit, edit.scope != editScope else { return nil }
        return edit
    }

    @ViewBuilder private func hold(_ reason: J) -> some View {
        if !reason.isNull {
            Label { noteText(reason.text) } icon: { Image(systemName: "exclamationmark.triangle") }
                .foregroundColor(studio.colors.warning)
            if editScope != nil {
                Text("Review the affected note, recheck its sources and select it again. Then preview the attachment and save it. An expired decision needs a new approved draft. You can also turn off Use as decision or remove the note, then preview and save.")
            }
        }
    }

    var body: some View {
        Text("Notes for \(task["title"].text)").font(studio.title).accessibilityAddTraits(.isHeader)
        Text(verbatim: task.prioritySummary).font(studio.secondary).foregroundColor(studio.muted)
        hold(notes["admission_hold"])
        hold(preparation["hold_reason"])
        if let stranded {
            GroupBox {
                VStack(alignment: .leading, spacing: 6) {
                    StudioBadge("Unsaved task notes", .pending)
                    Text("The task or run changed before you saved these notes. Check the saved notes below. Discard these edits before choosing notes again.")
                    ForEach(stranded.selection.indices, id: \.self) { index in
                        noteText(selectionLabel(stranded.selection[index]))
                    }
                    Button("Discard edits") { edit = nil }.desktopAction(.destructive)
                }
            }
        }
        if retired {
            Text("This older workflow or automatic run can’t take new notes. You can still review saved notes and task history.")
        } else if task.mainCheckout && !attempt.isNull {
            Text(retiredCheckoutNotice)
        } else if task["archived"].flag || !notes["preview_user_text"].digest {
            Text(task["archived"].flag ? "Archived tasks can’t take new notes. Review the saved versions below."
                 : "A note preview is unavailable. Open the task and check its current status.")
        } else if let target {
            TaskSelection(scope: scope, target: target, edit: $edit).disabled(stranded != nil)
        } else if let review = terminalReview {
            terminal(review)
        } else {
            Text("There’s no draft or rework to edit. Open the task or review its decisions.")
        }
        if let saved = notes["selection"].fields["request"] {
            StudioDisclosure("Saved task notes · \(saved["selection"].items.count) versions") {
                ForEach(saved["selection"].items.indices, id: \.self) { i in
                    noteText(selectionLabel(saved["selection"].items[i]))
                }
            }
        }
        ForEach(notes["manifests"].items, id: \.id) { manifest in
            FrozenNotes(scope: scope, summary: manifest)
        }
        HStack {
            Button("Open task") { scope.model.navigate(.tickets) }
            Button("Review decisions") { scope.model.navigate(.decisions) }
        }.desktopAction(.navigation)
    }

    private func terminal(_ review: J) -> some View {
        AutomationRead(scope: scope, key: [attempt["id"], review["id"]], load: { try await taskReports(scope) }) { content in
            let records = content["records"].items.filter {
                $0["kind"] == "report" && $0["review_kind"] == review["kind"] && $0["outcome"] == review["verdict"]
                    && $0["id"].identifier && $0["superseded_by_native_turn"].isNull
            }
            noteText("Choose the report for review \(review.id). Argus Prime will check that they match.")
            Picker("Review result", selection: $reportID) {
                Text("Choose a report").tag("")
                ForEach(records, id: \.id) { report in
                    Text(verbatim: "\(report["created_at"].localTime) · \(report.id)").tag(report.id)
                }
            }
            if let record = records.first(where: { $0.id == reportID }) {
                noteText(record["summary"].text)
                let target = KnowledgeTarget(task: task, continuation: "terminal_replan", result: record["id"], review: review["id"])
                TaskSelection(scope: scope, target: target, edit: $edit).id([review.id, reportID]).disabled(stranded != nil)
            } else if records.isEmpty {
                Text("No matching report is available. Refresh and choose Review decisions.")
            }
        }
    }
}

private func selectionLabel(_ item: J) -> String {
    let use = item.fields["decision"] == nil ? "" : (item.usesDecision ? " · used as decision" : " · unsupported decision version")
    return "Entry \(item["entry_id"].text) · version \(item["expected_entry_version"].digits) · revision \(item["revision_id"].text)"
        + (item["acknowledged_warning"].flag ? " · warning acknowledged" : "") + use
}

@MainActor
private struct TaskSelection: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    let target: KnowledgeTarget
    @Binding var edit: TaskNoteEdit?
    @State private var reviewing: J = .null
    @State private var submitted: J = .null
    @State private var generation = 0

    private var saved: [J] {
        let next = target.preparation["confirmation"]["request"]["selection"]
        return next.isNull ? scope.task["knowledge"]["selection"]["request"]["selection"].items : next.items
    }
    private var currentEdit: TaskNoteEdit? {
        guard let edit, edit.scope == target.editScope else { return nil }
        return edit
    }
    private var selection: [J] { currentEdit?.selection ?? saved }
    private var decisionsBlocked: Bool { !target.allowsDecisions && selection.contains(where: \.usesDecision) }

    private func change(_ next: [J]) {
        submitted = .null
        edit = next == saved ? nil : TaskNoteEdit(scope: target.editScope, saved: currentEdit?.saved ?? saved, selection: next)
    }

    private var previewKey: J {
        [.string(scope.lessonGeneration.uuidString), scope.state["revision"], target.request(selection),
         target.review, target.preparation["version"]]
    }

    private var canPreview: Bool {
        selection.count <= 16 && selection.allSatisfy(\.validSelection) && !decisionsBlocked
            && Set(selection.map { $0["entry_id"].text }).count == selection.count
            && fitsKnowledgeRequest(target.request(selection))
    }

    var body: some View {
        noteText(target.summary).onAppear {
            if let currentEdit, currentEdit.selection == saved { edit = nil }
        }
        if let currentEdit {
            HStack {
                StudioBadge("Unsaved task notes", .pending)
                Button("Discard edits") { submitted = .null; edit = nil }.desktopAction(.destructive)
            }
            if currentEdit.saved != saved {
                Text("The saved notes changed while you were editing. Compare them under Saved task notes before you save.")
            }
        }
        Text("Choose approved notes in order. Review and reselect any version whose source changed. Preview an empty selection to remove all notes.")
        Text("Notes and references must fit in 8 KiB. Preview the selection to see what fits.")
            .font(.callout).foregroundColor(studio.muted)
        if reviewing.isNull {
            NoteSearch(scope: scope, approvedOnly: true) { entry, revision in
                submitted = .null
                reviewing = ["entry": entry["id"], "revision": revision]
            }
        } else {
            Button("Back to approved notes") { reviewing = .null }.desktopAction(.navigation)
            NoteDetail(scope: scope, entryID: reviewing["entry"], revisionID: reviewing["revision"], refresh: 0,
                       mode: .choose(allowsDecisions: target.allowsDecisions, select: choose))
        }
        Divider()
        Text("Selected notes · \(selection.count) of 16").font(.headline)
        if selection.isEmpty {
            Text("No notes selected. Review an approved note to include it.").foregroundColor(studio.muted)
        } else if target.allowsDecisions {
            Text("Notes are ordinary references unless you turn on Use as decision. A decision is advice for the Manager, Explorer, Plan Reviewer and Implementer. It expires seven days after approval and grants no access.")
                .font(.callout)
        } else {
            Text("Only TRIP tasks created outside a schedule can use decisions. You can attach these as ordinary notes.").font(.callout)
        }
        ForEach(selection.indices, id: \.self) { index in
            let item = selection[index]
            noteText("\(index + 1). \(selectionLabel(item))")
            decisionUse(item, index: index)
            HStack {
                Button("Review version") {
                    submitted = .null
                    reviewing = ["entry": item["entry_id"], "revision": item["revision_id"]]
                }.accessibilityLabel("Review selected note \(index + 1)")
                if index > 0 {
                    Button("Move earlier") {
                        var next = selection
                        next.swapAt(index, index - 1)
                        change(next)
                    }.accessibilityLabel("Move note \(index + 1) earlier")
                }
                Button("Remove") {
                    if reviewing["entry"] == item["entry_id"] { reviewing = .null }
                    var next = selection
                    next.remove(at: index)
                    change(next)
                }
                .accessibilityLabel("Remove note \(index + 1)")
            }.desktopAction(.secondary)
        }
        if reviewing.isNull {
            HStack {
                if !selection.isEmpty {
                    Button("Clear selection") { change([]) }
                }
                Button("Preview attachment") { generation += 1; submitted = previewKey }
                    .desktopAction(.primary).disabled(!canPreview)
            }
            if decisionsBlocked {
                Text("This task can’t use decisions. Turn off Use as decision before previewing.")
            } else if !canPreview {
                Text("Remove invalid revisions or shorten the selection. Preview requests allow 32 KiB.")
            } else if submitted == previewKey {
                let sent = selection
                if sent.contains(where: \.usesDecision) {
                    Text("If the service refuses a decision, choose Review version, recheck its sources for decision use and select it again. An expired decision needs a new approved draft. If the task started from a different commit, turn off Use as decision or remove the note.")
                        .font(.callout)
                }
                TaskPreview(scope: scope, target: target, request: target.request(sent)) {
                    submitted = .null
                    if edit?.selection == sent { edit = nil }
                }.id(generation)
            } else if !submitted.isNull {
                Text("The task or workspace changed. Preview the attachment again.")
            }
        }
    }

    @ViewBuilder private func decisionUse(_ item: J, index: Int) -> some View {
        if item.fields["decision"] != nil && !item.usesDecision {
            Text("This app doesn’t support the saved decision version. Use it as an ordinary note or remove it.")
            Button("Use as ordinary note") { useAsDecision(false, item: item, index: index) }.desktopAction(.secondary)
        } else {
            Toggle("Use as decision", isOn: Binding(get: { item.usesDecision }, set: { useAsDecision($0, item: item, index: index) }))
                .disabled(!target.allowsDecisions && !item.usesDecision)
                .accessibilityLabel("Use selected note \(index + 1) as a decision")
        }
    }

    private func useAsDecision(_ use: Bool, item: J, index: Int) {
        var next = selection
        guard next.indices.contains(index), next[index] == item, !use || target.allowsDecisions else { return }
        next[index] = item.usedAsDecision(use)
        change(next)
    }

    private func choose(_ item: J) {
        guard item.validSelection, item["entry_id"] == reviewing["entry"], item["revision_id"] == reviewing["revision"]
        else { scope.model.showError(DesktopError.stale.localizedDescription); return }
        var next = selection
        if let index = next.firstIndex(where: { $0["entry_id"] == item["entry_id"] }) {
            next[index] = item
        } else if next.count < 16 {
            next.append(item)
        } else {
            scope.model.showError("Remove a note first. A task can have up to 16 selected notes.")
            return
        }
        reviewing = .null
        change(next)
    }
}

private let decisionRecipients: J = ["manager", "explorer", "plan_reviewer", "implementer"]

private func validDecision(_ item: J, project: J?) -> Bool {
    let facts = item["decision"], sources = facts["sources"].items
    guard item["selection"].usesDecision else { return facts.isNull }
    guard let project, facts["project_id"] == project, !item["freshness"].warns,
          facts["approval_event_id"].identifier, facts["author"].identifier, facts["author_hash"].digest,
          facts["approved_at"].identifier, facts["expires_at"].identifier,
          facts["recipients"] == decisionRecipients, (1...16).contains(sources.count) else { return false }
    guard sources.allSatisfy({
        ["lesson", "historical", "finding", "repository", "user_assertion"].contains($0["kind"].text)
            && $0["identity_hash"].digest && $0["content_hash"].digest
    }) else { return false }
    let commit = facts["verified_commit"], review = facts["review_binding_id"]
    let citesFile = sources.contains { $0["kind"] == "repository" }
    guard citesFile ? commit.commitID : commit.isNull, review.isNull || review.identifier else { return false }
    return KnowledgeApprovalWindow(facts) != nil
}

// Date rounds below a microsecond, so approval times keep whole nanoseconds.
struct KnowledgeApprovalInstant: Comparable {
    let seconds, nanoseconds: Int64

    init(_ date: Date) {
        let time = date.timeIntervalSince1970, whole = time.rounded(.down)
        seconds = Int64(whole)
        nanoseconds = Int64((time - whole) * 1_000_000_000)
    }

    init?(_ value: J) {
        let bytes = Array(value.text.utf8)
        func number(_ range: Range<Int>) -> Int64? {
            var result: Int64 = 0
            for byte in bytes[range] {
                guard (48...57).contains(byte) else { return nil }
                result = result * 10 + Int64(byte - 48)
            }
            return result
        }
        guard (20...35).contains(bytes.count), bytes[4] == 45, bytes[7] == 45, bytes[10] == 84, bytes[13] == 58, bytes[16] == 58,
              let year = number(0..<4), let month = number(5..<7), let day = number(8..<10),
              let hour = number(11..<13), let minute = number(14..<16), let second = number(17..<19),
              year > 0, (1...12).contains(month), hour < 24, minute < 60, second < 60 else { return nil }
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
        let monthDays: Int64 = month == 2 ? (leap ? 29 : 28) : ([4, 6, 9, 11].contains(month) ? 30 : 31)
        guard (1...monthDays).contains(day) else { return nil }

        var zone = 19
        var fraction: Int64 = 0
        if bytes[19] == 46 {
            zone = bytes[20...].firstIndex { !(48...57).contains($0) } ?? bytes.count
            guard (21...29).contains(zone), let digits = number(20..<zone) else { return nil }
            fraction = digits
            for _ in zone..<29 { fraction *= 10 }
        }
        var offset: Int64 = 0
        if bytes[zone...] != [90] {
            guard bytes.count == zone + 6, bytes[zone] == 43 || bytes[zone] == 45, bytes[zone + 3] == 58,
                  let hours = number(zone + 1..<zone + 3), let minutes = number(zone + 4..<zone + 6),
                  hours < 24, minutes < 60 else { return nil }
            offset = (hours * 60 + minutes) * (bytes[zone] == 45 ? -60 : 60)
        }

        // Counting years from March puts the leap day last.
        let marchYear = month > 2 ? year : year - 1
        let yearDay = (153 * (month > 2 ? month - 3 : month + 9) + 2) / 5 + day - 1
        let days = marchYear * 365 + marchYear / 4 - marchYear / 100 + marchYear / 400 + yearDay - 719_468
        seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset
        nanoseconds = fraction
    }

    static func < (left: Self, right: Self) -> Bool {
        (left.seconds, left.nanoseconds) < (right.seconds, right.nanoseconds)
    }
}

struct KnowledgeApprovalWindow {
    enum State { case future, current, expired }
    let approved, expires: KnowledgeApprovalInstant

    init?(_ facts: J) {
        guard let approved = KnowledgeApprovalInstant(facts["approved_at"]),
              let expires = KnowledgeApprovalInstant(facts["expires_at"]),
              expires.seconds - approved.seconds == 7 * 86_400, expires.nanoseconds == approved.nanoseconds else { return nil }
        self.approved = approved
        self.expires = expires
    }

    func state(at date: Date) -> State {
        let now = KnowledgeApprovalInstant(date)
        return now < approved ? .future : (now < expires ? .current : .expired)
    }

    static func allCurrent(in preview: J, at now: Date) -> Bool {
        preview["items"].items.allSatisfy {
            $0["decision"].isNull || KnowledgeApprovalWindow($0["decision"])?.state(at: now) == .current
        }
    }
}

private let approvalNotCurrent = "A decision’s approval isn’t current. Check the date and time on this Mac, then preview again. If the approval expired, approve a new draft and select it."

// Only an explicit task selection supplies a project. Decisions anywhere else are invalid.
private func checkedAttachment(_ preview: J, selection: J, project: J? = nil) throws -> J {
    let block = preview["block"], items = preview["items"].items
    guard block.stringValue, preview["block_hash"].text == desktopDigest(block.text),
          preview["fingerprint"].digest, preview["effective_digest"].digest, preview["requires_consumer_validation"] == true,
          preview["block_limit"] == 8192, let size = preview["block_serialized_bytes"].number, (2...8192).contains(size),
          selection.list, selection.items.count <= 16, preview["items"].list, items.map({ $0["selection"] }) == selection.items,
          preview["selected_count"].number == Int64(items.count), items.allSatisfy({
              $0["selection"].validSelection && $0["freshness"].freshness && $0["content_hash"].digest &&
                  $0["source_identity_hash"].digest && $0["text_hash"].digest && $0["checked_at"].identifier
                  && (!$0["freshness"].warns || $0["selection"]["acknowledged_warning"].flag)
                  && ($0["disposition"] == "included" || $0["disposition"] == "omitted_byte_limit")
          }) else { throw DesktopError.invalid }
    guard items.allSatisfy({ validDecision($0, project: project) }) else { throw DesktopError.invalid }
    let included = items.filter { $0["disposition"] == "included" }
    guard preview["included_count"].number == Int64(included.count),
          preview["omitted_count"].number == Int64(items.count - included.count),
          items.isEmpty == block.text.isEmpty, items.isEmpty || !included.isEmpty else { throw DesktopError.invalid }
    if items.isEmpty { return ["entries": []] }
    guard let parsed = try? JSONDecoder().decode(J.self, from: Data(block.text.utf8)), !parsed["warning"].text.isEmpty,
          parsed["entries"].items.count == included.count else { throw DesktopError.invalid }
    for (entry, item) in zip(parsed["entries"].items, included) {
        let selected = item["selection"]
        guard entry["entry_id"] == selected["entry_id"], entry["revision_id"] == selected["revision_id"],
              entry["warning"] == item["warning"], entry["freshness"] == item["freshness"],
              entry["title"].text.fits(256), entry["statement"].text.fits(8192), !entry["sources"].items.isEmpty,
              entry["sources"].items.allSatisfy({ $0["identity_hash"].digest && $0["content_hash"].digest }),
              try desktopDigest(findingText(entry)) == item["text_hash"].text else { throw DesktopError.invalid }
        let facts = item["decision"]
        if facts.isNull {
            guard entry["decision"].isNull else { throw DesktopError.invalid }
        } else {
            let advisory: J = ["version": 1, "use": "advisory", "project_id": facts["project_id"], "approved_at": facts["approved_at"],
                               "expires_at": facts["expires_at"], "checked_at": item["checked_at"]]
            guard entry["decision"] == advisory, entry["sources"] == facts["sources"] else { throw DesktopError.invalid }
        }
    }
    return parsed
}

private struct DecisionFacts: View {
    let facts: J

    private func label(_ state: KnowledgeApprovalWindow.State?) -> String {
        switch state {
        case .current: return "Decision"
        case .expired: return "Decision · expired"
        case .future: return "Decision · not valid yet"
        case nil: return "Decision · invalid approval dates"
        }
    }

    var body: some View {
        let state = KnowledgeApprovalWindow(facts)?.state(at: Date())
        let expired = state == .expired
        VStack(alignment: .leading, spacing: 4) {
            StudioBadge(label(state), state == .current ? .success : .pending)
            noteText("Author · \(facts["author"].text)")
            noteText("Approved \(facts["approved_at"].localTime) · \(expired ? "expired" : "expires") \(facts["expires_at"].localTime)")
            noteText("Could receive it · \(facts["recipients"].items.map { $0.words.capitalized }.joined(separator: ", "))")
            Text("This is advice. It grants no access. Code Reviewer and Final Verifier can’t receive it.").font(.callout)
            StudioDisclosure("Decision evidence") {
                noteText("Approval \(facts["approval_event_id"].text)\nAuthor fingerprint \(facts["author_hash"].text)")
                if !facts["verified_commit"].isNull { noteText("Files checked at commit \(facts["verified_commit"].text)") }
                if !facts["review_binding_id"].isNull { noteText("Review \(facts["review_binding_id"].text)") }
                ForEach(facts["sources"].items.indices, id: \.self) { index in
                    let source = facts["sources"].items[index]
                    noteText("\(source["kind"].words) · \(source["identity_hash"].text)\nContent \(source["content_hash"].text)")
                }
            }.font(.caption)
        }
    }
}

private struct Attachment: View {
    let preview, block: J

    var body: some View {
        let items = preview["items"].items
        Text("\(preview["included_count"].digits) included · \(preview["omitted_count"].digits) omitted · \(preview["block_serialized_bytes"].digits) / \(preview["block_limit"].digits) bytes").font(.headline)
        if items.isEmpty {
            Text("No notes will be attached.")
        } else {
            noteText(block["warning"].text)
            ForEach(items.indices, id: \.self) { index in
                let item = items[index]
                let entry = block["entries"].items.first { $0["revision_id"] == item["selection"]["revision_id"] }
                GroupBox {
                    VStack(alignment: .leading, spacing: 4) {
                        if item["disposition"] == "included" {
                            StudioBadge("Included in full", .success)
                        } else {
                            StudioBadge("Left out because it didn’t fit", .pending)
                        }
                        noteText("Position \(index + 1) · \(selectionLabel(item["selection"]))")
                        noteText("\(item["freshness"].words) · \(item["checked_at"].localTime)")
                        if !item["warning"].isNull { noteText(item["warning"].text) }
                        if !item["decision"].isNull { DecisionFacts(facts: item["decision"]) }
                        if let entry {
                            noteText(entry["title"].text).font(.headline)
                            noteText(entry["statement"].text)
                            ForEach(entry["sources"].items, id: \.sourceID) { source in
                                noteText("\(source["kind"].words) · \(source["identity_hash"].text)\nContent \(source["content_hash"].text)").font(.caption)
                            }
                        }
                    }
                }
            }
        }
        noteText("Attachment hash \(preview["block_hash"].text)").font(.caption.monospaced())
    }
}

@MainActor
private struct TaskPreview: View {
    let scope: AutomationScope
    let target: KnowledgeTarget
    let request: J
    let saved: () -> Void
    @State private var confirmed = false

    var body: some View {
        AutomationRead(scope: scope, key: request, load: {
            let preview = try await scope.model.read("/api/knowledge/preview", body: request)
            let block = try checkedAttachment(preview, selection: request["selection"], project: scope.project["id"])
            guard preview["items"].items.allSatisfy({
                $0["decision"].isNull || (target.allowsDecisions && $0["decision"]["review_binding_id"] == target.review)
            }) else { throw DesktopError.invalid }
            guard KnowledgeApprovalWindow.allCurrent(in: preview, at: Date()) else {
                throw DesktopError.localCheckRefused(approvalNotCurrent, terminal: false)
            }
            return ["preview": preview, "block": block]
        }) { result in
            let preview = result["preview"]
            Label("Review attachment", systemImage: "paperclip").font(.headline)
            Attachment(preview: preview, block: result["block"])
            if !target.draft {
                Text("Save for the next run to keep the current run. Starting a new run lets work continue once checks allow it.")
            }
            Toggle(preview["items"].items.contains { !$0["decision"].isNull }
                   ? "I reviewed the versions included and left out, their order and who could receive each decision."
                   : "I reviewed the versions included and left out of this task.", isOn: $confirmed)
            HStack {
                Button(target.draft ? "Save task notes…" : "Save notes for next run…") {
                    save(preview, proceed: false)
                }.desktopAction(.primary)
                if !target.draft {
                    Button("Save notes and start a new run…") { save(preview, proceed: true) }.desktopAction(.secondary)
                }
            }.disabled(!confirmed || scope.model.pending != nil)
        }
    }

    private func save(_ preview: J, proceed: Bool) {
        guard confirmed, scope.current, scope.task == target.task, request == target.request(request["selection"].items),
              preview["fingerprint"].digest, !proceed || !target.draft else {
            scope.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        guard KnowledgeApprovalWindow.allCurrent(in: preview, at: Date()) else {
            confirmed = false
            scope.model.showError(approvalNotCurrent)
            return
        }
        let body = target.command(request: request, fingerprint: preview["fingerprint"], proceed: proceed)
        let title = target.draft ? "Save task notes" : (proceed ? "Save notes and start a new run" : "Save notes for next run")
        let effect = target.draft ? "Update the saved selection." : (proceed
            ? "Create a new run. The service can continue work once its checks allow it."
            : "Keep the current run. Save the notes for the next run only.")
        let items = preview["items"].items.map { item -> String in
            let expiry = item["decision"].isNull ? "" : " · expires \(item["decision"]["expires_at"].localTime)"
            return "\(item["disposition"].words) · \(selectionLabel(item["selection"]))\(expiry)"
        }
        let cleared = "Clear all notes and decisions from future use. Earlier runs keep their saved records."
        let detail = "\(effect)\n\(target.summary)\n\(items.isEmpty ? cleared : items.joined(separator: "\n"))\nPreview \(preview["fingerprint"].text)"
        // A refused request needs a fresh review before another attempt.
        confirmed = false
        scope.submit(body, title, detail) { response in
            if !target.draft {
                let previous = target.preparation["version"].number ?? 0
                guard previous < Int64.max, response["result"]["detail"]["preparation_version"].number == previous + 1 else {
                    scope.model.showError("The reply did not confirm the new version. Refresh and review this task before trying again.")
                    return
                }
            }
            saved()
        }
    }
}

@MainActor
private struct FrozenNotes: View {
    let scope: AutomationScope
    let summary: J
    @State private var showing = false

    var body: some View {
        Button("\(showing ? "Hide" : "Inspect") notes saved for this run · \(summary["created_at"].localTime) · \(summary["included_count"].digits) included") {
            showing.toggle()
        }.desktopAction(.navigation)
        if showing {
            noteText("Attempt \(summary["binding"]["attempt_id"].text) · \(summary["availability"].text) · delivery \(summary["delivery"].words)")
            AutomationRead(scope: scope, key: summary, load: load) { value in
                Attachment(preview: value["preview"], block: value["block"])
                if value["preview"]["items"].items.contains(where: { !$0["decision"].isNull }) {
                    DecisionHistory(scope: scope, summary: summary, items: value["preview"]["items"].items)
                }
                ForEach(value["sources"].items.indices, id: \.self) { index in
                    let item = value["sources"].items[index]
                    Text("Original sources for selection \(index + 1)").font(.headline)
                    ForEach(item.items, id: \.sourceID) { provenance($0) }
                }
            }
        }
    }

    private func load() async throws -> J {
        let result = try await scope.knowledge(["kind": "manifest", "manifest_id": summary["id"]])
        let request = result["request"], preview = result["preview"]
        guard result["id"] == summary["id"], result["project_id"] == scope.project["id"], result["binding"] == summary["binding"],
              result["binding"]["kind"] == "task_attempt", request["project_id"] == scope.project["id"],
              request["consumer"]["kind"] == "task", request["consumer"]["task_id"] == scope.task["id"],
              preview["block_hash"] == summary["block_hash"], preview["effective_digest"] == summary["effective_digest"],
              result["sources"].items.count == request["selection"].items.count else { throw DesktopError.stale }
        let block = try checkedAttachment(preview, selection: request["selection"], project: scope.project["id"])
        for (item, saved) in zip(preview["items"].items, result["sources"].items) where !item["decision"].isNull {
            let sources = saved.items.map { source -> J in
                ["kind": source["selector"]["kind"], "identity_hash": source["identity_hash"], "content_hash": source["content_hash"]]
            }
            guard item["decision"]["sources"] == .array(sources) else { throw DesktopError.invalid }
        }
        return ["preview": preview, "block": block, "sources": result["sources"]]
    }
}

private func deliverySummary(_ delivery: J) -> String {
    switch delivery.text {
    case "locally_flushed":
        return "Written locally. The service finished this local write. This doesn’t show that an agent read or used it."
    case "partial": return "Incomplete. A write is unconfirmed or more records exist. Check the delivery records."
    case "unknown": return "Unknown. At least one page has no confirmed local write."
    default: return "Unverified. No delivery record confirms this."
    }
}

private func positionList(_ positions: [Int]) -> String {
    positions.map { String($0 + 1) }.joined(separator: ", ")
}

@MainActor
private struct DecisionHistory: View {
    let scope: AutomationScope
    let summary: J
    let items: [J]
    @State private var showingStatus = false
    @State private var showingRecords = false
    @State private var refresh = 0
    @State private var cursors: [J] = []

    private static let pageLimit = 32

    private var decisions: [Int] { items.indices.filter { !items[$0]["decision"].isNull } }
    private var included: [Int] { decisions.filter { items[$0]["disposition"] == "included" } }

    private func request(_ kind: J) -> J {
        ["kind": kind, "task_id": scope.task["id"], "attempt_id": summary["binding"]["attempt_id"], "manifest_id": summary["id"]]
    }

    private var recordsRequest: J {
        var read = request("decision_receipts")
        read["after"] = cursors.last ?? .null
        read["limit"] = .int(Int64(Self.pageLimit))
        return read
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Decisions saved for this run").font(.headline)
            Text("The versions above are frozen for this run. Current status and delivery records are separate checks.")
            HStack {
                Button(showingStatus ? "Hide decision status" : "Check decision status") { showingStatus.toggle() }
                Button(showingRecords ? "Hide delivery records" : "Show delivery records") {
                    cursors = []
                    showingRecords.toggle()
                }
                if showingStatus || showingRecords {
                    Button("Refresh decision checks") { cursors = []; refresh += 1 }
                }
            }.desktopAction(.secondary)
            if showingStatus {
                AutomationRead(scope: scope, key: [request("decision_status"), .int(Int64(refresh))], load: loadStatus) { status($0) }
            }
            if showingRecords {
                AutomationRead(scope: scope, key: [recordsRequest, .int(Int64(refresh))], load: loadRecords) { records($0) }
            }
        }
    }

    @ViewBuilder private func status(_ value: J) -> some View {
        let rows = value["items"].items
        ForEach(rows.indices, id: \.self) { index in
            let row = rows[index]
            GroupBox {
                VStack(alignment: .leading, spacing: 4) {
                    Text("Decision at position \((row["position"].number ?? 0) + 1)").font(.headline)
                    noteText("Revision \(row["revision_id"].text)")
                    if row["disposition"] != "included" { Text("Left out of this run because it didn’t fit.") }
                    if row["current"].flag {
                        Text("Current status · Matches the approved version and its last source check.")
                    } else {
                        noteText("Current status · Can’t be used now. \(row["reason"].text)")
                    }
                    Text("Delivery · \(deliverySummary(row["delivery"]))")
                }
            }
        }
        if rows.contains(where: { !$0["current"].flag }) {
            Text("This run keeps its original record. To use a decision again, review the approved note, recheck its sources for decision use and save it for the next run.")
            Button("Open Project notes") { scope.model.openAutomation(.notes) }.desktopAction(.navigation)
        }
    }

    @ViewBuilder private func records(_ page: J) -> some View {
        let groups = page["items"].items
        if groups.isEmpty {
            Text("No delivery records on this page. This doesn’t show whether an agent received the decision.")
        } else {
            Text("This page · \(deliverySummary(page["delivery"]))")
        }
        if page["partial"].flag { Text("This page isn’t the complete delivery history.") }
        ForEach(groups, id: \.recordID) { record($0) }
        HStack {
            if !cursors.isEmpty { Button("Previous records") { cursors = Array(cursors.dropLast()) } }
            if !page["next"].isNull { Button("Next records") { cursors.append(page["next"]) } }
        }.desktopAction(.navigation)
    }

    private func record(_ group: J) -> some View {
        let positions = group["positions"].items.compactMap { $0.number.map { Int($0) } }
        let omitted = included.filter { !positions.contains($0) }
        return GroupBox {
            VStack(alignment: .leading, spacing: 4) {
                Text("\(group["role"].words.capitalized) · \(group["section"] == "direct" ? "direct context" : "task pages")").font(.headline)
                noteText("Decisions at positions \(positionList(positions))")
                if !omitted.isEmpty { noteText("Not in this delivery · positions \(positionList(omitted))") }
                noteText("\(group["reserved"].digits) of \(group["total"].digits) pages reserved · \(group["confirmed"].digits) confirmed")
                Text(deliverySummary(group["delivery"]))
                noteText("Updated \(group["updated_at"].localTime)")
                StudioDisclosure("Record details") {
                    noteText("Agent session generation \(group["generation"].text)\nContext revision \(group["revision"].text)\nGroup \(group["group"].text)\nContent \(group["block_hash"].text)")
                }.font(.caption)
            }
        }
    }

    private func loadStatus() async throws -> J {
        let value = try await scope.knowledge(request("decision_status"))
        let rows = value["items"].items
        guard value["manifest_id"] == summary["id"], value["items"].list, rows.count == decisions.count,
              value["partial"] == true || value["partial"] == false, value["delivery"].deliveryState,
              zip(rows, decisions).allSatisfy({ matches($0, position: $1) }) else { throw DesktopError.invalid }
        return value
    }

    private func matches(_ row: J, position: Int) -> Bool {
        let item = items[position], selected = item["selection"], facts = item["decision"]
        guard row["position"].number == Int64(position), row["entry_id"] == selected["entry_id"],
              row["revision_id"] == selected["revision_id"], row["disposition"] == item["disposition"],
              row["checked_at"] == item["checked_at"], row["approved_at"] == facts["approved_at"],
              row["expires_at"] == facts["expires_at"], row["delivery"].deliveryState,
              item["disposition"] == "included" || row["delivery"] == "unverified" else { return false }
        return row["current"] == true ? row["reason"].isNull : row["current"] == false && !row["reason"].text.isEmpty
    }

    private func loadRecords() async throws -> J {
        let request = recordsRequest
        let page = try await scope.knowledge(request)
        let groups = page["items"].items, next = page["next"]
        guard page["items"].list, groups.count <= Self.pageLimit, page.fields["next"] != nil,
              groups.allSatisfy({ validRecord($0) }) else { throw DesktopError.invalid }
        var previous = request["after"].text
        for group in groups {
            guard previous < group["group"].text else { throw DesktopError.invalid }
            previous = group["group"].text
        }
        let partial = !next.isNull || !request["after"].isNull || groups.contains { $0["delivery"] == "unknown" }
        let delivery: J = partial ? "partial" : (groups.isEmpty ? "unverified" : "locally_flushed")
        guard next.isNull || (groups.count == Self.pageLimit && next == groups.last?["group"]),
              page["partial"] == .bool(partial), page["delivery"] == delivery else { throw DesktopError.invalid }
        return page
    }

    private func validRecord(_ group: J) -> Bool {
        let positions = group["positions"].items.compactMap { $0.number }
        let allowed = Set(included.map { Int64($0) })
        guard group["group"].digest, group["revision"].digest, group["block_hash"].digest, !group["generation"].text.isEmpty,
              decisionRecipients.items.contains(group["role"]), !group["updated_at"].text.isEmpty,
              !positions.isEmpty, positions.count == group["positions"].items.count,
              positions.allSatisfy({ allowed.contains($0) }), zip(positions, positions.dropFirst()).allSatisfy({ $0 < $1 }),
              let total = group["total"].number, (1...1024).contains(total),
              let reserved = group["reserved"].number, (1...total).contains(reserved),
              let confirmed = group["confirmed"].number, (0...reserved).contains(confirmed) else { return false }
        guard group["section"] == "task" || (group["section"] == "direct" && total == 1) else { return false }
        return group["delivery"] == (confirmed == total ? "locally_flushed" : "unknown")
    }
}

private extension J {
    var recordID: String { self["group"].text }
    var deliveryState: Bool { ["unverified", "partial", "unknown", "locally_flushed"].contains(text) }
}

private enum RecipeRecord: String {
    case profile = "profile_set"
    case recipe = "recipe"
    case schedule = "recipe_schedule"

    var list: String {
        switch self {
        case .profile: return "profile_sets"
        case .recipe: return "task_recipes"
        case .schedule: return "recipe_schedules"
        }
    }

    var key: String {
        switch self {
        case .profile: return "profile_set_id"
        case .recipe: return "recipe_id"
        case .schedule: return "schedule_id"
        }
    }
}

private extension J {
    var versioned: Bool {
        self["id"].identifier && (self["version"].number ?? 0) > 0 && self["version"].number != Int64.max
            && (self["archived"] == true || self["archived"] == false) && !self["name"].text.trimmed.isEmpty
    }

    var revisionID: String { self["revision_id"].text }
    var revisionLabel: String { "\(self["name"].text) · revision \(self["revision"].digits)" }
    var scheduleReason: String {
        switch self["reason"].text {
        case "project_team_changed": return "The saved team didn’t match the checked project team."
        case "project_setup_required": return "The project needed setup before it could create drafts."
        case "single_agent_recipe_pins_unavailable": return "The saved agent or its settings were no longer available."
        case "required_check_unavailable": return "A required project test was unavailable."
        case "configuration_or_workflow_stale": return "This template used earlier project or workflow settings."
        default: return self["reason"].text
        }
    }
    var revisionValid: Bool {
        versioned && self["revision_id"].identifier && (self["revision"].number ?? 0) > 0
            && self["revision"].number != Int64.max && !self["configuration_hash"].text.isEmpty
    }

    var workflowName: String {
        if self["family"] == "trip" { return "TRIP" }
        return self["preset"].isNull ? "Single agent" : self["preset"].words.capitalized
    }

    var pins: String {
        let single = self["family"] == "single_agent"
        let config = self[single ? "execution_config_revision_id" : "config_revision_id"].text
        let profile = self[single ? "primary_profile_revision_id" : "profile_revision_id"].text
        return "\(workflowName) · \(self["workflow_version"].text) · \(self["workflow_hash"].text)"
            + (config.isEmpty ? "" : "\nConfiguration \(config)")
            + (profile.isEmpty ? "" : "\nProfile \(profile)")
            + (self["reviewer_profile_revision_id"].isNull ? "" : "\nReviewer \(self["reviewer_profile_revision_id"].text)")
            + (self["definition_id"].isNull ? "" : "\nDefinition \(self["definition_id"].text)")
    }
}

private extension AutomationScope {
    func editable(_ base: J, _ record: RecipeRecord) -> Bool {
        base.isNull || (base.versioned && base["archived"] == false && rows(record.list).contains(base))
    }

    func change(_ record: RecipeRecord, base: J, fields: J, outcome: J, title: String,
                detail: String, saved: ((J) -> Void)? = nil) {
        guard editable(base, record) else { model.showError(DesktopError.stale.localizedDescription); return }
        let operation = J.string(UUID().uuidString)
        var body = fields
        body["operation_id"] = operation
        body["project_id"] = project["id"]
        body[record.key] = base["id"]
        body["expected_version"] = base["version"]
        let target = base.isNull ? "New record" : "\(base["name"].text) · \(base.id) · version \(base["version"].digits)"
        submit(body, title, "\(target)\n\(detail)") { response in
            let receipt = response["result"], revision = receipt["detail"]
            guard receipt["operation_id"] == operation, receipt["entity_kind"].text == record.rawValue,
                  receipt["entity_id"].identifier, base.isNull || receipt["entity_id"] == base["id"],
                  receipt["version"].number == (base["version"].number ?? 0) + 1, receipt["state"] == outcome,
                  outcome != "saved" || (revision["revision_id"].identifier
                    && revision["revision"].number == (base["revision"].number ?? 0) + 1)
            else {
                model.showError("We couldn’t confirm the change. Refresh and check the saved item before trying again.")
                return
            }
            saved?(revision)
        }
    }

    var profiles: [J] {
        guard let checkedTeam else { return [] }
        let all = rows("profile_sets")
        let revisions = Dictionary(grouping: all, by: \.revisionID)
        let identities = Dictionary(grouping: all, by: \.id)
        return all.filter {
            $0.revisionValid && $0["archived"] == false && $0["config_revision_id"] == tripConfig &&
                revisions[$0.revisionID]?.count == 1 && identities[$0.id]?.count == 1 &&
                $0["roles"].fields.count == checkedTeam.count && TeamPreset.choices($0["roles"]) == checkedTeam
        }
    }

    var execution: J { state.workflowForProject(project.id) }
    var canAddTask: Bool { state.canAddTask(to: project.id) }
    var tripChecks: [J] {
        rows("trip_checks").filter {
            $0["config_revision_id"] == tripConfig && $0["id"].identifier && ($0["enabled"] == true || $0["enabled"] == 1)
        }
    }

    func supports(_ recipe: J) -> Bool {
        guard recipe.revisionValid, recipe.supportedPreset, recipe["archived"] == false, recipe["required_check_ids"].list,
              recipe["acceptance_criteria"].list, recipe["priority"].number != nil, recipe["title"].stringValue,
              recipe["description"].stringValue, recipe["workflow_hash"].identifier, recipe["workflow_version"].identifier
        else { return false }
        let matches = rows("task_recipes").filter { $0.id == recipe.id || $0.revisionID == recipe.revisionID }
        guard matches.count == 1, matches.first == recipe else { return false }
        switch recipe["family"].text {
        case "trip": return recipe["profile_revision_id"].identifier && recipe["config_revision_id"].identifier
        case "single_agent":
            return recipe["execution_config_revision_id"].identifier
                && recipe["primary_profile_revision_id"].identifier
        default: return false
        }
    }

    func canCreate(_ recipe: J) -> Bool {
        guard canAddTask, supports(recipe) else { return false }
        if recipe["family"] == "single_agent" {
            return execution.singleAgentReady && execution.readyWriters.contains {
                $0["profile_revision_id"] == recipe["primary_profile_revision_id"] &&
                    $0["execution_config_revision_id"] == recipe["execution_config_revision_id"]
            }
        }
        return execution.tripReady && recipe["config_revision_id"] == tripConfig && profiles.contains {
            $0["revision_id"] == recipe["profile_revision_id"] && $0["configuration_hash"] == recipe["configuration_hash"]
        }
    }

    func checkName(_ id: String) -> String {
        let all = rows("trip_checks") + execution["configurations"].items.flatMap { $0["checks"].items }
        return all.first { $0.id == id }?.checkLabel ?? id
    }
}

private struct RecipeSetupLink: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            if scope.project["archived"].flag {
                Label("Project archived", systemImage: "archivebox").font(.headline)
                Text("Choose an active project to create drafts or enable schedules. You can still review history and pause or archive schedules here.")
            } else {
                Label("Project setup needed", systemImage: "exclamationmark.triangle")
                    .font(.headline).foregroundColor(studio.colors.warning)
                Text("Finish setup to verify a TRIP team or a single agent for this project. Then save a template to create drafts.")
                Button("Finish setup") { scope.model.openProjectSetup() }.desktopAction(.primary)
            }
        }.studioCard()
    }
}

@MainActor
private struct Recipes: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    @Binding var editing: J?
    let discard: () -> Void
    let schedule: (J) -> Void
    @State private var created: J = .null
    @State private var selectedID: String?

    var body: some View {
        let items = scope.rows("task_recipes")
        let currentID = selectedID ?? items.first?.id
        let selected = items.first { $0.id == currentID }
        LibrarySplit {
            Text("Templates").font(studio.title).accessibilityAddTraits(.isHeader)
            if scope.canAddTask {
                Button {
                    guard scope.current, editing == nil else { return }
                    editing = .null
                } label: {
                    Label("New template", systemImage: "plus")
                }.desktopAction(items.isEmpty ? .primary : .secondary).disabled(editing != nil)
            }
            LazyVStack(alignment: .leading, spacing: studio.rowGap) {
                ForEach(items, id: \.id) { item in
                    let status = item.workflowName + " · " + item.prioritySummary + (item["archived"].flag ? " · Archived" : "")
                    LibraryRow(title: item.revisionLabel, subtitle: status, selected: item.id == (editing ?? selected)?.id) {
                        guard scope.current, editing == nil else { return }
                        selectedID = item.id
                    }
                }
            }.disabled(editing != nil)
        } detail: {
            if let base = editing {
                RecipeEditor(scope: scope, base: base, discard: discard) { editing = nil }
            } else {
                AutomationScroll(separateCards: true) {
                    if !scope.canAddTask { RecipeSetupLink(scope: scope) }
                    if let selected {
                        template(selected)
                    } else if items.isEmpty {
                        Label("No templates yet", systemImage: "doc.on.doc").font(.headline)
                        if scope.canAddTask {
                            Text("Choose New template to save task details, a workflow and required checks. Saving won’t create a task.")
                        }
                    } else {
                        Text("Choose a template to review its current version.")
                    }
                }.id(selected?.id)
            }
        }
        .onChange(of: scope.lessonGeneration) { _ in selectedID = nil }
        .onChange(of: scope.state["revision"]) { _ in openCreated() }
    }

    @ViewBuilder private func template(_ item: J) -> some View {
        Text(verbatim: item.revisionLabel).font(studio.title).accessibilityAddTraits(.isHeader)
        HStack {
            StudioBadge(item.workflowName)
            if item["archived"].flag { StudioBadge("Archived") }
        }
        Text(verbatim: item["title"].text).font(studio.body.weight(.semibold))
        Text(verbatim: item.prioritySummary)
        Text("Review each draft before you queue it. Queue rules decide when work starts.")
            .foregroundColor(studio.muted)
        StudioDisclosure("Template details and versions") {
            noteText(item.pins).font(.caption)
            noteText(recipeText(item))
            ForEach(item["revisions"].items, id: \.id) { revision in
                noteText("Revision \(revision["revision"].digits) · \(revision.id)\n\(revision.pins)").font(.caption)
            }
        }
        if !item.supportedPreset {
            Text("This preset is no longer available. Create a template with a current preset.")
        } else if !item["archived"].flag && scope.canAddTask && !scope.canCreate(item) {
            Text(item["family"] == "trip"
                 ? "The saved TRIP team or settings don’t match this project. Edit the template to use the project team or open Project setup."
                 : "The saved agent or settings are unavailable. Edit the template to choose an enabled agent or open Project setup.")
                .foregroundColor(studio.colors.bad)
            Button("Project setup") { scope.model.openProjectSetup() }.desktopAction(.navigation)
        }
        controls(item)
    }

    private func controls(_ item: J) -> some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Button("Edit") {
                    guard scope.current, editing == nil, scope.supports(item) else { return }
                    selectedID = item.id
                    editing = item
                }.desktopAction(.secondary).disabled(!scope.supports(item))
                    .accessibilityLabel("Edit template \(item.revisionLabel)")
                Button("Create draft…") { create(item) }.desktopAction(.primary).disabled(!scope.canCreate(item) || !created.isNull)
                    .accessibilityLabel("Create draft from \(item.revisionLabel)")
                if scope.canCreate(item) {
                    Button("Schedule drafts") { schedule(item) }.desktopAction(.secondary)
                        .accessibilityLabel("Use \(item.revisionLabel) for a draft schedule")
                }
            }
            Button("Archive template…") {
                scope.change(.recipe, base: item, fields: ["kind": "archive_task_recipe"], outcome: "archived",
                             title: "Archive template", detail: "Archiving this template pauses its active draft schedules. Existing tasks stay.")
            }.desktopAction(.destructive).accessibilityLabel("Archive template \(item.revisionLabel)")
        }.disabled(!scope.editable(item, .recipe))
    }

    private func recipeText(_ recipe: J) -> String {
        let lines = recipe["acceptance_criteria"].items.map(\.text)
        let criteria = lines.isEmpty && recipe["family"] == "single_agent" ? recipe.finishLine : lines.joined(separator: "\n")
        let tests = recipe["required_check_ids"].items.map { scope.checkName($0.text) }
        return "\(recipe["title"].text) · \(recipe.prioritySummary)\n\(recipe["description"].text)\n\(criteria)\nRequired tests · \(tests.isEmpty ? "None" : tests.joined(separator: "\n"))"
    }

    private func create(_ item: J) {
        guard scope.canCreate(item), scope.editable(item, .recipe) else { return }
        let body: J = ["kind": "create_draft_from_recipe", "project_id": scope.project["id"], "operation_id": .string(UUID().uuidString),
                       "recipe_id": item["id"], "recipe_revision_id": item["revision_id"], "expected_recipe_version": item["version"]]
        let detail = "Create one draft task without queueing it. Review its starting branch in Workspace setup before queueing.\n\(item.revisionLabel) · \(item.revisionID)\n\(item.pins)\n\(recipeText(item))"
        scope.submit(body, "Create draft", detail) { response in
            let receipt = response["result"]
            let version: J = item["family"] == "single_agent" ? 2 : 1
            guard receipt["operation_id"] == body["operation_id"], receipt["entity_kind"] == "task",
                  receipt["entity_id"].identifier, receipt["state"] == "backlog", receipt["version"] == version else {
                scope.model.showError("We couldn’t confirm the new draft. Refresh the board and check Drafts before trying again.")
                return
            }
            created = ["task": receipt["entity_id"], "recipe": item["id"], "revision": item["revision_id"],
                       "version": version, "original": .string(scope.task.id)]
        }
    }

    private func openCreated() {
        guard !created.isNull else { return }
        let pending = created
        created = .null
        guard scope.current, scope.task.id == pending["original"].text,
              let task = scope.rows("tasks").first(where: { $0["id"] == pending["task"] }),
              task["version"] == pending["version"], task["lifecycle"] == "backlog", task["archived"] == false,
              task["recipe_provenance"]["recipe_id"] == pending["recipe"],
              task["recipe_provenance"]["recipe_revision_id"] == pending["revision"] else {
            scope.model.showError("The saved draft changed or is no longer visible. Check the board before continuing.")
            return
        }
        scope.model.openOverview(.inbox, revision: scope.state["revision"].text, project: scope.project.id, task: pending["task"].text)
    }
}

// A setup detour keeps the original revision for concurrency checks.
struct RecipeSetupReturn: Equatable {
    let base: J
    let name, title, description, criteria: String
    let priority: Int64
    let single: Bool
    let configuration, profile: String
    let selected: [String]
}

@MainActor
private struct RecipeEditor: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    let base: J
    let discard: () -> Void
    let close: () -> Void
    private var library = PresetLibrary()
    @State private var name: String
    @State private var title: String
    @State private var description: String
    @State private var criteria: String
    @State private var priority: Int64
    @State private var single: Bool
    @State private var configuration: String
    @State private var profile: String
    @State private var selected: [String]
    @State private var editID = UUID()
    @State private var initial: RecipeSetupReturn?

    init(scope: AutomationScope, base: J, discard: @escaping () -> Void, close: @escaping () -> Void) {
        self.scope = scope
        self.base = base
        self.discard = discard
        self.close = close
        let single = base.isNull ? !scope.ready : base["family"] == "single_agent"
        let defaultWriter = scope.execution.readyWriters.first
        _name = State(initialValue: base["name"].text)
        _title = State(initialValue: base["title"].text)
        _description = State(initialValue: base["description"].text)
        _criteria = State(initialValue: base["acceptance_criteria"].items.map(\.text).joined(separator: "\n"))
        _priority = State(initialValue: base["priority"].number ?? 0)
        _single = State(initialValue: single)
        let writer = base.isNull ? defaultWriter : base
        _configuration = State(initialValue: single ? writer?["execution_config_revision_id"].text ?? "" : scope.tripConfig.text)
        let savedProfile = base[single ? "primary_profile_revision_id" : "profile_revision_id"].text
        _profile = State(initialValue: base.isNull && single ? defaultWriter?["profile_revision_id"].text ?? "" : savedProfile)
        _selected = State(initialValue: base["required_check_ids"].items.map(\.text))
    }

    private var draft: RecipeSetupReturn {
        RecipeSetupReturn(base: base, name: name, title: title, description: description, criteria: criteria,
                          priority: priority, single: single, configuration: configuration, profile: profile,
                          selected: selected)
    }

    private var dirty: Bool { initial != nil && initial != draft }

    private func restore() {
        if initial == nil {
            initial = draft
            if let saved = scope.model.recipeSetupReturn[scope.project.id], saved.base == base {
                scope.model.recipeSetupReturn[scope.project.id] = nil
                name = saved.name
                title = saved.title
                description = saved.description
                criteria = saved.criteria
                priority = saved.priority
                single = saved.single
                configuration = saved.single ? saved.configuration : scope.tripConfig.text
                profile = saved.profile
                selected = saved.selected
            }
        }
        scope.model.trackEdits(editID, name: "template", dirty: dirty)
    }

    private func openSetup() {
        guard scope.current else { scope.model.showError(DesktopError.stale.localizedDescription); return }
        guard scope.model.recipeSetupReturn[scope.project.id] == nil else {
            scope.model.showError("Finish editing your other template first. Choose Resume template in Templates.")
            return
        }
        let saved = draft
        scope.model.trackEdits(editID, name: "template", dirty: false)
        scope.model.openProjectSetup()
        if scope.model.page == .projects && scope.model.projectID == scope.project.id {
            scope.model.recipeSetupReturn[scope.project.id] = saved
        } else {
            scope.model.trackEdits(editID, name: "template", dirty: dirty)
        }
    }

    private var workflowReady: Bool { single ? scope.execution.singleAgentReady : scope.ready }

    private var configurations: [J] {
        let ready = Set(scope.execution.readyWriters.map { $0["execution_config_revision_id"].text })
        return scope.execution["configurations"].items.filter { ready.contains($0.id) && $0["id"].identifier }
    }
    private var writers: [J] {
        scope.execution["profiles"].items.filter {
            let writer = $0["current_revision"]
            return writer["id"].identifier && writer["purpose"] == "workspace_writer" &&
                scope.execution.readyWriters.contains {
                    $0["execution_config_revision_id"].text == configuration && $0["profile_revision_id"] == writer["id"]
                }
        }
    }
    private var agentReady: Bool { writers.contains { $0["current_revision"].id == profile } }
    private var team: J { scope.profiles.first { $0.revisionID == profile } ?? .null }
    private var config: J { configurations.first { $0.id == configuration } ?? .null }
    private var checks: [J] {
        single ? config["checks"].items.filter { $0["id"].identifier } : scope.tripChecks
    }
    private var missing: [String] {
        let available = Set(checks.map(\.id))
        return selected.filter { !available.contains($0) }
    }
    private var rows: [String] {
        base.editedCriteria(criteria, title: title, description: description, single: single)
    }
    private var setupIssue: String? {
        guard scope.editable(base, .recipe) else {
            return "This template or its settings changed. Copy your edits and reopen the template."
        }
        if single && !scope.execution.singleAgentReady { return "Open Project setup and verify a single agent for this project before saving." }
        if !single && !scope.ready { return "Open Project setup and verify a TRIP team for this project before saving." }
        if !single && configuration != scope.tripConfig.text { return "The project tests changed. Review the new list before saving." }
        return nil
    }

    private var fieldIssue: String? {
        if name.trimmed.isEmpty { return "Enter a template name." }
        if name.unicodeScalars.count > 100 { return "Shorten the template name to 100 characters." }
        if title.trimmed.isEmpty { return "Enter a task title." }
        if title.trimmed.unicodeScalars.count > 200 { return "Shorten the task title to 200 characters." }
        if description.utf8.count > 16384 { return "Shorten the description to fit 16 KB." }
        if rows.count > 32 { return "Add up to 32 requirements, one per line." }
        if !J.validDraftContent(description: description, criteria: rows) {
            return "Use up to 2,000 bytes per requirement, or the full description as the only requirement."
        }
        if single {
            if config.isNull { return "Choose project settings." }
            if !agentReady { return "Choose an agent checked for these project settings." }
        } else if profile.isEmpty || team.isNull {
            return "Choose a team enabled for this project."
        }
        if !missing.isEmpty { return "Remove unavailable checks before saving." }
        if selected.count > 32 { return "Select at most 32 checks." }
        if Set(selected).count != selected.count { return "Remove duplicate checks." }
        return nil
    }

    private var canSave: Bool { setupIssue == nil && fieldIssue == nil }

    var body: some View {
        AutomationScroll { fields }
        Divider()
        if let issue = setupIssue ?? fieldIssue {
            Label(issue, systemImage: "info.circle").font(studio.secondary).foregroundColor(studio.colors.warning)
        }
        HStack {
            Button("Discard edits…", action: discard)
                .desktopAction(.secondary).keyboardShortcut(.cancelAction)
            Spacer()
            Button("Save template…", action: save).desktopAction(.primary).disabled(!canSave || scope.model.pending != nil)
        }
        .onAppear(perform: restore)
        .onChange(of: dirty) { scope.model.trackEdits(editID, name: "template", dirty: $0) }
        .onDisappear { scope.model.trackEdits(editID, name: "template", dirty: false) }
    }

    @ViewBuilder private var fields: some View {
        Text(base.isNull ? "New template" : "Editing \(base.revisionLabel)").font(studio.title).accessibilityAddTraits(.isHeader)
        Text("Saving a template won’t create a draft or queue work.").foregroundColor(studio.muted)
        if scope.execution.canCreateTasks { runWith }
        if setupIssue != nil {
            if !workflowReady { Button("Project setup", action: openSetup).desktopAction(.navigation) }
            else if !single && scope.editable(base, .recipe) && configuration != scope.tripConfig.text {
                Button("Review current tests") { configuration = scope.tripConfig.text }.desktopAction(.secondary)
            }
        }
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Template name")
            TextField("Template name", text: $name)
            Text("Task title")
            TextField("Task title", text: $title)
            noteEditor("Description", $description)
            noteEditor("Requirements · What should be true when the task is done? One per line.", $criteria)
            if single && criteria.trimmed.isEmpty {
                Text(verbatim: "Finish line · " + (rows.first ?? "")).fixedSize(horizontal: false, vertical: true)
            }
            Text(verbatim: "Priority · " + priorityLabel(priority)).font(studio.body.weight(.semibold))
            Text("To change priority before starting, create a draft. In the task details, open Task settings → Edit task.")
                .font(studio.secondary).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
        }
        if setupIssue == nil {
            Divider()
            if single { writerFields } else { tripFields }
            Divider()
            checkFields
        }
    }

    @ViewBuilder private var writerFields: some View {
        Text("Single-agent tasks use a separate workspace. You approve checks before they run.")
        if let agent = writers.first(where: { $0["current_revision"].id == profile }), !config.isNull {
            Text(verbatim: agent["display_name"].text + " · " + TicketRole(agent["current_revision"]).summary)
            Text("Settings revision \(config["revision"].digits) · approved \(config["approved_at"].localTime)")
            StudioBadge("Agent enabled for these settings", .success)
        } else {
            Text("Choose a checked agent or update Single agent in Project setup.")
            Button("Project setup", action: openSetup).desktopAction(.navigation)
        }
    }

    private var runWith: some View {
        Menu("Run with…") {
            RunWithAgents(execution: scope.execution) { choice in
                guard scope.current, scope.model.pending == nil, !scope.model.busy else {
                    scope.model.showError(DesktopError.stale.localizedDescription)
                    return
                }
                single = true
                configuration = choice["execution_config_revision_id"].text
                profile = choice["profile_revision_id"].text
            }
            if let current = scope.checkedTeam {
                let matching = library.presets?.filter { $0.roles == current } ?? []
                let saved = scope.profiles
                Divider()
                Button("TRIP · Project team") { chooseTeam("Project team", current) }
                if !matching.isEmpty {
                    Section("Team presets") {
                        ForEach(matching) { preset in
                            let label = "\(preset.name) · v\(preset.revision)"
                            Button {
                                guard library.presets?.contains(preset) == true else {
                                    scope.model.showError("This preset changed. Choose the current version.")
                                    return
                                }
                                chooseTeam(label, preset.roles)
                            } label: { Text(verbatim: label) }
                        }
                    }
                }
                if !saved.isEmpty {
                    Section("Saved for templates") {
                        ForEach(saved, id: \.id) { item in
                            Button {
                                guard scope.current, scope.profiles.contains(item), scope.model.pending == nil else {
                                    scope.model.showError(DesktopError.stale.localizedDescription)
                                    return
                                }
                                single = false
                                configuration = scope.tripConfig.text
                                profile = item.revisionID
                            } label: { Text(verbatim: item.revisionLabel) }
                        }
                    }
                }
            }
        }
        .disabled(scope.model.pending != nil || scope.model.busy || scope.model.readOnly || scope.model.confirmation != nil)
        .accessibilityLabel("Run template tasks with an agent or team")
    }

    @ViewBuilder private var tripFields: some View {
        if scope.checkedTeam != nil {
            Text(verbatim: team.isNull ? "Choose a TRIP team in Run with" : team.revisionLabel).font(.headline)
            if library.presets == nil {
                Text("Couldn’t read your saved team presets.").foregroundColor(studio.colors.warning)
            }
            if !profile.isEmpty && team.isNull {
                Text("This team no longer matches the project. Choose the project team or recheck the team in Project setup.")
                    .foregroundColor(studio.colors.bad)
            } else {
                Text("Only teams enabled for this project are available.")
            }
            Button("Project setup", action: openSetup).desktopAction(.navigation)
            if let roles = TeamPreset.choices(team["roles"]) {
                StudioDisclosure("Team details") { noteText(teamSummary(roles)) }
            }
            Text("This template keeps a copy of the team. Later changes to the preset won’t affect it.")
        }
        if !checks.isEmpty { Text("Choose any checks the Manager must include. You can leave them all off.") }
    }

    private func teamSummary(_ roles: [String: TicketRole]) -> String {
        RunRole.tripOrder.compactMap { role in roles[role].map { role.roleTitle + " · " + $0.summary } }.joined(separator: "\n")
    }

    private func chooseTeam(_ label: String, _ roles: [String: TicketRole]) {
        guard scope.current, scope.checkedTeam == roles, scope.model.pending == nil, !scope.model.busy,
              scope.model.confirmation == nil, !scope.model.readOnly
        else { scope.model.showError(DesktopError.stale.localizedDescription); return }
        let fields = J.object(roles.mapValues(\.config))
        if let existing = scope.profiles.first(where: { $0["roles"] == fields }) {
            single = false
            configuration = scope.tripConfig.text
            profile = existing.revisionID
            return
        }
        let names = Set(scope.rows("profile_sets").map { $0["name"].text })
        let prefix = label.trimmed.unicodeScalars
        var name = String(prefix.prefix(100)).trimmed
        var index = 1
        while names.contains(name) {
            index += 1
            let suffix = " \(index)"
            name = String(prefix.prefix(100 - suffix.count)).trimmed + suffix
        }
        let detail = "\(name)\n\(teamSummary(roles))\nSave a copy of this team for templates in this project. This grants no access and starts no work."
        scope.change(.profile, base: .null, fields: ["kind": "upsert_profile_set", "name": .string(name), "roles": fields],
                     outcome: "saved", title: "Save team for templates", detail: detail) { revision in
            single = false
            configuration = scope.tripConfig.text
            profile = revision.revisionID
        }
    }

    @ViewBuilder private var checkFields: some View {
        Text("Required checks").font(.headline)
        if checks.isEmpty { Text("No checks are available for these settings. Review Project setup to change them.") }
        if !missing.isEmpty {
            Text("These tests are unavailable with the new settings. Review them before removing them.")
                .foregroundColor(studio.colors.bad)
            ForEach(missing, id: \.self) { id in noteText(scope.checkName(id)) }
            Button("Remove unavailable checks") { selected = selected.filter { checks.map(\.id).contains($0) } }
        }
        ForEach(checks, id: \.id) { check in
            Toggle(isOn: Binding(get: { selected.contains(check.id) }, set: { enabled in
                selected.removeAll { $0 == check.id }
                if enabled { selected.append(check.id) }
            })) {
                Text(verbatim: check.checkLabel + (single ? "" : " · \(check["category"].text)"))
            }
        }
    }

    private func save() {
        guard canSave else { return }
        let checkIDs = J.array(selected.map(J.string))
        var recipe: J = ["name": .string(name), "title": .string(title), "description": .string(description),
                         "acceptance_criteria": .array(rows.map(J.string)), "priority": .int(priority)]
        let fields: J
        if single {
            recipe["selection"] = ["family": "single_agent", "workspace_mode": "isolated_worktree",
                                   "execution_config_revision_id": .string(configuration),
                                   "profile_revision_id": .string(profile), "check_ids": checkIDs]
            fields = ["kind": "upsert_single_agent_recipe", "recipe": recipe]
        } else {
            recipe["kind"] = "upsert_task_recipe"
            recipe["profile_revision_id"] = .string(profile)
            recipe["required_check_ids"] = checkIDs
            fields = recipe
        }
        let family = single ? "Single agent · separate workspace" : "TRIP"
        let tests = selected.map { scope.checkName($0) }
        let removed = base["required_check_ids"].items.filter { !selected.contains($0.text) }.map { scope.checkName($0.text) }
        let detail = "\(name) · \(family)\nConfiguration \(configuration)\nProfile \(profile)\nRequired tests · \(tests.isEmpty ? "None" : tests.joined(separator: "\n"))\n"
            + (removed.isEmpty ? "" : "Removed tests · \(removed.joined(separator: "\n"))\n")
            + "\(title) · Priority · \(priorityLabel(priority))\n\(description)\n\(rows.joined(separator: "\n"))\nExisting tasks and schedules keep their current template versions."
        scope.change(.recipe, base: base, fields: fields, outcome: "saved", title: "Save template", detail: detail, saved: { _ in close() })
    }
}

private func utcDate(_ text: String) -> Date? {
    let format = ISO8601DateFormatter()
    guard let date = format.date(from: text), format.string(from: date) == text else { return nil }
    return date
}

private func scheduleTime(_ value: J) -> String {
    guard !value.isNull else { return "Not set" }
    return value.localTime
}

private func localScheduleTime(_ date: Date, in zone: TimeZone) -> String {
    let formatter = DateFormatter()
    formatter.timeZone = zone
    formatter.setLocalizedDateFormatFromTemplate("EEEyMMMdjmmss")
    let local = formatter.string(from: date)
    formatter.dateFormat = "ZZZZ"
    return "\(local) (\(formatter.string(from: date)))"
}

private struct LocalDraftStart: Equatable {
    let zone: TimeZone
    var wall: Date
    var choice: Date?

    init(instant: Date, zone: TimeZone, existing: Bool) {
        self.zone = zone
        wall = instant.addingTimeInterval(TimeInterval(zone.secondsFromGMT(for: instant)))
        choice = existing ? instant : nil
    }

    static func suggested() -> LocalDraftStart {
        let nextHour = Date().addingTimeInterval(3600).timeIntervalSince1970
        return LocalDraftStart(instant: Date(timeIntervalSince1970: floor(nextHour / 60) * 60),
                               zone: .current, existing: false)
    }

    // The picker uses a fixed clock so it can express skipped times without normalizing them.
    // Try the offsets on both sides of the day, keeping only exact round trips.
    var matches: [Date] {
        let offsets = Set([-86400.0, 0, 86400].map { zone.secondsFromGMT(for: wall.addingTimeInterval($0)) })
        return offsets.compactMap { offset -> Date? in
            let candidate = wall.addingTimeInterval(-TimeInterval(offset))
            return zone.secondsFromGMT(for: candidate) == offset ? candidate : nil
        }.sorted()
    }

    var instant: Date? {
        let candidates = matches
        if candidates.count == 1 { return candidates.first }
        guard let choice, candidates.contains(choice) else { return nil }
        return choice
    }
}

private struct LocalDraftPicker: View {
    @Binding var start: LocalDraftStart
    @Environment(\.timeZone) private var localZone

    private var second: Int {
        let elapsed = start.wall.timeIntervalSince1970
        return Int(elapsed - floor(elapsed / 60) * 60)
    }

    private var seconds: Binding<Int> {
        Binding(get: { second }, set: { value in
            let delta = TimeInterval(value - second)
            start.wall.addTimeInterval(delta)
            start.choice = nil
        })
    }

    private func wall(_ calendar: Calendar, editingDate: Bool) -> Binding<Date> {
        Binding(get: { start.wall }, set: { value in
            let date = editingDate ? value : start.wall
            let clock = editingDate ? start.wall : value
            guard let updated = calendar.date(bySettingHour: calendar.component(.hour, from: clock),
                minute: calendar.component(.minute, from: clock), second: second, of: date, matchingPolicy: .strict)
            else { return }
            if updated != start.wall {
                start.wall = updated
                start.choice = nil
            }
        })
    }

    private func pickerCalendar(in zone: TimeZone) -> Calendar {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = zone
        return calendar
    }

    var body: some View {
        Text("First draft time · \(start.zone.identifier)").font(.headline)
        if localZone.identifier != start.zone.identifier {
            Text("Your Mac now uses \(localZone.identifier). This editor keeps \(start.zone.identifier) until you reopen it.")
        }
        if let fixed = TimeZone(secondsFromGMT: 0) {
            let calendar = pickerCalendar(in: fixed)
            VStack(alignment: .leading) {
                DatePicker("Local start date", selection: wall(calendar, editingDate: true), displayedComponents: .date)
                    .datePickerStyle(.graphical)
                DatePicker("Local start time", selection: wall(calendar, editingDate: false), displayedComponents: .hourAndMinute)
                Stepper("Seconds · \(second)", value: seconds, in: 0...59)
            }.environment(\.timeZone, fixed).environment(\.calendar, calendar)
        }
        let matches = start.matches
        if matches.isEmpty {
            Text("The clock skips this local time. Choose another time or date.")
        } else if matches.count > 1 {
            Text(start.choice == nil ? "The clock shows this time twice. Choose which one to use." :
                "The clock shows this time twice. Check the selected occurrence and offset.")
            Picker("Repeated time", selection: $start.choice) {
                Text("Choose an occurrence").tag(Date?.none)
                ForEach(matches, id: \.self) { date in
                    Text("\(date == matches.first ? "First" : "Second") · \(localScheduleTime(date, in: start.zone))")
                        .tag(Optional(date))
                }
            }
        }
        if let instant = start.instant {
            noteText("Starts from \(localScheduleTime(instant, in: start.zone))")
        }
    }
}

private struct DraftTimes {
    let anchor: Date
    let interval: TimeInterval
    private let lowerBound: Date

    init?(schedule: J, anchor: Date, cadence: String) {
        self.anchor = anchor
        switch cadence {
        case "daily": interval = 86400
        case "weekly": interval = 604800
        default: return nil
        }
        // An edit must follow the last draft and may not move the next draft
        // earlier than the time already stored for an enabled schedule.
        var lower = Date.distantPast
        if !schedule["last_fire"].isNull {
            guard let last = utcDate(schedule["last_fire"]["scheduled_for_utc"].text) else { return nil }
            lower = last
        }
        if schedule["paused"] == false {
            guard let next = utcDate(schedule["next_fire_utc"].text) else { return nil }
            lower = max(lower, next.addingTimeInterval(-1))
        }
        lowerBound = lower
    }

    func next(after now: Date) -> (first: Date, second: Date) {
        let elapsed = max(now, lowerBound).timeIntervalSince(anchor)
        let first = anchor.addingTimeInterval(elapsed < 0 ? 0 : (floor(elapsed / interval) + 1) * interval)
        return (first, first.addingTimeInterval(interval))
    }

    func summary(in zone: TimeZone, after now: Date) -> String {
        let (first, second) = next(after: now)
        var lines = [localScheduleTime(first, in: zone), localScheduleTime(second, in: zone)]
        let startOffset = zone.secondsFromGMT(for: anchor)
        let firstOffset = zone.secondsFromGMT(for: first)
        let secondOffset = zone.secondsFromGMT(for: second)
        if firstOffset != secondOffset {
            lines.append("The clock changes between these drafts. Local time shifts by \(abs(secondOffset - firstOffset) / 60) minutes.")
        } else if startOffset != firstOffset {
            lines.append("The clock has changed since the start. Both local times differ from the start by \(abs(firstOffset - startOffset) / 60) minutes.")
        } else if let change = zone.nextDaylightSavingTimeTransition(after: second) {
            let shifted = next(after: change.addingTimeInterval(-1)).first
            lines.append("After the next clock change · \(localScheduleTime(shifted, in: zone))")
        }
        return lines.joined(separator: "\n")
    }
}

private struct DraftPreview: View {
    let times: DraftTimes
    let zone: TimeZone
    let paused: Bool

    var body: some View {
        let previous = times.next(after: Date()).first.addingTimeInterval(-times.interval)
        TimelineView(.periodic(from: previous, by: times.interval)) { _ in
            VStack(alignment: .leading, spacing: 5) {
                Text(paused ? "Next two draft times if enabled now" : "Next two draft times").font(.headline)
                Text("\(zone.identifier) · every \(times.interval == 86400 ? 24 : 168) hours")
                noteText(times.summary(in: zone, after: Date()))
                StudioDisclosure("UTC start and daylight saving") {
                    noteText(ISO8601DateFormatter().string(from: times.anchor))
                    Text("The interval stays fixed. A clock change can move a draft to a different local time or day.")
                }
            }
        }
    }
}

extension J {
    var draftSchedule: Bool {
        versioned && self["mode"] == "create_draft" && (self["paused"] == true || self["paused"] == false)
            && self["execution_intake_enabled"] == false && fields["active_authorization_id"] == J.null
            && fields["authorization"] == J.null && self["recipe_revision_id"].identifier
            && self["cadence"].oneOf("daily", "weekly")
    }
}

private extension J {
    var scheduleLabel: String {
        let status = self["archived"].flag ? "Archived" : self["paused"].flag ? "Paused" : draftSchedule ? "Enabled" : "Blocked"
        return "\(self["name"].text) · \(status) · \(self["cadence"].words)"
    }
    var scheduleDetail: String {
        "\(self["recipe_name"].text) · revision \(self["recipe_revision_id"].text)\n\(self["cadence"].words.capitalized) from \(scheduleTime(self["anchor_utc"]))"
    }
    var savedTimes: DraftTimes? {
        guard let anchor = utcDate(self["anchor_utc"].text) else { return nil }
        return DraftTimes(schedule: self, anchor: anchor, cadence: self["cadence"].text)
    }
}

@MainActor
private struct DraftSchedules: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    @Binding var editing: J?
    let discard: () -> Void
    @Binding var selection: String
    let openRecipes: (Bool) -> Void
    @State private var requested = Set<String>()
    @State private var selectedID: String?

    var body: some View {
        let recipes = scope.rows("task_recipes")
        let available = recipes.filter { scope.canCreate($0) }
        let items = scope.rows("recipe_schedules")
        let currentID = selectedID ?? items.first?.id
        let selected = items.first { $0.id == currentID }
        LibrarySplit {
            Text("Schedules").font(studio.title).accessibilityAddTraits(.isHeader)
            if !available.isEmpty {
                Button {
                    guard scope.current, scope.canAddTask, editing == nil else { return }
                    selection = available.count == 1 ? available[0].revisionID : ""
                    editing = .null
                } label: {
                    Label("New draft schedule", systemImage: "plus")
                }.desktopAction(items.isEmpty ? .primary : .secondary).disabled(editing != nil)
            }
            LazyVStack(alignment: .leading, spacing: studio.rowGap) {
                ForEach(items, id: \.id) { item in
                    let mode = item.draftSchedule ? "Draft only" : "Legacy · Automatic starts blocked"
                    LibraryRow(title: item.scheduleLabel, subtitle: mode, selected: item.id == (editing ?? selected)?.id) {
                        guard scope.current, editing == nil else { return }
                        selectedID = item.id
                    }
                }
            }.disabled(editing != nil)
        } detail: {
            if let base = editing {
                ScheduleEditor(scope: scope, base: base, selectedRecipe: selection, discard: discard) { editing = nil }
            } else {
                AutomationScroll(separateCards: true) {
                    if let selected {
                        schedule(selected)
                    } else if items.isEmpty {
                        Label("No schedules yet", systemImage: "calendar").font(.headline)
                        if !available.isEmpty {
                            Text("Choose New draft schedule to pick a template and time. New schedules start paused.")
                        }
                    } else {
                        Text("Choose a schedule to see its settings and history.")
                    }
                    if !scope.canAddTask {
                        RecipeSetupLink(scope: scope)
                    } else if available.isEmpty {
                        let create = recipes.isEmpty
                        Label("A schedule needs a task template", systemImage: "doc.on.doc").font(.headline)
                        Text(create ? "Save a template, then choose Schedule drafts." :
                             "No active template matches the current project settings. Update a template or create one, then choose Schedule drafts.")
                        Button(create ? "New template" : "Review templates") { openRecipes(create) }
                            .desktopAction(.primary)
                    }
                }.id(selected?.id)
            }
        }
        .onChange(of: scope.lessonGeneration) { _ in selectedID = nil }
    }

    @ViewBuilder private func schedule(_ item: J) -> some View {
        Text(verbatim: item.scheduleLabel).font(studio.title).accessibilityAddTraits(.isHeader)
        if item.draftSchedule {
            StudioBadge("Draft only")
            Text("Schedules create drafts. Review each draft’s starting branch in Workspace setup before queueing. If the service is off, missed drafts are skipped.")
                .foregroundColor(studio.muted)
        } else {
            StudioBadge("Legacy schedule", .pending)
            Text("Automatic starts from schedules are retired. You can’t edit, enable or convert this schedule. Create a draft schedule instead.")
            noteText("Original mode · \(item["mode"].words) · \(item["recipe_preset"].words)")
        }
        noteText("\(item["recipe_name"].text) · from \(scheduleTime(item["anchor_utc"]))")
        StudioDisclosure("Schedule details") {
            noteText(item.scheduleDetail)
            noteText("UTC start · \(item["anchor_utc"].text)")
            if !item["next_fire_utc"].isNull {
                noteText("Next scheduled time · \(scheduleTime(item["next_fire_utc"]))")
                noteText("UTC · \(item["next_fire_utc"].text)").font(.caption)
            }
        }
        if item.draftSchedule && !item["archived"].flag {
            if let times = item.savedTimes {
                DraftPreview(times: times, zone: .current, paused: item["paused"].flag)
            } else {
                Text("The saved times are incomplete. Refresh and review the schedule.")
            }
        }
        if !item["last_fire"].isNull { lastFire(item["last_fire"]) }
        if !item["authorization"].isNull { HistoricalGrant(schedule: item) }
        controls(item)
        occurrences(item)
    }

    @ViewBuilder private func lastFire(_ fire: J) -> some View {
        noteText("Last scheduled time · \(fire["outcome"].words) · \(scheduleTime(fire["scheduled_for_utc"]))")
        if !fire["reason"].isNull { noteText(fire.scheduleReason) }
        if (fire["missed_count"].number ?? 0) > 0 {
            noteText("\(fire["missed_count"].digits) missed · \(fire["missed_first_utc"].localTime) to \(fire["missed_last_utc"].localTime)")
        }
    }

    private func eligible(_ item: J) -> Bool {
        guard scope.canAddTask, item.draftSchedule, item["recipe_archived"] == false, item["recipe_config_revision_id"].identifier,
              item.savedTimes != nil else { return false }
        if item["recipe_family"] == "single_agent" {
            return item["recipe_preset"] == "single_agent" && scope.execution.singleAgentReady && scope.execution.readyWriters.contains {
                $0["execution_config_revision_id"] == item["recipe_config_revision_id"] &&
                    $0["profile_revision_id"] == item["recipe_profile_revision_id"]
            }
        }
        return item["recipe_family"] == "trip" && scope.execution.tripReady && item["recipe_config_revision_id"] == scope.tripConfig &&
            scope.profiles.contains { $0["revision_id"] == item["recipe_profile_revision_id"] }
    }

    @ViewBuilder private func controls(_ item: J) -> some View {
        if scope.canAddTask && item.draftSchedule && !item["archived"].flag && !eligible(item) && item.savedTimes != nil {
            if item["recipe_family"] == "trip" && item["recipe_archived"] == false {
                Text("Update the template to use this project’s TRIP team. Then edit this schedule and choose the updated version.")
                    .foregroundColor(studio.colors.bad)
                Button("Project setup") { scope.model.openProjectSetup() }.desktopAction(.navigation)
            } else if item["recipe_archived"].flag {
                Text("The template is archived. Edit the schedule and choose an active template version.")
            } else {
                Text("The saved agent or settings are unavailable. Verify the agent in Project setup, then choose a current template version.")
            }
        }
        if item["paused"] == false && item["archived"] == false {
            Text(item.draftSchedule ? "Pausing keeps existing drafts. Current work continues." : "Automatic starts are blocked. Pausing leaves current work alone.")
        }
        HStack {
            Button("Edit") {
                guard scope.current, editing == nil, item.draftSchedule else { return }
                selectedID = item.id
                editing = item
            }.desktopAction(.secondary).disabled(!item.draftSchedule)
                .accessibilityLabel("Edit schedule \(item.scheduleLabel)")
            if item["paused"] == false {
                Button(item.draftSchedule ? "Pause future drafts…" : "Pause schedule…") {
                    scope.change(.schedule, base: item, fields: ["kind": "pause_recipe_schedule"], outcome: "paused",
                                 title: "Pause schedule", detail: (item.draftSchedule ? "Pause future drafts." : "Stop future starts.")
                                     + " Existing drafts stay and current work continues.\n\(item.scheduleDetail)")
                }.desktopAction(.secondary)
            } else if item.draftSchedule {
                let title = item["last_fire"].isNull ? "Enable schedule" : "Resume schedule"
                Button(title + "…") {
                    guard eligible(item), let times = item.savedTimes else { return }
                    let detail = "Create drafts only. No agent will start.\n\(item.scheduleDetail)\n"
                        + "Next two times if enabled now · \(TimeZone.current.identifier)\n\(times.summary(in: .current, after: Date()))"
                    scope.change(.schedule, base: item, fields: ["kind": "resume_recipe_schedule"], outcome: "enabled",
                                 title: title, detail: detail)
                }.desktopAction(.primary).disabled(!eligible(item)).accessibilityLabel("\(title) for \(item.scheduleLabel)")
            }
            Button("Archive schedule…") {
                scope.change(.schedule, base: item, fields: ["kind": "archive_recipe_schedule"], outcome: "archived",
                             title: "Archive schedule", detail: (item.draftSchedule ? "Stop future drafts." : "Stop future starts.")
                                 + " Existing tasks and history stay. Current work continues.\n\(item.scheduleDetail)")
            }.desktopAction(.destructive).accessibilityLabel("Archive schedule \(item.scheduleLabel)")
        }.disabled(!scope.editable(item, .schedule))
    }

    @ViewBuilder private func occurrences(_ item: J) -> some View {
        let history = item["occurrences"].items
        if history.isEmpty {
            Text("No schedule history yet.").foregroundColor(studio.muted)
        } else {
            StudioDisclosure("Schedule history · \(history.count) most recent") {
                ForEach(history, id: \.id) { fire in
                    Divider()
                    Occurrence(scope: scope, schedule: item, fire: fire, requested: $requested)
                }
            }
        }
    }
}

@MainActor
private struct ScheduleEditor: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    let base: J
    let discard: () -> Void
    let close: () -> Void
    @State private var name: String
    @State private var revision: String
    @State private var cadence: String
    @State private var start: LocalDraftStart?

    init(scope: AutomationScope, base: J, selectedRecipe: String, discard: @escaping () -> Void, close: @escaping () -> Void) {
        self.scope = scope
        self.base = base
        self.discard = discard
        self.close = close
        _name = State(initialValue: base["name"].text)
        _revision = State(initialValue: base.isNull ? selectedRecipe : base["recipe_revision_id"].text)
        _cadence = State(initialValue: base.isNull ? "daily" : base["cadence"].text)
        let original = utcDate(base["anchor_utc"].text).map { LocalDraftStart(instant: $0, zone: .current, existing: true) }
        _start = State(initialValue: base.isNull ? LocalDraftStart.suggested() : original)
    }

    private var available: [J] { scope.rows("task_recipes").filter { scope.canCreate($0) } }
    private var recipe: J { available.first { $0.revisionID == revision } ?? .null }
    private var enabled: Bool { !base.isNull && base["paused"] == false }
    private var times: DraftTimes? {
        guard let anchor = start?.instant else { return nil }
        return DraftTimes(schedule: base, anchor: anchor, cadence: cadence)
    }
    private var issue: String? {
        if !scope.editable(base, .schedule) || (!base.isNull && !base.draftSchedule) {
            return "This schedule changed. Copy your edits and reopen it."
        }
        if scope.project["archived"].flag { return "This project is archived. You can’t save schedule changes here." }
        if available.isEmpty { return "Save a template with the current team or agent settings first." }
        if name.trimmed.isEmpty || name.unicodeScalars.count > 100 { return "Enter a schedule name of up to 100 characters." }
        if recipe.isNull { return "Choose a current template version." }
        if !["daily", "weekly"].contains(cadence) { return "Choose Daily or Weekly." }
        if start?.instant == nil { return "Choose a valid first draft time." }
        if times == nil { return "The stored schedule times are incomplete. Refresh and reopen this schedule." }
        if scope.model.pending != nil { return "Choose “Check request status” before saving this schedule." }
        return nil
    }

    var body: some View {
        AutomationScroll {
            HStack {
                Text(base.isNull ? "New draft schedule" : "Edit draft schedule").font(studio.title).accessibilityAddTraits(.isHeader)
                Spacer()
                StudioBadge(enabled ? "Enabled" : "Paused", enabled ? .success : .pending)
            }
            Text(enabled ? "Saving keeps this schedule enabled. The next draft can move later."
                 : "This schedule will be saved paused. Enable it separately when you’re ready.")
            Label("No agent starts when a draft is created. Review the draft before queueing it.", systemImage: "doc.text")
            Text("Schedule name").fontWeight(.semibold)
            TextField("Schedule name", text: $name)
            Picker("Template version", selection: $revision) {
                Text("Choose a version").tag("")
                if !revision.isEmpty && recipe.isNull { Text("Unavailable · choose a current version").tag(revision).disabled(true) }
                ForEach(available, id: \.id) { item in
                    Text(verbatim: "\(item.revisionLabel) · \(item.workflowName)").tag(item.revisionID)
                }
            }
            Picker("Repeat", selection: $cadence) {
                if !["daily", "weekly"].contains(cadence) { Text("Choose a repeat interval").tag(cadence).disabled(true) }
                Text("Daily · 24 hours").tag("daily")
                Text("Weekly · 168 hours").tag("weekly")
            }
            Divider()
            if let binding = Binding($start) {
                LocalDraftPicker(start: binding)
                if let times {
                    DraftPreview(times: times, zone: binding.wrappedValue.zone, paused: !enabled)
                }
            } else {
                Text("The saved start time is invalid. Choose a replacement before saving.")
                Button("Choose new start time") { start = .suggested() }
            }
        }
        Divider()
        if let issue { Label(issue, systemImage: "info.circle").font(.callout).foregroundColor(studio.colors.warning) }
        HStack {
            Button("Discard edits…", action: discard)
                .desktopAction(.secondary).keyboardShortcut(.cancelAction)
            Spacer()
            Button(enabled ? "Save enabled schedule…" : "Save paused schedule…", action: save)
                .desktopAction(.primary).disabled(issue != nil)
        }
        .protectEdits(scope.model, name: "schedule", value: [name, revision, cadence,
            start.map { String($0.wall.timeIntervalSince1970) } ?? "",
            start.flatMap { $0.choice }.map { String($0.timeIntervalSince1970) } ?? ""])
    }

    private func save() {
        guard issue == nil, let start, let times else { scope.model.showError(DesktopError.stale.localizedDescription); return }
        let original = base["anchor_utc"].text
        let anchor = utcDate(original) == times.anchor ? original : ISO8601DateFormatter().string(from: times.anchor)
        guard utcDate(anchor) == times.anchor else {
            scope.model.showError("The start time can’t be saved exactly. Choose another date or time.")
            return
        }
        let fields: J = ["kind": "upsert_recipe_schedule", "name": .string(name), "recipe_revision_id": .string(revision),
                         "cadence": .string(cadence), "anchor_utc": .string(anchor)]
        let effect = enabled ? "Keep creating recurring drafts. Recalculate the next future time." : "Keep paused. Times below assume you enable it now."
        let detail = "\(effect)\n\(name) · \(cadence) · \(start.zone.identifier)\n\(times.summary(in: start.zone, after: Date()))"
            + "\nStart · \(localScheduleTime(times.anchor, in: start.zone)) · \(anchor)\n\(recipe.revisionLabel) · \(revision)\n\(recipe.pins)"
        scope.change(.schedule, base: base, fields: fields, outcome: enabled ? "enabled" : "paused",
                     title: enabled ? "Save enabled schedule" : "Save paused schedule", detail: detail, saved: { _ in close() })
    }
}

private struct HistoricalGrant: View {
    let schedule: J

    var body: some View {
        let grant = schedule["authorization"], scope = grant["scope"]
        Text("Previous automatic-run permission · \(grant["reserved_occurrences"].digits) reserved of \(grant["max_occurrences"].digits) · \(grant["remaining_occurrences"].digits) unused")
        Text("Original limits · \(grant["max_invocations_per_occurrence"].digits) invocations per occurrence · \(grant["max_runtime_seconds"].digits) seconds runtime · \(grant["start_window_seconds"].digits) seconds to start")
        if !grant["revoked_at"].isNull { noteText("Revoked \(grant["revoked_at"].localTime)") }
        if !grant["restore_invalidated_at"].isNull { noteText("Invalidated by restore \(grant["restore_invalidated_at"].localTime)") }
        Text("Unused allowances cannot be spent.")
        StudioDisclosure("Original permissions and settings") {
            noteText("Grant \(grant.id) · \(grant["created_at"].localTime)\nScope \(grant["scope_hash"].text)")
            if scope["project_id"] == schedule["project_id"], scope["schedule_id"] == schedule["id"],
               scope["recipe_revision_id"] == schedule["recipe_revision_id"], grant["id"] == schedule["active_authorization_id"] {
                noteText("\(scope["cadence"].words) · \(scope["anchor_utc"].localTime) · \(scope["preset"].words)")
                noteText(evidenceText(scope["recipe"]))
                noteText("Checks · \(scope["check_ids"].stringList)\n\(scope["check_execution_policy"].words)\n\(scope["deadline_stop_policy"].words)")
                if scope["schema"] == 2 {
                    noteText("\(scope["workspace_mode"].words) · \(scope["max_repair_attempts"].digits) repairs\n\(scope["writer_resume_policy"].words)\n\(scope["human_request_changes_policy"].words)")
                }
                StudioDisclosure("Original access checks") { noteText(evidenceText(scope["admission"])) }
                if !scope["reviewer_admission"].isNull {
                    StudioDisclosure("Original reviewer") { noteText(evidenceText(scope["reviewer_admission"])) }
                }
                let preview = scope["knowledge"]
                if let block = try? checkedAttachment(preview, selection: .array(preview["items"].items.map { $0["selection"] })) {
                    Attachment(preview: preview, block: block)
                } else {
                    Text("Argus Prime couldn’t verify the saved notes for this run.")
                }
            } else {
                Text("Argus Prime couldn’t match this permission to the schedule shown.")
            }
        }.font(.callout)
    }
}

@MainActor
private struct Occurrence: View {
    @Environment(\.studio) private var studio
    let scope: AutomationScope
    let schedule, fire: J
    @Binding var requested: Set<String>

    private var stopping: Bool {
        requested.contains(fire.id) || !fire["stop_requested_at"].isNull || fire["outcome"] == "stop_requested"
    }
    private var active: Bool {
        ["waiting", "reserved", "running", "stop_requested", "recovery_required"].contains(fire["outcome"].text)
    }
    private var reserved: Bool { fire["allowance_reserved"].flag || fire["allowance_reserved"] == 1 }
    private var task: J { scope.rows("tasks").first { $0["id"] == fire["task_id"] } ?? .null }
    private var recoveries: [J] {
        guard fire["attempt_id"].identifier, task["active_attempt"]["id"] == fire["attempt_id"] else { return [] }
        return scope.state["attention"].items.map { $0["target"] }.filter {
            $0["kind"] == "recovery_record" && $0["project_id"] == scope.project["id"]
                && $0["task_id"] == fire["task_id"] && $0["attempt_id"] == fire["attempt_id"]
                && $0["recovery_id"].identifier
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            noteText("\(scheduleTime(fire["scheduled_for_utc"])) · \(fire["outcome"].words)").font(studio.body.weight(.semibold))
            noteText("Occurrence \(fire.id) · \(fire["invocations_spent"].digits) invocations · \(reserved ? "allowance reserved" : "no reservation")")
            if !fire["runtime_deadline_utc"].isNull {
                noteText("Run time limit · \(scheduleTime(fire["runtime_deadline_utc"]))")
            }
            if !fire["reason"].isNull { noteText(fire.scheduleReason) }
            if !fire["attempt_id"].isNull { noteText("Recorded attempt \(fire["attempt_id"].text)") }
            if fire["task_id"].identifier {
                if task.isNull {
                    Text("The recorded task is unavailable in this project.")
                } else {
                    Text(verbatim: task.prioritySummary).font(studio.secondary).foregroundColor(studio.muted)
                    Button("Open task · \(task["title"].text)") {
                        guard scope.current else { scope.model.showError(DesktopError.stale.localizedDescription); return }
                        scope.model.openOverview(.tickets, revision: scope.state["revision"].text, project: scope.project.id, task: task.id)
                    }
                }
            }
            if fire["outcome"] == "recovery_required" {
                Text("We don’t know whether this run finished. Review the run and check Decisions for recovery options.")
                ForEach(recoveries.indices, id: \.self) { index in
                    let target = recoveries[index]
                    Button("Review recovery in Decisions · \(target["recovery_id"].text)") {
                        scope.model.navigate(.decisions, target: target)
                    }
                }
            }
            if active && stopping {
                Text("Stop requested. Wait for Argus Prime to confirm the run has stopped.")
                if !fire["stop_reason"].isNull { noteText(fire["stop_reason"].text) }
            } else if active {
                Text("Pausing the schedule leaves this run active.")
                if let command = stopCommand {
                    Button("Stop current run…") { stop(command) }.desktopAction(.destructive).disabled(scope.model.pending != nil)
                        .accessibilityLabel("Stop current run for \(schedule["name"].text) at \(fire["scheduled_for_utc"].localTime)")
                } else {
                    noteText(fire["stop_intent_reason"].text.isEmpty ? "No exact stop target. Refresh and inspect recovery." : fire["stop_intent_reason"].text)
                }
            } else if !fire["stop_requested_at"].isNull {
                noteText("Stop requested \(fire["stop_requested_at"].localTime) · \(fire["stop_reason"].text)")
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private var stopCommand: J? {
        guard active, !stopping, reserved, schedule.versioned, fire["id"].identifier, fire["authorization_id"].identifier,
              schedule["project_id"] == scope.project["id"], schedule["occurrences"].items.contains(fire) else { return nil }
        if fire.fields["stop_intent_available"] != nil || fire.fields["stop_intent"] != nil {
            let intent: J = ["project_id": scope.project["id"], "schedule_id": schedule["id"],
                "expected_version": schedule["version"], "occurrence_id": fire["id"], "authorization_id": fire["authorization_id"]]
            guard fire["stop_intent_available"] == true, fire["stop_intent"] == intent,
                  fire.fields["stop_requested_at"] == J.null else { return nil }
            return ["kind": "request_recipe_schedule_occurrence_stop", "intent": intent]
        }
        let binding = fire["stop_binding"], process = binding["process"]
        guard binding["occurrence_id"] == fire["id"], binding["authorization_id"] == fire["authorization_id"],
              binding["attempt_id"] == fire["attempt_id"], binding["attempt_id"].identifier,
              binding["session_id"].identifier, binding["role_generation_id"].identifier, binding["transcript_epoch"].identifier,
              binding.fields["resume_invocation_id"] != nil,
              binding["resume_invocation_id"].isNull || binding["resume_invocation_id"].identifier,
              (process["pid"].number ?? 0) > 0, (process["process_group_id"].number ?? 0) > 0,
              !process["native_start_marker"].text.trimmed.isEmpty, !process["observed_started_at"].text.isEmpty else { return nil }
        return ["kind": "stop_recipe_schedule_occurrence", "project_id": scope.project["id"], "schedule_id": schedule["id"],
                "expected_version": schedule["version"], "binding": binding]
    }

    private func stop(_ command: J) {
        guard scope.current, stopCommand == command else { scope.model.showError(DesktopError.stale.localizedDescription); return }
        var body = command
        body["operation_id"] = .string(UUID().uuidString)
        let binding = command["binding"]
        var detail = "\(schedule.scheduleLabel) · \(schedule.id) · version \(schedule["version"].digits)\n"
            + "Occurrence \(fire.id) · \(fire["scheduled_for_utc"].localTime)\nGrant \(fire["authorization_id"].text)"
        if !binding.isNull {
            detail += "\nSession \(binding["session_id"].text) · generation \(binding["role_generation_id"].text)"
                + "\nEpoch \(binding["transcript_epoch"].text) · process \(binding["process"]["pid"].digits)"
        }
        scope.submit(body, "Stop current run", detail + "\nStop this run only. Wait for confirmation before making another change.") { _ in
            requested.insert(fire.id)
        }
    }
}
