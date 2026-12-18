import Foundation
import SwiftUI

@MainActor
struct AutomationView: View {
    @ObservedObject var model: DesktopModel

    var body: some View {
        if model.project.isNull {
            Text("Choose a project above to manage notes, profile sets, recipes and schedules.")
        } else {
            AutomationWorkspace(scope: AutomationScope(model))
                .id([model.identity?.instanceKey ?? "", model.identity?.incarnation ?? "", model.projectID])
        }
    }
}

@MainActor
private struct AutomationScope {
    let model: DesktopModel
    let identity: DesktopIdentity?
    let state, project, task: J

    init(_ model: DesktopModel) {
        self.model = model
        identity = model.identity
        state = model.state
        project = model.project
        task = model.task
    }

    var current: Bool {
        model.page == .automation && model.identity == identity && model.projectID == project.id
            && model.taskID == task.id && model.state["revision"] == state["revision"]
            && model.project == project && model.task == task
    }

    var tripConfig: J { project["trip"]["active_config_revision_id"] }
    var ready: Bool { project["trip"]["readiness"] == "ready" && !tripConfig.text.isEmpty }

    func rows(_ key: String) -> [J] {
        state[key].items.filter { $0["project_id"] == project["id"] }
    }

    func submit(_ body: J, _ title: String, _ detail: String, path: String = "/api/command",
                success: ((J) -> Void)? = nil) {
        guard current else { model.showError(DesktopError.stale.localizedDescription); return }
        if path == "/api/knowledge/command" && !fitsKnowledgeRequest(body) {
            model.showError("This request exceeds 32 KiB. Shorten the statement or remove some sources.")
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
    let scope: AutomationScope
    @State private var section = "Project knowledge"
    @State private var note: ProjectNoteEdit?
    @State private var editing: J?
    @State private var destination: String?

    private var tab: Binding<String> {
        Binding(get: { section }, set: { next in
            if next != section { leaveEditor(for: next) }
        })
    }

    private func leaveEditor(for next: String) {
        // The shared discard prompt covers every tracked edit. Closing a record
        // inside Automation must leave the project note open.
        if editing != nil && note?.dirty == true {
            destination = next
            return
        }
        guard editing == nil || scope.model.canDiscardEdits() else { return }
        editing = nil
        section = next
    }

    private func discardRecord() { leaveEditor(for: section) }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Picker("Automation section", selection: tab) {
                ForEach(["Project knowledge", "Ticket notes", "Profile sets", "Recipes", "Schedules"], id: \.self) {
                    Text($0).tag($0)
                }
            }.pickerStyle(.segmented).labelsHidden().accessibilityLabel("Automation section")
            if scope.model.pending != nil {
                Text("Check request status and review the saved result before sending another change.")
            }
            if section != "Project knowledge", note?.dirty == true {
                Text("Your unsaved note is open in Project knowledge.").font(.callout)
            }
            switch section {
            case "Project knowledge": ProjectNotes(scope: scope, draft: $note)
            case "Ticket notes":
                AutomationScroll {
                    if scope.task.isNull || scope.task["project_id"] != scope.project["id"] {
                        Text("Choose a ticket above to review its notes and saved attachments.")
                    } else {
                        TaskNotes(scope: scope).id([scope.task.id, scope.task["version"].digits,
                                                   scope.task["knowledge"]["preparation"]["version"].digits])
                    }
                }
            case "Profile sets": ProfileSets(scope: scope, editing: $editing, discard: discardRecord)
            case "Recipes": Recipes(scope: scope, editing: $editing, discard: discardRecord)
            default: DraftSchedules(scope: scope, editing: $editing, discard: discardRecord)
            }
        }.padding(16)
        .protectEdits(scope.model, name: "project note", when: note?.dirty == true)
        .alert("Discard edits in \(section)?", isPresented: Binding(
            get: { destination != nil }, set: { if !$0 { destination = nil } }
        ), presenting: destination) { next in
            Button("Keep editing", role: .cancel) {}
            Button("Discard edits", role: .destructive) {
                guard scope.current, !scope.model.busy, !scope.model.readOnly else { return }
                editing = nil
                section = next
            }
        } message: { _ in
            Text("Only this editor will close. Your note will stay open in Project knowledge.")
        }
    }
}

private struct AutomationScroll<Content: View>: View {
    @ViewBuilder let content: () -> Content

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14, content: content)
                .frame(maxWidth: .infinity, alignment: .leading).padding(.trailing, 8)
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
            .overlay(RoundedRectangle(cornerRadius: 4).stroke(Color.secondary.opacity(0.35)))
    }
}

@MainActor
private struct AutomationRead<Content: View>: View {
    let scope: AutomationScope
    let key: J
    let load: @MainActor () async throws -> J
    @ViewBuilder let content: (J) -> Content
    @State private var completed: J = .null
    @State private var result: J = .null
    @State private var failure = ""
    @State private var retry = 0

    var body: some View {
        let request: J = [scope.state["revision"], scope.project["id"], scope.task["id"], key, .int(Int64(retry))]
        VStack(alignment: .leading, spacing: 8) {
            if completed != request {
                ProgressView("Loading…").controlSize(.small)
            } else if !failure.isEmpty {
                VStack(alignment: .leading) {
                    Text(failure)
                    Button("Reload") { retry += 1 }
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
    let scope: AutomationScope
    let approvedOnly: Bool
    let open: (J, J) -> Void
    @State private var query = ""
    @State private var drafts = true
    @State private var archived = false
    @State private var cursors: [J] = []
    @State private var searchText = ""
    @State private var refresh = 0

    private var filter: J {
        ["query": .string(searchText), "include_drafts": .bool(!approvedOnly && drafts),
         "include_archived": .bool(!approvedOnly && archived), "after_entry_id": cursors.last ?? .null, "limit": 50]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                TextField("Search title, statement or tags", text: $query)
                    .onSubmit { if query.utf8.count <= 512 { search() } }
                Button("Search", action: search).disabled(query.utf8.count > 512)
                if !approvedOnly {
                    Toggle("Drafts", isOn: $drafts).onChange(of: drafts) { _ in cursors = [] }
                    Toggle("Archived", isOn: $archived).onChange(of: archived) { _ in cursors = [] }
                }
            }
            if query.utf8.count > 512 {
                Text("Limit the search to 512 bytes.")
            } else if query == searchText {
                AutomationRead(scope: scope, key: [filter, .int(Int64(refresh))], load: page) { hits in
                    if hits.items.isEmpty { Text("No matching notes.") }
                    ForEach(hits.items, id: \.idForSearch) { hit in
                        HStack {
                            Text(verbatim: hit["title"].text).lineLimit(2)
                            Spacer()
                            if !hit["entry"]["archived_at"].isNull { Text("Archived") }
                            Text(hit["revision_id"] == hit["entry"]["latest_draft_id"] ? "Draft" : "Approved")
                                .foregroundColor(.secondary)
                            Button("Review") { open(hit["entry"], hit["revision_id"]) }
                                .accessibilityLabel("Review \(hit["title"].text)")
                        }
                    }
                    HStack {
                        if !cursors.isEmpty { Button("Previous notes") { cursors.removeLast() } }
                        if hits.items.count == 50, let last = hits.items.last {
                            Button("Next notes") { cursors.append(last["entry"]["id"]) }
                        }
                    }
                }
            }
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
        case "user_assertion": return "Your statement"
        case "repository": return "Committed file · \(self["path"].text)"
        case "historical": return self["source"]["kind"] == "task" ? "Ticket" : self["source"]["kind"].words.capitalized
        case "conversation": return "Confirmed conversation messages · \(self["source"]["messages"].items.count)"
        case "finding": return "Finding · \(self["field"].words)"
        default: return "Unsupported source"
        }
    }

    var selectorLabel: String {
        let source = self["source"], parent = self["parent"]
        switch self["kind"].text {
        case "user_assertion": return "Your statement"
        case "repository": return "Committed file \(self["path"].text) · \(self["commit"].text)"
        case "historical":
            let label = source["kind"] == "task" ? "Ticket" : source["kind"].words.capitalized
            return "\(label) \(source.id) · ticket \(source["task_id"].text)"
                + (source["attempt_id"].isNull ? "" : " · run \(source["attempt_id"].text)")
        case "conversation":
            return "Conversation \(source["conversation_id"].text)\n" + source["messages"].items.map {
                "Message \($0["message_id"].text) · \($0["content_hash"].text)"
            }.joined(separator: "\n")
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
        DisclosureGroup("Source details") {
            noteText(source["selector"].selectorLabel)
            noteText("Identity \(source["identity_hash"].text)\nContent \(source["content_hash"].text)").font(.caption.monospaced())
            if !repository.isNull {
                noteText("\(repository["repository_path"].text) · \(repository["repository_identity"].text) · \(repository["registered_revision"].text)")
            }
        }
    }
}

@MainActor
private struct ProjectNotes: View {
    let scope: AutomationScope
    @Binding var draft: ProjectNoteEdit?
    @State private var entry: J = .null
    @State private var revision: J = .null
    @State private var refresh = 0

    var body: some View {
        Text("Project knowledge").font(.title2.bold())
        if let fields = Binding($draft) {
            NoteDraft(scope: scope, draft: fields, cancel: {
                let original = fields.wrappedValue
                draft = nil
                open(original.entry, original.revisionID)
            }) { saved in
                guard validEntry(saved, project: scope.project), saved["latest_draft_id"].identifier else {
                    scope.model.showError("The reply did not identify the saved note. Refresh and check before trying again.")
                    return
                }
                draft = nil
                open(saved, saved["latest_draft_id"])
            }
        } else {
            AutomationScroll {
                Text("Notes are untrusted references. Approval lets you select a version for a ticket or conversation. It grants no access.")
                if revision.identifier {
                    Button("Back to notes") { revision = .null }.desktopAction(.navigation)
                    NoteDetail(scope: scope, entryID: entry, revisionID: revision, refresh: refresh,
                               mode: .manage(open: open, edit: { draft = ProjectNoteEdit($0) }))
                } else {
                    Button("New note") { draft = ProjectNoteEdit(["project": scope.project]) }.desktopAction(.primary)
                    NoteSearch(scope: scope, approvedOnly: false) { open($0, $1) }
                }
            }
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
    let scope: AutomationScope
    let entryID, revisionID: J
    let refresh: Int
    enum Mode {
        case manage(open: (J, J) -> Void, edit: (J) -> Void)
        case choose((J) -> Void)
    }
    let mode: Mode

    var body: some View {
        AutomationRead(scope: scope, key: [entryID, revisionID, .int(Int64(refresh))], load: load) { detail in
            let entry = detail["entry"], revision = detail["revision"], observation = detail["observation"]
            VStack(alignment: .leading, spacing: 10) {
                Text(verbatim: revision["title"].text).font(.headline)
                noteText("\(revision["category"].text) · \(revision["tags"].stringList) · \(revision["author"].actorName) · \(revision["created_at"].localTime)")
                noteText(revision["statement"].text)
                Text(status(entry)).font(.headline)
                DisclosureGroup("Version details") {
                    noteText("Entry \(entry.id) · version \(entry["version"].digits)\nRevision \(revisionID.text)\nContent \(revision["content_hash"].text)").font(.caption)
                }
                freshness(observation)
                sources(revision)
                switch mode {
                case .choose(let select):
                    if entry["archived_at"].isNull && entry["approved_revision_id"] == revisionID {
                        NoteChoice(entry: entry, observation: observation, select: select)
                            .id([entryID.text, revisionID.text, entry["version"].digits, observation["fingerprint"].text])
                    } else {
                        Text("This version is no longer available. Choose the approved version again.")
                    }
                case .manage(let open, let edit):
                    if entry["archived_at"].isNull { maintenance(detail, open: open, edit: edit) }
                    history(entry, open: open)
                }
            }
        }
    }

    private func status(_ entry: J) -> String {
        if !entry["archived_at"].isNull { return "Archived \(entry["archived_at"].localTime)" }
        if entry["approved_revision_id"] == revisionID { return "Approved" }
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
                  $0["identity_hash"].digest && $0["content_hash"].digest &&
                      ["historical", "conversation", "finding", "repository", "user_assertion"].contains($0["selector"]["kind"].text)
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
            Text("This note was restored. Use Recheck this note’s sources in Project knowledge before selecting this version.")
        } else if observation["state"].warns {
            Text("A source changed or is unavailable. Recheck the sources or review the warning before using this version.")
        }
        if !observation["sources_omitted"].isNull {
            Text("The service omitted details for \(observation["sources_omitted"].digits) sources due to size.")
        }
        ForEach(observation["sources"].items, id: \.sourceID) { fact in
            noteText("\(fact["state"].words.capitalized) · \(fact["reason"].text)")
            if fact["observed_content_hash"].digest {
                DisclosureGroup("Checked content hash") {
                    noteText(fact["observed_content_hash"].text).font(.caption.monospaced())
                }
            }
        }
    }

    private func sources(_ revision: J) -> some View {
        let sources = revision["sources"].items
        return ForEach(sources.indices, id: \.self) { index in
            let source = sources[index]
            GroupBox {
                VStack(alignment: .leading, spacing: 6) {
                    provenance(source)
                    if source["selector"]["kind"] != "user_assertion" {
                        ExactSource(scope: scope, request: ["kind": "source", "entry_id": entryID,
                            "revision_id": revisionID, "index": .int(Int64(index))], source: source)
                            .id([entryID.text, revisionID.text, source.sourceID])
                    }
                }
            }
        }
    }

    @ViewBuilder private func maintenance(_ detail: J, open: @escaping (J, J) -> Void, edit: @escaping (J) -> Void) -> some View {
        let entry = detail["entry"], observation = detail["observation"], revision = detail["revision"]
        let target = "\(revision["title"].text)\nEntry \(entry.id) · version \(entry["version"].digits)\nRevision \(revisionID.text)"
        HStack {
            Button("Edit as new draft") { edit(detail) }.desktopAction(.secondary)
            Button("Recheck this note’s sources…") {
                let request: J = ["kind": "revalidate", "project_id": scope.project["id"], "operation_id": .string(UUID().uuidString),
                    "entry_id": entryID, "revision_id": revisionID, "expected_version": entry["version"],
                    "expected_observation": observation["fingerprint"]]
                scope.submit(request, "Recheck this note’s sources", "Check the original sources again. The note and approval stay the same.\n\(target)\nObservation \(observation["fingerprint"].text)",
                             path: "/api/knowledge/command") { _ in open(entry, revisionID) }
            }.desktopAction(.secondary)
            DesktopHelp("Source checks", "Checks apply to this version only. If the sources change, review the new result before selecting the note again.")
        }
        if entry["latest_draft_id"] == revisionID {
            let previous = entry["approved_revision_id"]
            let action = previous.isNull ? "Approve this version" : "Replace approved version"
            let effect = previous.isNull ? "Make this version available for selection." : "Use this version for future selections. Existing attachments stay the same."
            Text(effect)
            Button(action + "…") {
                let mutation: J = ["kind": "approve", "entry_id": entryID, "expected_version": entry["version"],
                                   "revision_id": revisionID, "replaces_revision_id": previous]
                let replacing = previous.isNull ? "" : "\nReplaces \(previous.text)"
                let review = "\(effect)\(replacing)\n\(target)\n\(observation["state"].words)\n\n\(revision["statement"].text)\n\n"
                    + revision["sources"].items.map { $0["selector"].selectorLabel }.joined(separator: "\n")
                scope.mutateNote(mutation, action, review) { open($0, revisionID) }
            }.desktopAction(.primary)
        }
        Divider()
        let effect = "All versions leave future selections. Existing attachments and history stay."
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
        DisclosureGroup("Version history") {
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
                    DisclosureGroup("Version details") {
                        noteText("Revision \(event["revision_id"].text)")
                        if event["replaced_revision_id"].identifier { noteText("Replaced \(event["replaced_revision_id"].text)") }
                    }
                }
            }
            HStack {
                if after > 0 { Button("First events") { after = 0 } }
                if events.items.count == 50, let last = events.items.last?["entry_version"].number {
                    Button("Next events") { after = last }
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
        Button(showing ? "Close source" : "View original source") { showing.toggle() }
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

// Keep only the open edit in this project’s workspace. Changing tabs may rebuild the editor.
private struct ProjectNoteEdit {
    struct Fields: Equatable {
        var title, statement, category, tags: String
        var selectors: [J]
        var commit = ""
        var path = ""
    }

    let project, entry, revisionID: J
    let original: Fields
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
    let scope: AutomationScope
    @Binding var draft: ProjectNoteEdit
    let cancel: () -> Void
    let saved: (J) -> Void

    private var fields: ProjectNoteEdit.Fields { draft.fields }
    private var tagList: [String] { fields.tags.components(separatedBy: ",").map(\.trimmed).filter { !$0.isEmpty } }
    private var issue: String? {
        guard ["id", "repository_path", "repository_identity", "base_revision"].allSatisfy({
            draft.project[$0] == scope.project[$0]
        }) else { return "The project folder or revision changed. Copy your edits and reopen the note." }
        if fields.title.trimmed.isEmpty { return "Add a title." }
        if !fields.title.fits(256) { return "Use a title of up to 256 bytes without null characters." }
        if fields.statement.trimmed.isEmpty { return "Write a statement." }
        if !fields.statement.fits(8192) { return "Use a statement of up to 8,192 bytes without null characters." }
        if !fields.category.fits(64) { return "Enter a category of up to 64 bytes without null characters." }
        if tagList.count > 16 { return "Use up to 16 tags." }
        if !tagList.allSatisfy({ $0.fits(64) }) { return "Use up to 64 bytes per tag without null characters." }
        if !fields.path.isEmpty || !fields.commit.isEmpty { return "Add the committed file or clear both file fields." }
        if fields.selectors.isEmpty { return "Add a source or choose “Identify me as the source”." }
        if fields.selectors.count > 16 { return "Use up to 16 sources." }
        if scope.model.pending != nil { return "Check the saved request before saving this note." }
        return nil
    }

    var body: some View {
        AutomationScroll {
            Text(draft.entry.isNull ? "New note" : "New draft of this note").font(.headline)
            Text("Switch tabs here to look up settings. Save the draft before leaving Automation. The approved version stays the same.")
            VStack(alignment: .leading, spacing: 8) {
                TextField("Note title", text: $draft.fields.title)
                noteEditor("Statement", $draft.fields.statement)
                Text("\(fields.statement.utf8.count) / 8,192 bytes").font(.caption)
                TextField("Category", text: $draft.fields.category)
                TextField("Tags separated by commas", text: $draft.fields.tags)
            }
            HStack {
                Text("Sources · \(fields.selectors.count) of 16").font(.headline)
                DesktopHelp("Note limits", "Use 1–16 sources from project history, reports, findings, confirmed messages, committed files or your own statement. UTF-8 limits are 256 bytes for the title, 8,192 for the statement, 64 for the category and 64 per tag. Use up to 16 tags. The whole request must fit in 32 KiB.")
            }
            ForEach(fields.selectors.indices, id: \.self) { index in
                let selector = fields.selectors[index]
                HStack {
                    if selector["kind"] == "user_assertion" {
                        noteText(selector.sourceName)
                    } else {
                        DisclosureGroup(selector.sourceName) { noteText(selector.selectorLabel) }
                    }
                    Button("Remove source \(index + 1)") { draft.fields.selectors.remove(at: index) }
                        .accessibilityLabel("Remove source \(index + 1) · \(selector.sourceName)")
                }
            }
            if fields.selectors.count == 16 { Text("Remove a source before adding another.") }
            Button("Identify me as the source") { draft.fields.selectors.append(["kind": "user_assertion"]) }
                .disabled(fields.selectors.count >= 16 || fields.selectors.contains { $0["kind"] == "user_assertion" })
            repository
            NoteSourcePicker(scope: scope, selectors: $draft.fields.selectors).id(scope.task.id)
        }
        Divider()
        if let issue { Text(issue).font(.callout) }
        HStack {
            Button(draft.dirty ? "Discard note edits…" : "Cancel") {
                if !draft.dirty || scope.model.canDiscardEdits() { cancel() }
            }.desktopAction(draft.dirty ? .destructive : .secondary).keyboardShortcut(.cancelAction)
            Spacer()
            if draft.dirty { Text("Unsaved note").foregroundColor(.secondary) }
            Button("Save note draft…", action: save).desktopAction(.primary).disabled(issue != nil)
        }
    }

    private var repository: some View {
        let commit = fields.commit, path = fields.path
        let allowed = [40, 64].contains(commit.utf8.count) && commit.allSatisfy(\.isHexDigit)
            && path.fits(512) && !path.contains("\\") && path.rangeOfCharacter(from: .controlCharacters) == nil
            && !path.components(separatedBy: "/").contains { ["", ".", "..", ".git"].contains($0) }
        let selector: J = ["kind": "repository", "commit": .string(commit), "path": .string(path)]
        return DisclosureGroup("Committed file") {
            TextField("Full commit ID", text: $draft.fields.commit)
            TextField("Repository-relative path", text: $draft.fields.path)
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
        scope.mutateNote(mutation, "Save note draft", detail, success: saved)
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
    @State private var conversation: J = .null

    var body: some View {
        Picker("Add from", selection: $mode) {
            Text("Choose a source").tag("")
            Text("Project history").tag("history")
            Text("Selected ticket’s reports and findings").tag("task")
            Text("Confirmed conversation messages").tag("messages")
        }.onChange(of: mode) { _ in cursor = .null; conversation = .null }
        switch mode {
        case "history": history
        case "task": reports
        case "messages": conversations
        default: EmptyView()
        }
    }

    private func add(_ selector: J, label: String, excerpt: String) -> some View {
        GroupBox {
            VStack(alignment: .leading, spacing: 6) {
                noteText(label)
                noteText(excerpt)
                DisclosureGroup("Source details") { noteText(selector.selectorLabel) }
                Button("Add source") { selectors.append(selector) }
                    .accessibilityLabel("Add source from \(label)")
                    .disabled(selectors.count >= 16 || selectors.contains(selector))
                if selectors.contains(selector) { Text("Already added").font(.caption) }
            }
        }
    }

    @ViewBuilder private var history: some View {
        HStack {
            TextField("Find historical sources", text: $query)
            Button("Find sources") { cursor = .null; search = query.trimmed }
                .disabled(!query.trimmed.fits(256))
        }
        if query.trimmed.utf8.count > 256 { Text("Shorten the search to 256 bytes.") }
        if search == query.trimmed && !search.isEmpty {
            AutomationRead(scope: scope, key: [.string(search), cursor], load: historicalHits) { page in
                Text("Search excerpts can be incomplete. The service binds the full source when saving.")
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

    @ViewBuilder private var conversations: some View {
        if conversation.isNull {
            let operation: J = ["action": "list", "project_id": scope.project["id"], "cursor": cursor]
            AutomationRead(scope: scope, key: operation, load: { try await conversationRead(operation) }) { page in
                if page["items"].items.isEmpty { Text("No conversations on this page.") }
                ForEach(page["items"].items, id: \.id) { item in
                    Button("Open \(item.id) · \(item["updated_at"].localTime) · \(item["state"].words)") {
                        conversation = item["id"]
                    }
                }
                paging(page)
            }
        } else {
            Button("Back to conversations") { conversation = .null }
            let operation: J = ["action": "messages", "project_id": scope.project["id"], "conversation_id": conversation]
            AutomationRead(scope: scope, key: operation, load: { try await conversationRead(operation) }) { page in
                let messages = page["messages"].items.filter { $0["selectable"].flag }
                Text("History coverage · \(page["history_coverage"].words)")
                if messages.isEmpty { Text("No confirmed messages are available to select.") }
                ForEach(messages, id: \.id) { message in
                    let source: J = ["conversation_id": conversation, "messages": [
                        ["message_id": message["id"], "content_hash": message["content_hash"]]
                    ]]
                    add(["kind": "conversation", "source": source],
                        label: "\(message["source"]["kind"].words) · \(message["coverage"].words)",
                        excerpt: message["text"].text)
                }
            }
        }
    }

    private func conversationRead(_ operation: J) async throws -> J {
        let body: J = ["kind": "conversation", "operation": operation]
        let response = try await scope.model.read("/api/operation", body: body)
        return response["result"]
    }

    @ViewBuilder private var reports: some View {
        let attempt = scope.task["active_attempt"]["id"]
        if !attempt.identifier || scope.task["project_id"] != scope.project["id"] {
            Text("Choose a ticket with a recorded run.")
        } else {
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
                add(["kind": "historical", "source": source], label: "Explorer decision", excerpt: "Decision metadata")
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
            Toggle("I acknowledge the current source warning for this revision.", isOn: $acknowledged)
        }
        Button("Select this version") {
            select(["entry_id": entry["id"], "revision_id": observation["revision_id"],
                    "expected_entry_version": entry["version"], "observation_fingerprint": observation["fingerprint"],
                    "acknowledged_warning": .bool(acknowledged)])
        }.disabled(!observation["restore_operation_id"].isNull || (observation["state"].warns && !acknowledged))
    }
}

private extension J {
    var supportedPreset: Bool {
        let preset = self["preset"], definition = self["definition_id"]
        return (preset.isNull || preset == "single_agent") && self["reviewer_profile_revision_id"].isNull
            && definition != "llmrelay-repository-research-v1" && definition != "llmrelay-build-and-review-v1"
    }

    var validSelection: Bool {
        self["entry_id"].identifier && self["revision_id"].identifier && (self["expected_entry_version"].number ?? 0) > 0
            && self["observation_fingerprint"].digest && (self["acknowledged_warning"] == true || self["acknowledged_warning"] == false)
    }
}

private struct KnowledgeTarget {
    let task: J
    let continuation: J
    let result: J
    let review: J

    var preparation: J { task["knowledge"]["preparation"] }
    var draft: Bool { continuation.isNull }
    var consumer: J {
        ["kind": "task", "task_id": task["id"], "parent_attempt_id": draft ? .null : task["active_attempt"]["id"],
         "continuation": continuation, "parent_binding_id": result]
    }

    func request(_ selection: [J]) -> J {
        ["project_id": task["project_id"], "consumer": consumer, "expected_consumer_version": task["version"],
         "user_text": task["knowledge"]["preview_user_text"], "selection": .array(selection)]
    }

    var summary: String {
        let title = "\(task["title"].text) · ticket \(task.id) · version \(task["version"].digits)"
        if draft { return title + (task["lifecycle"] == "ready" ? "\nThis ticket is already queued." : "\nThis ticket stays in Drafts.") }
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
    let scope: AutomationScope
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

    var body: some View {
        Text("Notes for \(task["title"].text)").font(.title2.bold())
        if !notes["admission_hold"].isNull { noteText(notes["admission_hold"].text) }
        if !preparation["hold_reason"].isNull { noteText(preparation["hold_reason"].text) }
        if retired {
            Text("This ticket uses a retired preset or automatic execution. You can still review its history.")
        } else if task["archived"].flag || !notes["preview_user_text"].digest {
            Text("This ticket is archived or can’t take notes right now.")
        } else if let target {
            TaskSelection(scope: scope, target: target)
        } else if let review = terminalReview {
            terminal(review)
        } else {
            Text("There’s no draft or rework to edit. Open the ticket or review its decisions.")
        }
        if let saved = notes["selection"].fields["request"] {
            DisclosureGroup("Saved ticket notes · \(saved["selection"].items.count) versions") {
                ForEach(saved["selection"].items.indices, id: \.self) { i in
                    noteText(selectionLabel(saved["selection"].items[i]))
                }
            }
        }
        ForEach(notes["manifests"].items, id: \.id) { manifest in
            FrozenNotes(scope: scope, summary: manifest)
        }
        HStack {
            Button("Open ticket") { scope.model.navigate(.tickets) }
            Button("Review decisions") { scope.model.navigate(.decisions) }
        }
    }

    private func terminal(_ review: J) -> some View {
        AutomationRead(scope: scope, key: [attempt["id"], review["id"]], load: { try await taskReports(scope) }) { content in
            let records = content["records"].items.filter {
                $0["kind"] == "report" && $0["review_kind"] == review["kind"] && $0["outcome"] == review["verdict"]
                    && $0["id"].identifier && $0["superseded_by_native_turn"].isNull
            }
            noteText("Terminal review \(review.id). Choose its exact report. The service verifies the association before continuing.")
            Picker("Review result", selection: $reportID) {
                Text("Choose a report").tag("")
                ForEach(records, id: \.id) { report in
                    Text(verbatim: "\(report["created_at"].localTime) · \(report.id)").tag(report.id)
                }
            }
            if let record = records.first(where: { $0.id == reportID }) {
                noteText(record["summary"].text)
                let target = KnowledgeTarget(task: task, continuation: "terminal_replan", result: record["id"], review: review["id"])
                TaskSelection(scope: scope, target: target).id([review.id, reportID])
            } else if records.isEmpty {
                Text("No matching terminal report is available. Refresh and check Decisions.")
            }
        }
    }
}

private func selectionLabel(_ item: J) -> String {
    "Entry \(item["entry_id"].text) · version \(item["expected_entry_version"].digits) · revision \(item["revision_id"].text)"
        + (item["acknowledged_warning"].flag ? " · warning acknowledged" : "")
}

@MainActor
private struct TaskSelection: View {
    let scope: AutomationScope
    let target: KnowledgeTarget
    @State private var selection: [J]
    @State private var reviewing: J = .null
    @State private var submitted: J = .null
    @State private var generation = 0

    init(scope: AutomationScope, target: KnowledgeTarget) {
        self.scope = scope
        self.target = target
        let next = target.preparation["confirmation"]["request"]["selection"]
        let saved = scope.task["knowledge"]["selection"]["request"]["selection"]
        _selection = State(initialValue: next.isNull ? saved.items : next.items)
    }

    private var previewKey: J {
        [scope.state["revision"], target.request(selection), target.review, target.preparation["version"]]
    }

    private var canPreview: Bool {
        selection.count <= 16 && selection.allSatisfy(\.validSelection)
            && Set(selection.map { $0["entry_id"].text }).count == selection.count
            && fitsKnowledgeRequest(target.request(selection))
    }

    var body: some View {
        noteText(target.summary)
        Text("Select approved notes in order. If a source changed, review the version and select it again. Preview an empty selection to remove all notes.")
        if reviewing.isNull {
            NoteSearch(scope: scope, approvedOnly: true) { entry, revision in
                submitted = .null
                reviewing = ["entry": entry["id"], "revision": revision]
            }
        } else {
            Button("Back to approved notes") { reviewing = .null }
            NoteDetail(scope: scope, entryID: reviewing["entry"], revisionID: reviewing["revision"], refresh: 0,
                       mode: .choose(choose))
        }
        Text("Selected notes · \(selection.count) of 16").font(.headline)
        ForEach(selection.indices, id: \.self) { index in
            let item = selection[index]
            HStack {
                noteText(selectionLabel(item))
                Button("Review version") {
                    submitted = .null
                    reviewing = ["entry": item["entry_id"], "revision": item["revision_id"]]
                }.accessibilityLabel("Review selected note \(index + 1)")
                if index > 0 {
                    Button("Move earlier") { submitted = .null; selection.swapAt(index, index - 1) }
                        .accessibilityLabel("Move note \(index + 1) earlier")
                }
                Button("Remove") {
                    submitted = .null
                    if reviewing["entry"] == item["entry_id"] { reviewing = .null }
                    selection.remove(at: index)
                }
                    .accessibilityLabel("Remove note \(index + 1)")
            }
        }
        if reviewing.isNull {
            HStack {
                if !selection.isEmpty {
                    Button("Clear selection") { submitted = .null; selection = [] }
                }
                Button("Preview attachment") { generation += 1; submitted = previewKey }
                    .disabled(!canPreview)
            }
            if !canPreview {
                Text("Remove invalid revisions or shorten the selection. Preview requests allow 32 KiB.")
            } else if submitted == previewKey {
                TaskPreview(scope: scope, target: target, request: target.request(selection)) {
                    submitted = .null
                }.id(generation)
            } else if !submitted.isNull {
                Text("The ticket or workspace changed. Preview the attachment again.")
            }
        }
    }

    private func choose(_ item: J) {
        guard item.validSelection, item["entry_id"] == reviewing["entry"], item["revision_id"] == reviewing["revision"]
        else { scope.model.showError(DesktopError.stale.localizedDescription); return }
        if let index = selection.firstIndex(where: { $0["entry_id"] == item["entry_id"] }) {
            selection[index] = item
        } else if selection.count < 16 {
            selection.append(item)
        } else {
            scope.model.showError("Remove a note first. A ticket can have up to 16 selected notes.")
            return
        }
        reviewing = .null
        submitted = .null
    }
}

private func checkedAttachment(_ preview: J, selection: J) throws -> J {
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
    }
    return parsed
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
                        Text(item["disposition"] == "included" ? "Included in full" : "Omitted in full due to the byte limit").bold()
                        noteText(selectionLabel(item["selection"]))
                        noteText("\(item["freshness"].words) · \(item["checked_at"].localTime)")
                        if !item["warning"].isNull { noteText(item["warning"].text) }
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
            let block = try checkedAttachment(preview, selection: request["selection"])
            return ["preview": preview, "block": block]
        }) { result in
            let preview = result["preview"]
            Attachment(preview: preview, block: result["block"])
            Toggle("I reviewed the versions included and left out of this ticket.", isOn: $confirmed)
            HStack {
                Button(target.draft ? "Save ticket notes…" : "Save notes for next run…") {
                    save(preview, proceed: false)
                }
                if !target.draft {
                    Button("Save and continue rework…") { save(preview, proceed: true) }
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
        let body = target.command(request: request, fingerprint: preview["fingerprint"], proceed: proceed)
        let title = target.draft ? "Save ticket notes" : (proceed ? "Save and continue rework" : "Save notes for next run")
        let effect = target.draft ? "Update the saved selection." : (proceed
            ? "Create a new run. The service can continue work once its checks allow it."
            : "Keep the current run. Save the notes for the next run only.")
        let items = preview["items"].items.map { "\($0["disposition"].words) · \(selectionLabel($0["selection"]))" }
        let detail = "\(effect)\n\(target.summary)\n\(items.isEmpty ? "Clear all notes" : items.joined(separator: "\n"))\nPreview \(preview["fingerprint"].text)"
        scope.submit(body, title, detail) { response in
            if !target.draft {
                let previous = target.preparation["version"].number ?? 0
                guard previous < Int64.max, response["result"]["detail"]["preparation_version"].number == previous + 1 else {
                    scope.model.showError("The reply did not confirm the new version. Refresh and review this ticket before trying again.")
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
        Button("\(showing ? "Hide" : "Inspect") frozen attachment · \(summary["created_at"].localTime) · \(summary["included_count"].digits) included") {
            showing.toggle()
        }
        if showing {
            noteText("Attempt \(summary["binding"]["attempt_id"].text) · \(summary["availability"].text) · delivery \(summary["delivery"].words)")
            AutomationRead(scope: scope, key: summary, load: load) { value in
                Attachment(preview: value["preview"], block: value["block"])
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
        let block = try checkedAttachment(preview, selection: request["selection"])
        return ["preview": preview, "block": block, "sources": result["sources"]]
    }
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
                detail: String, saved: (() -> Void)? = nil) {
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
                model.showError("The reply did not confirm the reviewed change. Refresh and inspect the record before trying again.")
                return
            }
            saved?()
        }
    }

    var profiles: [J] {
        rows("profile_sets").filter {
            $0.revisionValid && $0["archived"] == false && $0["config_revision_id"] == tripConfig && tripConfig.identifier
        }
    }

    var execution: J { rows("workflow_execution").first ?? .null }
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
        switch recipe["family"].text {
        case "trip": return recipe["profile_revision_id"].identifier && recipe["config_revision_id"].identifier
        case "single_agent":
            return recipe["execution_config_revision_id"].identifier
                && recipe["primary_profile_revision_id"].identifier
        default: return false
        }
    }

    func canCreate(_ recipe: J) -> Bool {
        supports(recipe) && (recipe["family"] == "single_agent" || (ready && recipe["config_revision_id"] == tripConfig))
    }
}

private let profileRoles = ["manager", "explorer", "plan_reviewer", "implementer", "code_reviewer", "final_verifier"]
private let roleProviders = ["codex", "claude", "agy"]

private func roleName(_ role: String) -> String {
    desktopWords(role).capitalized
}

private func roleAccess(_ role: String) -> String {
    switch role {
    case "implementer": return "Can change workspace files after approval · retained session"
    case "final_verifier": return "Read only · new session"
    default: return "Read only · retained session"
    }
}

private struct RoleChoice: Hashable {
    let provider, model, effort: String

    init?(_ value: J) {
        provider = value["provider"].text
        model = value["model"].text
        effort = value["effort"].text
        guard roleProviders.contains(provider), model.fits(200), effort.fits(100) else { return nil }
    }

    var fields: J { ["provider": .string(provider), "model": .string(model), "effort": .string(effort)] }
    var label: String { "\(provider == "agy" ? "Antigravity" : provider.capitalized) · \(model) · \(effort)" }

    var canInspect: Bool {
        [model, effort].allSatisfy {
            $0.utf8.count <= 128 && !$0.hasPrefix("-")
                && $0.range(of: #"^[a-zA-Z0-9._:/\[\]-]+\z"#, options: .regularExpression) != nil
        }
    }
}

private func roleSummary(_ roles: J) -> String {
    profileRoles.map { role in
        "\(roleName(role)) · \(RoleChoice(roles[role])?.label ?? "Incomplete")\n\(roleAccess(role))"
    }.joined(separator: "\n")
}

private extension AutomationScope {
    var projectRoles: J {
        let settings = project["settings"]
        guard ready, settings["trip_config_revision_id"] == tripConfig else { return .null }
        return settings["roles"]
    }

    var testedRoles: [String: RoleChoice] {
        let setupID = project["trip"]["setup_operation_id"]
        let setups = rows("trip_setups").filter { $0["setup_operation_id"] == setupID }
        guard setupID.identifier, setups.count == 1, let setup = setups.first, setup["state"] == "activated" else { return [:] }
        var tested: [String: RoleChoice] = [:]
        for role in profileRoles {
            let selected = setup["selected_profiles"].items.filter { $0["role"].text == role }
            guard selected.count == 1, let item = selected.first, item["selection_state"] == "selected",
                  let choice = RoleChoice(item["profile"]), projectRoles[role] == choice.fields,
                  item["profile_hash"].digest, item["current_adapter_hash"].digest else { continue }
            let receipts = setup["probe_receipts"].items.filter {
                $0["role"].text == role && $0["provider"].text == choice.provider && $0["profile_hash"] == item["profile_hash"]
            }
            guard let last = receipts.max(by: { $0["created_at"].text < $1["created_at"].text }),
                  last["result"] == "success", last["adapter_hash"] == item["current_adapter_hash"] else { continue }
            tested[role] = choice
        }
        return tested
    }

    func needsAccessCheck(_ role: String, choice: RoleChoice) -> Bool {
        state["production_role_restrictions"].items.contains {
            $0["provider"].text == choice.provider && $0["role"].text == role && $0["status"] == "unverified"
        }
    }

    // Match the active configuration’s adapter, access and session rules. This is
    // a settings preview only. The service still decides each ticket’s authority.
    func roleIssue(_ role: String, choice: RoleChoice) -> String? {
        let active = project["trip"]["configuration"]
        guard ready, active["id"] == tripConfig, active["state"] == "activated",
              RoleChoice(projectRoles[role]) != nil else { return "Review the active team in Project settings." }
        if state["production_role_restrictions"].items.contains(where: {
            $0["provider"].text == choice.provider && $0["role"].text == role
                && !["unverified", "supported"].contains($0["status"].text)
        }) { return "This provider is restricted for this role. Review Providers." }
        if role == "manager" { return nil }
        let config = active["config"]
        let profileName = config["roles"][role]["profile"].text
        let preferred = config["profiles"][profileName]["adapter"].text
        guard !profileName.isEmpty, !preferred.isEmpty else { return "The project role is incomplete." }
        let access = role == "implementer" ? "workspace_write" : "read_only"
        let session = role == "final_verifier" ? "fresh_session" : "resume"
        let matches = active["adapters"]["adapters"].fields.filter { _, adapter in
            adapter["provider"].text == choice.provider && ["native-agent", "builtin-cli"].contains(adapter["kind"].text)
                && adapter["capabilities"][access] == true && adapter["capabilities"][session] == true
        }
        if matches[preferred] != nil { return nil }
        if projectRoles[role] == choice.fields || matches.count != 1 {
            return "The project needs a matching provider with this access and session type."
        }
        return nil
    }

    func inspectChoice(_ choice: RoleChoice) async throws -> J {
        guard current, choice.canInspect else { throw DesktopError.stale }
        let response = try await model.read("/api/operation", body: [
            "kind": "provider_validation_preview", "selections": [choice.fields]
        ])
        let preview = response["result"]
        let installs = preview["installations"].items.filter { $0["provider"].text == choice.provider }
        guard current, preview["model_calls_required"] == 0, preview["checks"].items.count == 1,
              let check = preview["checks"].items.first, check["ordinal"] == 0, RoleChoice(check) == choice,
              check.fields["trip_profile_issue"] != nil, installs.count == 1, let installed = installs.first,
              installed.fields["trip_unavailable_reason"] != nil else { throw DesktopError.invalid }
        return ["version": installed["executable_version"], "versions": installed["trip_supported_versions"],
                "localCheck": installed["ready"], "worktree": installed["trip_requires_worktree"],
                "providerIssue": installed["trip_unavailable_reason"], "settingIssue": check["trip_profile_issue"],
                "listed": check["model_listed"]]
    }
}

@MainActor
private struct ProfileSets: View {
    let scope: AutomationScope
    @Binding var editing: J?
    let discard: () -> Void

    var body: some View {
        Text("TRIP profile sets").font(.title2.bold())
        Text("Save settings for all six roles. Verify and activate them for each ticket before you queue it.")
        if !scope.ready { Text("Finish TRIP setup in Project settings before saving a profile set.") }
        if let base = editing {
            ProfileEditor(scope: scope, base: base, discard: discard) { editing = nil }
        } else { list }
    }

    private var list: some View {
        AutomationScroll {
            Button("New profile set") { editing = .null }.desktopAction(.primary)
            if scope.rows("profile_sets").isEmpty { Text("No profile sets for this project.") }
            ForEach(scope.rows("profile_sets"), id: \.id) { item in
                GroupBox {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(verbatim: item.revisionLabel + (item["archived"].flag ? " · Archived" : "")).font(.headline)
                        DisclosureGroup("Role settings and access") {
                            noteText(roleSummary(item["roles"]))
                            noteText("Configuration \(item["config_revision_id"].text) · \(item["configuration_hash"].text)").font(.caption)
                        }
                        if item["config_revision_id"] != scope.tripConfig { Text("Save a new revision for the active configuration.") }
                        HStack {
                            Button("Edit") { editing = item }.disabled(!item.revisionValid)
                                .accessibilityLabel("Edit profile set \(item.revisionLabel)")
                            Button("Archive profile set…") {
                                scope.change(.profile, base: item, fields: ["kind": "archive_profile_set"], outcome: "archived",
                                             title: "Archive profile set", detail: "Active recipes and schedules must release this set first.")
                            }.desktopAction(.destructive).accessibilityLabel("Archive profile set \(item.revisionLabel)")
                        }.disabled(!scope.editable(item, .profile))
                    }
                }
            }
        }
    }
}

@MainActor
private struct RoleChoicePicker: View {
    let scope: AutomationScope
    let roles: J
    @Binding var selection: RoleChoice?
    @State private var catalog: [RoleChoice] = []
    @State private var status = "Reading the local catalog…"
    @State private var reload = 0

    private var key: J { [scope.state["revision"], scope.task["id"], .int(Int64(reload))] }

    private func choices(_ options: [RoleChoice]) -> [RoleChoice] {
        var seen = Set<RoleChoice>()
        return options.filter { seen.insert($0).inserted }
    }

    var body: some View {
        let tested = scope.testedRoles
        let proofs = scope.state["provider_validation"]["proofs"].items
        let defaults = profileRoles.compactMap { RoleChoice(scope.projectRoles[$0]) }
        let existing = profileRoles.compactMap { RoleChoice(roles[$0]) }
        let prior = proofs.compactMap { RoleChoice($0) }
        let options = choices(defaults + prior + catalog + existing)
        VStack(alignment: .leading, spacing: 8) {
            Picker("Model and effort", selection: $selection) {
                Text("Choose settings to preview").tag(RoleChoice?.none)
                if let selection, !options.contains(selection) {
                    Text("No longer listed · \(selection.label)").tag(Optional(selection)).disabled(true)
                }
                ForEach(options, id: \.self) { item in
                    let source = tested.values.contains(item) ? "Tested at setup" :
                        defaults.contains(item) ? "Project" : prior.contains(item) ? "Past check" :
                        existing.contains(item) ? "This set" : "Catalog"
                    Text(verbatim: "\(source) · \(item.label)").tag(Optional(item))
                }
            }
            HStack {
                Text(status).font(.callout)
                Button("Reload catalog") { selection = nil; reload += 1 }.desktopAction(.navigation)
            }
            if options.isEmpty {
                Text("No settings are available. Review Providers or enter exact settings for each role below.")
            } else if let selection {
                let sources = profileRoles.filter { tested[$0] == selection }.map(roleName)
                if !sources.isEmpty {
                    Text("Tested at project setup for \(sources.joined(separator: ", ")).")
                }
                if let proof = proofs.first(where: { RoleChoice($0) == selection }) {
                    proofStatus(proof)
                } else if sources.isEmpty {
                    Text("No matching test is recorded here. Verify these settings before running a ticket.")
                }
            }
        }
        .task(id: key) { await loadCatalog() }
    }

    @ViewBuilder private func proofStatus(_ proof: J) -> some View {
        if let expiry = proof["expires_at"].timestampDate {
            TimelineView(.explicit([Date(), expiry].sorted())) { context in
                if proof["expired"] == false && expiry > max(context.date, Date()) {
                    Text("Past model check · \(proof["executable_version"].text) · expires \(proof["expires_at"].localTime). Check the current installation below.")
                } else {
                    Text("Model check expired \(proof["expires_at"].localTime). Check the current installation and verify the ticket separately.")
                }
            }
        } else {
            Text("The previous check has no confirmed expiry. Verify the ticket separately.")
        }
    }

    private func loadCatalog() async {
        catalog = []
        status = "Reading the local catalog…"
        do {
            let result = try await scope.model.read("/api/model-catalog?provider=codex")
            guard !Task.isCancelled, scope.current else { return }
            guard result["provider"] == "codex", result["advisory_only"] == true, result["state"] == "available",
                  result["models"].list, result["stale"] == false, result["fetched_at"].timestampDate != nil else {
                status = result["stale"] == true ? "The local catalog is out of date. Refresh it in Codex." :
                    "No current local catalog. Use project settings or enter a model below."
                return
            }
            catalog = result["models"].items.filter { $0["visibility"] != "hide" }.flatMap { item in
                item["efforts"].items.compactMap { effort -> RoleChoice? in
                    let choice = RoleChoice(["provider": "codex", "model": item["slug"], "effort": effort])
                    return choice?.canInspect == true ? choice : nil
                }
            }
            status = catalog.isEmpty ? "The catalog lists no usable model and effort pairs." :
                "The Codex catalog lists options only. Other providers use recorded or custom settings."
        } catch {
            guard !Task.isCancelled, scope.current else { return }
            status = "Couldn’t read the catalog. Retry or use exact settings below."
        }
    }
}

@MainActor
private struct ProfileApplication: View {
    let scope: AutomationScope
    let choice: RoleChoice
    let inspection: J
    let roles: J
    let apply: ([String]) -> Void
    @State private var selected = Set<String>()

    private var issue: String? {
        guard !inspection["version"].text.trimmed.isEmpty else { return "Installation not found. Check Providers." }
        guard inspection["providerIssue"].isNull, inspection["versions"].items.contains(inspection["version"]),
              inspection["worktree"] == true || inspection["worktree"] == false else {
            return "This installation can’t be used for TRIP. Review the supported versions in Providers."
        }
        if !inspection["settingIssue"].isNull { return "Choose a different model or effort for this installation." }
        if inspection["listed"] == false && !scope.testedRoles.values.contains(choice) {
            return "This pair is missing from the local catalog. Check the exact model and effort."
        }
        return nil
    }

    private var compatible: [String] {
        guard issue == nil else { return [] }
        return profileRoles.filter { roles[$0] != choice.fields && scope.roleIssue($0, choice: choice) == nil }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            noteText("\(choice.label) · \(inspection["version"].text)").font(.headline)
            if let issue {
                Text(issue)
                if !inspection["providerIssue"].text.isEmpty || !inspection["settingIssue"].text.isEmpty {
                    DisclosureGroup("Compatibility details") {
                        noteText(inspection["providerIssue"].text + inspection["settingIssue"].text)
                    }
                }
            } else {
                Text(inspection["worktree"].flag ? "Requires an isolated worktree." : "Check the ticket’s workspace before starting.")
                if !inspection["localCheck"].flag { Text("Sign-in is unconfirmed. Check Providers before using these settings.") }
                if inspection["listed"] == false {
                    Text("Tested at setup but missing from the local catalog. Recheck model access before use.")
                }
                Text("Select roles to change. Existing settings stay unless you select them.")
                ForEach(profileRoles, id: \.self) { role in
                    row(role)
                }
                actions
            }
        }.onChange(of: roles) { _ in selected.removeAll() }
    }

    private func row(_ role: String) -> some View {
        let issue = scope.roleIssue(role, choice: choice)
        let existing = roles[role]
        let label = existing == choice.fields ? "Already selected" :
            existing.isNull ? "Empty" : "Replace \(RoleChoice(existing)?.label ?? "partial settings")"
        return Toggle(isOn: Binding(get: { selected.contains(role) }, set: { enabled in
            if enabled { selected.insert(role) } else { selected.remove(role) }
        })) {
            VStack(alignment: .leading) {
                Text("\(roleName(role)) · \(issue ?? label)")
                Text(roleAccess(role)).font(.caption)
                if scope.needsAccessCheck(role, choice: choice) {
                    Text("Access still needs verification for this ticket.").font(.caption)
                }
            }
        }.disabled(issue != nil || existing == choice.fields)
    }

    @ViewBuilder private var actions: some View {
        let empty = compatible.filter { roles[$0].isNull }
        let changes = compatible.filter { selected.contains($0) }
        if compatible.isEmpty {
            Text("No roles can change to this choice. Review the team in Project settings.")
        } else {
            HStack {
                if !empty.isEmpty {
                    Button("Select empty roles") { selected = Set(empty) }.desktopAction(.secondary)
                }
                Button("Apply to selected roles") {
                    guard scope.current, !changes.isEmpty, selected == Set(changes) else {
                        scope.model.showError(DesktopError.stale.localizedDescription)
                        return
                    }
                    apply(changes)
                }.desktopAction(.primary).disabled(changes.isEmpty || selected != Set(changes))
            }
        }
    }
}

@MainActor
private struct ProfileEditor: View {
    let scope: AutomationScope
    let base: J
    let discard: () -> Void
    let close: () -> Void
    @State private var name: String
    @State private var roles: J
    @State private var config: J
    @State private var choice: RoleChoice?
    @State private var requested: J = .null
    @State private var attempt = 0

    init(scope: AutomationScope, base: J, discard: @escaping () -> Void, close: @escaping () -> Void) {
        self.scope = scope
        self.base = base
        self.discard = discard
        self.close = close
        _name = State(initialValue: base["name"].text)
        _config = State(initialValue: scope.tripConfig)
        _roles = State(initialValue: base.isNull ? .object([:]) : base["roles"])
    }

    private var stale: Bool { !scope.editable(base, .profile) || config != scope.tripConfig }
    private var missing: [String] {
        profileRoles.filter { role in
            guard let value = RoleChoice(roles[role]) else { return true }
            return roles[role] != value.fields
        }
    }
    private var issue: String? {
        if stale { return "The set or team changed. Copy your edits and reopen this set." }
        if !scope.ready { return "Finish TRIP setup in Project settings." }
        if !requested.isNull { return "Apply your choices or close the preview before saving." }
        if !missing.isEmpty { return "Complete \(missing.map(roleName).joined(separator: ", "))." }
        if Set(roles.fields.keys) != Set(profileRoles) { return "This set has unknown roles. Review the saved version." }
        if name.trimmed.isEmpty || name.unicodeScalars.count > 100 { return "Enter a name of up to 100 characters." }
        if scope.model.pending != nil { return "Check the saved request before saving a profile set." }
        return nil
    }

    var body: some View {
        ScrollViewReader { reader in
            AutomationScroll {
                TextField("Profile set name", text: $name)
                HStack {
                    Text("Choose settings").font(.headline)
                    DesktopHelp("Profile checks", "A local preview checks the installed version, model, effort and access for each role. It makes no model request. Ticket verification may use quota. Saving settings grants no access.")
                }.id("choices")
                RoleChoicePicker(scope: scope, roles: roles, selection: $choice)
                if let choice { preview(choice) }
                Divider()
                Text("Role settings · \(profileRoles.count - missing.count) of 6 entered").font(.headline)
                Text("Saving stores the choices only. It does not verify a ticket, grant access or start a run.")
                ForEach(profileRoles, id: \.self) { role in
                    roleFields(role, reader: reader)
                }
            }
        }
        Divider()
        if let issue { Text(issue).font(.callout) }
        HStack {
            Button("Discard edits…", action: discard)
                .desktopAction(.secondary).keyboardShortcut(.cancelAction)
            Spacer()
            Button("Save profile set…", action: save)
                .desktopAction(requested.isNull ? .primary : .secondary).disabled(issue != nil)
        }
        .protectEdits(scope.model, name: "profile set", value: [.string(name), roles, config])
        .onChange(of: choice) { _ in requested = .null }
    }

    @ViewBuilder private func preview(_ candidate: RoleChoice) -> some View {
        let key: J = [scope.state["revision"], scope.task["id"], config, candidate.fields]
        if !candidate.canInspect {
            Text("Check the model and effort. Use plain identifiers of up to 128 bytes.")
        } else {
            Text("Preview checks local settings only. No model call or file access is granted.")
            HStack {
                Button(requested == key ? "Check again" : "Preview compatibility") {
                    requested = key
                    attempt += 1
                }.desktopAction(.secondary).disabled(stale)
                if !requested.isNull {
                    Button("Close preview") { requested = .null }.desktopAction(.secondary)
                }
            }
            if requested == key && !stale {
                AutomationRead(scope: scope, key: [key, .int(Int64(attempt))], load: {
                    try await scope.inspectChoice(candidate)
                }) { inspection in
                    ProfileApplication(scope: scope, choice: candidate, inspection: inspection, roles: roles) { changes in
                        guard requested == key, choice == candidate, !stale, scope.current,
                              changes.allSatisfy({ scope.roleIssue($0, choice: candidate) == nil }) else {
                            scope.model.showError(DesktopError.stale.localizedDescription)
                            return
                        }
                        for role in changes { roles[role] = candidate.fields }
                        requested = .null
                    }
                }
            } else if !requested.isNull {
                Text("The workspace changed. Preview these settings again.")
            }
        }
    }

    private func field(_ role: String, _ name: String) -> Binding<String> {
        Binding(get: { roles[role][name].text }, set: { roles[role][name] = .string($0) })
    }

    private func roleFields(_ role: String, reader: ScrollViewProxy) -> some View {
        let label = roleName(role)
        let current = RoleChoice(roles[role])
        return GroupBox {
            VStack(alignment: .leading, spacing: 6) {
                Text(label).font(.headline)
                Text(roleAccess(role))
                if let current {
                    noteText(current.label)
                    if let issue = scope.roleIssue(role, choice: current) { Text(issue) }
                    if scope.needsAccessCheck(role, choice: current) {
                        Text("Verify file access and session continuity separately for this ticket.")
                    }
                    Button("Choose for preview") {
                        choice = current
                        requested = .null
                        reader.scrollTo("choices", anchor: .top)
                    }.desktopAction(.navigation).accessibilityLabel("Choose \(label) settings for preview")
                } else {
                    Text("Choose settings above or enter a provider, model and effort below.")
                }
                DisclosureGroup("Custom settings") {
                    Picker("\(label) provider", selection: field(role, "provider")) {
                        Text("Choose a provider").tag("")
                        Text("Codex").tag("codex")
                        Text("Claude").tag("claude")
                        Text("Antigravity").tag("agy")
                    }
                    TextField("Exact model", text: field(role, "model")).accessibilityLabel("\(label) model")
                    TextField("Effort", text: field(role, "effort")).accessibilityLabel("\(label) effort")
                    Text("Use up to 200 bytes for the model and 100 for effort. Verify custom settings before use.").font(.caption)
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func save() {
        guard issue == nil else { return }
        let detail = "Save settings only. No access or start is authorized.\n\(name)\n\(roleSummary(roles))\nConfiguration \(config.text)"
        scope.change(.profile, base: base, fields: ["kind": "upsert_profile_set", "name": .string(name), "roles": roles],
                     outcome: "saved", title: "Save profile set", detail: detail, saved: close)
    }
}

@MainActor
private struct Recipes: View {
    let scope: AutomationScope
    @Binding var editing: J?
    let discard: () -> Void
    @State private var created: J = .null

    var body: some View {
        Text("Ticket recipes").font(.title2.bold())
        Text("Create a draft ticket from one recipe version. Review and queue it separately in Tickets.")
        if scope.project["queue_paused"].flag { Text("Project pickup is paused. You can still create drafts.") }
        if let base = editing {
            RecipeEditor(scope: scope, base: base, discard: discard) { editing = nil }
        } else { list }
    }

    private var list: some View {
        AutomationScroll {
            Button("New recipe") { editing = .null }.desktopAction(.primary)
            if scope.rows("task_recipes").isEmpty { Text("No saved recipes for this project.") }
            ForEach(scope.rows("task_recipes"), id: \.id) { item in
                GroupBox {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(verbatim: item.revisionLabel + (item["archived"].flag ? " · Archived" : "")).font(.headline)
                        Text(item.workflowName)
                        DisclosureGroup("Ticket and version details") {
                            noteText(item.pins).font(.caption)
                            noteText(recipeText(item))
                            ForEach(item["revisions"].items, id: \.id) { revision in
                                noteText("Revision \(revision["revision"].digits) · \(revision.id)\n\(revision.pins)").font(.caption)
                            }
                        }
                        if !item.supportedPreset {
                            Text("This preset is retired. Create a new supported recipe.")
                        } else if item["family"] == "trip" && item["config_revision_id"] != scope.tripConfig {
                            Text("Save this recipe with a current profile set and checks before creating a draft.")
                        }
                        controls(item)
                    }
                }
            }.onChange(of: scope.state["revision"]) { _ in openCreated() }
        }
    }

    private func controls(_ item: J) -> some View {
        HStack {
            Button("Edit") { editing = item }.disabled(!scope.supports(item))
                .accessibilityLabel("Edit recipe \(item.revisionLabel)")
            Button("Create draft…") { create(item) }.disabled(!scope.canCreate(item) || !created.isNull)
                .accessibilityLabel("Create draft from \(item.revisionLabel)")
            Button("Archive recipe…") {
                scope.change(.recipe, base: item, fields: ["kind": "archive_task_recipe"], outcome: "archived",
                             title: "Archive recipe", detail: "This pauses all active draft schedules for this recipe. Existing tickets remain.")
            }.desktopAction(.destructive).accessibilityLabel("Archive recipe \(item.revisionLabel)")
        }.disabled(!scope.editable(item, .recipe))
    }

    private func recipeText(_ recipe: J) -> String {
        let criteria = recipe["acceptance_criteria"].items.map(\.text).joined(separator: "\n")
        return "\(recipe["title"].text) · priority \(recipe["priority"].digits)\n\(recipe["description"].text)\n\(criteria)\nChecks · \(recipe["required_check_ids"].stringList)"
    }

    private func create(_ item: J) {
        guard scope.canCreate(item), scope.editable(item, .recipe) else { return }
        let body: J = ["kind": "create_draft_from_recipe", "project_id": scope.project["id"], "operation_id": .string(UUID().uuidString),
                       "recipe_id": item["id"], "recipe_revision_id": item["revision_id"], "expected_recipe_version": item["version"]]
        let detail = "Create one draft ticket without queueing it.\n\(item.revisionLabel) · \(item.revisionID)\n\(item.pins)\n\(recipeText(item))"
        scope.submit(body, "Create draft", detail) { response in
            let receipt = response["result"]
            let version: J = item["family"] == "single_agent" ? 2 : 1
            guard receipt["operation_id"] == body["operation_id"], receipt["entity_kind"] == "task",
                  receipt["entity_id"].identifier, receipt["state"] == "backlog", receipt["version"] == version else {
                scope.model.showError("The reply did not identify the new draft. Refresh and inspect Tickets before trying again.")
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
            scope.model.showError("The saved draft changed or is no longer visible. Review Tickets before continuing.")
            return
        }
        scope.model.openOverview(.tickets, revision: scope.state["revision"].text, project: scope.project.id, task: pending["task"].text)
    }
}

@MainActor
private struct RecipeEditor: View {
    let scope: AutomationScope
    let base: J
    let discard: () -> Void
    let close: () -> Void
    @State private var name: String
    @State private var title: String
    @State private var description: String
    @State private var criteria: String
    @State private var priority: String
    @State private var single: Bool
    @State private var configuration: String
    @State private var profile: String
    @State private var selected: [String]

    init(scope: AutomationScope, base: J, discard: @escaping () -> Void, close: @escaping () -> Void) {
        self.scope = scope
        self.base = base
        self.discard = discard
        self.close = close
        let single = base["family"] == "single_agent"
        _name = State(initialValue: base["name"].text)
        _title = State(initialValue: base["title"].text)
        _description = State(initialValue: base["description"].text)
        _criteria = State(initialValue: base["acceptance_criteria"].items.map(\.text).joined(separator: "\n"))
        _priority = State(initialValue: base.isNull ? "0" : base["priority"].digits)
        _single = State(initialValue: single)
        _configuration = State(initialValue: single ? base["execution_config_revision_id"].text : scope.tripConfig.text)
        _profile = State(initialValue: base[single ? "primary_profile_revision_id" : "profile_revision_id"].text)
        _selected = State(initialValue: single ? base["required_check_ids"].items.map(\.text) : [])
    }

    private var configurations: [J] { scope.execution["configurations"].items.filter { $0["id"].identifier } }
    private var writers: [J] {
        scope.execution["profiles"].items.filter {
            let writer = $0["current_revision"]
            return writer["id"].identifier && writer["purpose"] == "workspace_writer"
        }
    }
    private var admission: J {
        scope.execution["admissions"].items.first {
            $0["profile_revision_id"].text == profile && $0["execution_config_revision_id"].text == configuration
        } ?? .null
    }
    private var config: J { configurations.first { $0.id == configuration } ?? .null }
    private var checks: [J] {
        single ? config["checks"].items.filter { $0["id"].identifier } : scope.tripChecks
    }
    private var missing: [String] {
        let available = Set(checks.map(\.id))
        return selected.filter { !available.contains($0) }
    }
    private var rows: [String] {
        criteria.components(separatedBy: .newlines).map(\.trimmed).filter { !$0.isEmpty }
    }
    private var canSave: Bool {
        guard scope.editable(base, .recipe), !name.trimmed.isEmpty, name.unicodeScalars.count <= 100,
              !title.trimmed.isEmpty, title.unicodeScalars.count <= 200, description.utf8.count <= 16384,
              rows.count <= 32, rows.allSatisfy({ $0.utf8.count <= 2000 }), Int64(priority) != nil, !profile.isEmpty,
              missing.isEmpty, selected.count <= 32, Set(selected).count == selected.count else { return false }
        if single {
            return !rows.isEmpty && !config.isNull && admission["state"] == "activated"
                && writers.contains { $0["current_revision"].id == profile }
        }
        return scope.ready && scope.tripConfig.text == configuration && scope.profiles.contains { $0.revisionID == profile }
    }

    var body: some View {
        AutomationScroll { fields }
        Divider()
        HStack {
            Button("Discard edits…", action: discard)
                .desktopAction(.secondary).keyboardShortcut(.cancelAction)
            Spacer()
            Button("Save recipe…", action: save).desktopAction(.primary).disabled(!canSave || scope.model.pending != nil)
        }
        .protectEdits(scope.model, name: "recipe", value: [
            J.string(name), .string(title), .string(description), .string(criteria), .string(priority),
            .bool(single), .string(configuration), .string(profile), .array(selected.map(J.string))
        ])
    }

    @ViewBuilder private var fields: some View {
        Text(base.isNull ? "New recipe" : "Editing \(base.revisionLabel)").font(.headline)
        Picker("Workflow", selection: $single) {
            Text("TRIP").tag(false)
            Text("Single agent writer").tag(true)
        }.pickerStyle(.segmented).onChange(of: single) { value in
            profile = ""
            configuration = value ? "" : scope.tripConfig.text
            selected = []
        }
        VStack(alignment: .leading) {
            TextField("Recipe name", text: $name)
            TextField("Ticket title", text: $title)
            noteEditor("Description", $description)
            noteEditor("Acceptance criteria, one per line", $criteria)
            TextField("Priority", text: $priority).accessibilityLabel("Priority")
        }
        if single { writerFields } else { tripFields }
        checkFields
        if !scope.editable(base, .recipe) || (!single && configuration != scope.tripConfig.text) {
            Text("This recipe or its configuration changed. Copy any edits and reopen the recipe.")
        } else if !canSave {
            Text("Enter a name, title and integer priority. Choose current settings and checks. Single agent requires at least one acceptance criterion and an activated writer.").font(.callout)
        }
    }

    @ViewBuilder private var writerFields: some View {
        Text("Single agent drafts use an isolated worktree. Running checks still requires your approval.")
        Picker("Execution configuration", selection: $configuration) {
            Text("Choose a configuration").tag("")
            if !configuration.isEmpty && config.isNull { Text("Unavailable · \(configuration)").tag(configuration).disabled(true) }
            ForEach(configurations, id: \.id) { item in
                Text("Revision \(item["revision"].digits) · approved \(item["approved_at"].localTime)").tag(item.id)
            }
        }.onChange(of: configuration) { _ in selected = [] }
        Picker("Writer profile", selection: $profile) {
            Text("Choose a writer").tag("")
            if !profile.isEmpty && !writers.contains(where: { $0["current_revision"].id == profile }) {
                Text("Unavailable · \(profile)").tag(profile).disabled(true)
            }
            ForEach(writers, id: \.id) { item in
                let writer = item["current_revision"]
                Text(verbatim: "\(item["display_name"].text) · \(writer["provider"].text) · \(writer["model"].text) · \(writer["effort"].text)").tag(writer.id)
            }
        }
        if admission["state"] == "activated" {
            Text("This writer is activated for the selected configuration.")
        } else {
            Text("Use Providers to configure and activate the writer for this configuration.")
            if !admission["state_reason"].isNull { noteText(admission["state_reason"].text) }
        }
    }

    @ViewBuilder private var tripFields: some View {
        if !scope.ready { Text("Activate TRIP in Projects.") }
        Picker("Profile set revision", selection: $profile) {
            Text("Choose a current profile set").tag("")
            if !profile.isEmpty && !scope.profiles.contains(where: { $0.revisionID == profile }) {
                Text("Unavailable · \(profile)").tag(profile).disabled(true)
            }
            ForEach(scope.profiles, id: \.id) { item in Text(verbatim: item.revisionLabel).tag(item.revisionID) }
        }
        Text("Choose checks explicitly from the current configuration. They constrain the Manager’s later selection.")
        if !base.isNull { noteText("Previously required · \(base["required_check_ids"].stringList)").font(.caption) }
    }

    @ViewBuilder private var checkFields: some View {
        Text("Required checks").font(.headline)
        if checks.isEmpty { Text("No current checks available.") }
        if !missing.isEmpty {
            noteText("Unavailable checks · \(missing.joined(separator: ", "))")
            Button("Remove unavailable checks") { selected = selected.filter { checks.map(\.id).contains($0) } }
        }
        ForEach(checks, id: \.id) { check in
            let label = check["original_text"].text.trimmed.isEmpty ? check["check_key"].text : check["original_text"].text
            Toggle(isOn: Binding(get: { selected.contains(check.id) }, set: { enabled in
                selected.removeAll { $0 == check.id }
                if enabled { selected.append(check.id) }
            })) {
                Text(verbatim: label + (single ? "" : " · \(check["category"].text)"))
            }
        }
    }

    private func save() {
        guard canSave, let priority = Int64(priority) else { return }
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
        let family = single ? "Single agent writer · isolated worktree" : "TRIP"
        let detail = "\(name) · \(family)\nConfiguration \(configuration)\nProfile \(profile)\nChecks · \(checkIDs.stringList)\n"
            + "\(title) · priority \(priority)\n\(description)\n\(rows.joined(separator: "\n"))\nExisting tickets and schedules keep their versions."
        scope.change(.recipe, base: base, fields: fields, outcome: "saved", title: "Save recipe", detail: detail, saved: close)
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
        Text("Start in \(start.zone.identifier)").font(.headline)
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
                Text(paused ? "Next two drafts if enabled now" : "Next two draft times").font(.headline)
                Text("\(zone.identifier) · every \(times.interval == 86400 ? 24 : 168) hours")
                noteText(times.summary(in: zone, after: Date()))
                DisclosureGroup("UTC start and daylight saving") {
                    noteText(ISO8601DateFormatter().string(from: times.anchor))
                    Text("The UTC time stays fixed. A clock change can move the local time or day.")
                }
            }
        }
    }
}

private extension J {
    var draftSchedule: Bool {
        versioned && self["mode"] == "create_draft" && (self["paused"] == true || self["paused"] == false)
            && self["execution_intake_enabled"] == false && self["active_authorization_id"].isNull
            && self["authorization"].isNull && self["recipe_revision_id"].identifier
    }
    var scheduleLabel: String {
        let status = self["archived"].flag ? "Archived" : self["paused"].flag ? "Paused" : "Enabled"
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
    let scope: AutomationScope
    @Binding var editing: J?
    let discard: () -> Void
    @State private var requested = Set<String>()

    var body: some View {
        Text("Draft schedules").font(.title2.bold())
        Text("Schedules create draft tickets only. Queue each ticket yourself. Keep the service running. It skips missed times.")
        if scope.project["queue_paused"].flag { Text("Project pickup is paused. Enabled schedules can still create drafts.") }
        if let base = editing {
            ScheduleEditor(scope: scope, base: base, discard: discard) { editing = nil }
        } else { list }
    }

    private var list: some View {
        AutomationScroll {
            Button("New draft schedule") { editing = .null }.desktopAction(.primary)
            if scope.rows("recipe_schedules").isEmpty { Text("No schedules for this project.") }
            ForEach(scope.rows("recipe_schedules"), id: \.id) { item in
                GroupBox {
                    VStack(alignment: .leading, spacing: 8) {
                        Text(verbatim: item.scheduleLabel).font(.headline)
                        noteText("\(item["recipe_name"].text) · from \(scheduleTime(item["anchor_utc"]))")
                        DisclosureGroup("Schedule details") {
                            noteText(item.scheduleDetail)
                            noteText("UTC start · \(item["anchor_utc"].text)")
                            if !item["next_fire_utc"].isNull { noteText("Service next draft · \(item["next_fire_utc"].text)") }
                        }
                        if item.draftSchedule && !item["archived"].flag {
                            if let times = item.savedTimes {
                                DraftPreview(times: times, zone: .current, paused: item["paused"].flag)
                            } else {
                                Text("The saved times are incomplete. Refresh and review the schedule.")
                            }
                        }
                        if !item["last_fire"].isNull { lastFire(item["last_fire"]) }
                        if !item.draftSchedule {
                            Text("Automatic execution is retired. You cannot edit, enable or convert a former automatic schedule.")
                            noteText("Original mode · \(item["mode"].words) · \(item["recipe_preset"].words)")
                        }
                        if !item["authorization"].isNull { HistoricalGrant(schedule: item) }
                        controls(item)
                        occurrences(item)
                    }
                }
            }
        }
    }

    @ViewBuilder private func lastFire(_ fire: J) -> some View {
        noteText("Last occurrence · \(fire["outcome"].words) · \(scheduleTime(fire["scheduled_for_utc"]))")
        if !fire["reason"].isNull { noteText(fire["reason"].text) }
        if (fire["missed_count"].number ?? 0) > 0 {
            noteText("\(fire["missed_count"].digits) missed · \(fire["missed_first_utc"].localTime) to \(fire["missed_last_utc"].localTime)")
        }
    }

    private func eligible(_ item: J) -> Bool {
        guard item.draftSchedule, item["recipe_archived"] == false, item["recipe_config_revision_id"].identifier,
              item.savedTimes != nil else { return false }
        if item["recipe_family"] == "single_agent" { return item["recipe_preset"] == "single_agent" }
        return item["recipe_family"] == "trip" && scope.ready && item["recipe_config_revision_id"] == scope.tripConfig
    }

    @ViewBuilder private func controls(_ item: J) -> some View {
        if item.draftSchedule && !eligible(item) && item.savedTimes != nil {
            Text("The recipe is archived, retired or missing a current configuration. Edit this schedule to choose a supported revision.")
        }
        if item["paused"] == false && item["archived"] == false {
            Text(item.draftSchedule ? "Pausing keeps existing drafts. Current work continues." : "Pausing stops future starts. The current run will continue.")
        }
        HStack {
            Button("Edit") { editing = item }.disabled(!item.draftSchedule)
                .accessibilityLabel("Edit schedule \(item.scheduleLabel)")
            if item["paused"] == false {
                Button(item.draftSchedule ? "Pause future drafts…" : "Pause schedule…") {
                    scope.change(.schedule, base: item, fields: ["kind": "pause_recipe_schedule"], outcome: "paused",
                                 title: "Pause schedule", detail: "Stop future drafts and starts. Existing drafts stay and the current run will continue.\n\(item.scheduleDetail)")
                }
            } else if item.draftSchedule {
                let title = item["last_fire"].isNull ? "Enable schedule" : "Resume schedule"
                Button(title + "…") {
                    guard eligible(item), let times = item.savedTimes else { return }
                    let detail = "Create drafts only. No agent will start.\n\(item.scheduleDetail)\n"
                        + "Next two times if enabled now · \(TimeZone.current.identifier)\n\(times.summary(in: .current, after: Date()))"
                    scope.change(.schedule, base: item, fields: ["kind": "resume_recipe_schedule"], outcome: "enabled",
                                 title: title, detail: detail)
                }.disabled(!eligible(item)).accessibilityLabel("\(title) for \(item.scheduleLabel)")
            }
            Button("Archive schedule…") {
                scope.change(.schedule, base: item, fields: ["kind": "archive_recipe_schedule"], outcome: "archived",
                             title: "Archive schedule", detail: "Stop future drafts and starts. Existing tickets and history stay. Current work continues.\n\(item.scheduleDetail)")
            }.desktopAction(.destructive).accessibilityLabel("Archive schedule \(item.scheduleLabel)")
        }.disabled(!scope.editable(item, .schedule))
    }

    @ViewBuilder private func occurrences(_ item: J) -> some View {
        let history = item["occurrences"].items
        if history.isEmpty {
            Text("No recorded occurrences.").foregroundColor(.secondary)
        } else {
            DisclosureGroup("Occurrence history · \(history.count) most recent") {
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
    let scope: AutomationScope
    let base: J
    let discard: () -> Void
    let close: () -> Void
    @State private var name: String
    @State private var revision: String
    @State private var cadence: String
    @State private var start: LocalDraftStart?

    init(scope: AutomationScope, base: J, discard: @escaping () -> Void, close: @escaping () -> Void) {
        self.scope = scope
        self.base = base
        self.discard = discard
        self.close = close
        _name = State(initialValue: base["name"].text)
        _revision = State(initialValue: base["recipe_revision_id"].text)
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
        if available.isEmpty { return "Save a recipe with current settings first." }
        if name.trimmed.isEmpty || name.unicodeScalars.count > 100 { return "Enter a schedule name of up to 100 characters." }
        if recipe.isNull { return "Choose a current recipe version." }
        if !["daily", "weekly"].contains(cadence) { return "Choose Daily or Weekly." }
        if start?.instant == nil { return "Choose a valid start time." }
        if times == nil { return "The stored schedule times are incomplete. Refresh and reopen this schedule." }
        if scope.model.pending != nil { return "Check the saved request before saving this schedule." }
        return nil
    }

    var body: some View {
        AutomationScroll {
            Text(enabled ? "Saving keeps this schedule enabled. The next draft can move later." : "Save this schedule paused. Enable it separately.")
            TextField("Schedule name", text: $name)
            Picker("Recipe version", selection: $revision) {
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
        if let issue { Text(issue).font(.callout) }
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
                     title: enabled ? "Save enabled schedule" : "Save paused schedule", detail: detail, saved: close)
    }
}

private struct HistoricalGrant: View {
    let schedule: J

    var body: some View {
        let grant = schedule["authorization"], scope = grant["scope"]
        Text("Historical grant · \(grant["reserved_occurrences"].digits) reserved of \(grant["max_occurrences"].digits) · \(grant["remaining_occurrences"].digits) unused")
        Text("Original limits · \(grant["max_invocations_per_occurrence"].digits) invocations per occurrence · \(grant["max_runtime_seconds"].digits) seconds runtime · \(grant["start_window_seconds"].digits) seconds to start")
        if !grant["revoked_at"].isNull { noteText("Revoked \(grant["revoked_at"].localTime)") }
        if !grant["restore_invalidated_at"].isNull { noteText("Invalidated by restore \(grant["restore_invalidated_at"].localTime)") }
        Text("Unused allowances cannot be spent.")
        DisclosureGroup("Historical scope and pins") {
            noteText("Grant \(grant.id) · \(grant["created_at"].localTime)\nScope \(grant["scope_hash"].text)")
            if scope["project_id"] == schedule["project_id"], scope["schedule_id"] == schedule["id"],
               scope["recipe_revision_id"] == schedule["recipe_revision_id"], grant["id"] == schedule["active_authorization_id"] {
                noteText("\(scope["cadence"].words) · \(scope["anchor_utc"].localTime) · \(scope["preset"].words)")
                noteText(evidenceText(scope["recipe"]))
                noteText("Checks · \(scope["check_ids"].stringList)\n\(scope["check_execution_policy"].words)\n\(scope["deadline_stop_policy"].words)")
                if scope["schema"] == 2 {
                    noteText("\(scope["workspace_mode"].words) · \(scope["max_repair_attempts"].digits) repairs\n\(scope["writer_resume_policy"].words)\n\(scope["human_request_changes_policy"].words)")
                }
                DisclosureGroup("Original admission") { noteText(evidenceText(scope["admission"])) }
                if !scope["reviewer_admission"].isNull {
                    DisclosureGroup("Original reviewer") { noteText(evidenceText(scope["reviewer_admission"])) }
                }
                let preview = scope["knowledge"]
                if let block = try? checkedAttachment(preview, selection: .array(preview["items"].items.map { $0["selection"] })) {
                    Attachment(preview: preview, block: block)
                } else {
                    Text("The recorded knowledge attachment could not be verified.")
                }
            } else {
                Text("This grant could not be matched to the displayed schedule.")
            }
        }.font(.callout)
    }
}

@MainActor
private struct Occurrence: View {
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
        VStack(alignment: .leading, spacing: 6) {
            noteText("\(scheduleTime(fire["scheduled_for_utc"])) · \(fire["outcome"].words)").font(.headline)
            noteText("Occurrence \(fire.id) · \(fire["invocations_spent"].digits) invocations · \(reserved ? "allowance reserved" : "no reservation")")
            if !fire["runtime_deadline_utc"].isNull {
                noteText("Run time limit · \(scheduleTime(fire["runtime_deadline_utc"]))")
            }
            if !fire["reason"].isNull { noteText(fire["reason"].text) }
            if !fire["attempt_id"].isNull { noteText("Recorded attempt \(fire["attempt_id"].text)") }
            if fire["task_id"].identifier {
                if task.isNull {
                    Text("The recorded ticket is unavailable in this project.")
                } else {
                    Button("Open ticket · \(task["title"].text)") {
                        guard scope.current else { scope.model.showError(DesktopError.stale.localizedDescription); return }
                        scope.model.openOverview(.tickets, revision: scope.state["revision"].text, project: scope.project.id, task: task.id)
                    }
                }
            }
            if fire["outcome"] == "recovery_required" {
                Text("The process outcome is unknown. Inspect the recorded attempt and recovery controls.")
                ForEach(recoveries.indices, id: \.self) { index in
                    let target = recoveries[index]
                    Button("Review recovery in Decisions · \(target["recovery_id"].text)") {
                        scope.model.navigate(.decisions, target: target)
                    }
                }
            }
            if active && stopping {
                Text("Stop requested. Wait for the service to verify that preparation and processes have stopped.")
                if !fire["stop_reason"].isNull { noteText(fire["stop_reason"].text) }
            } else if active {
                Text("Pausing the schedule leaves this run active.")
                if let command = stopCommand {
                    Button("Stop current run…") { stop(command) }.disabled(scope.model.pending != nil)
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
        scope.submit(body, "Stop current run", detail + "\nRequest a stop for this occurrence only. Check the outcome before taking further action.") { _ in
            requested.insert(fire.id)
        }
    }
}
