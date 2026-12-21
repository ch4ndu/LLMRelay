import SwiftUI

extension ReportScope {
    @MainActor static func task(_ model: DesktopModel, project: String, task: String) -> Self? {
        guard let identity = model.identity, !task.isEmpty else { return nil }
        let scope = Self(identity: identity, projectID: project, taskID: task)
        return scope.isCurrent(model) ? scope : nil
    }

    func source(_ kind: ReportSource.Kind, _ id: String, attempt: String) -> ReportSource? {
        guard !attempt.isEmpty, !id.isEmpty else { return nil }
        return ReportSource(scope: self, attemptID: attempt, kind: kind, id: id)
    }
}

@MainActor
extension DecisionContext {
    var reportScope: ReportScope? {
        guard identity == model.identity, task["project_id"] == project["id"] else { return nil }
        return ReportScope.task(model, project: project.id, task: task.id)
    }

    func recordLinks(_ record: J) -> some View {
        let source = record["kind"] == "report" ? reportScope?.source(.report, record.id, attempt: attempt.id) : nil
        return ReportLinks(model: model, source: source, text: record["summary"].text + "\n" + record["plan"].text)
    }

    var resultLinks: some View {
        let result = TaskReport.current(self).first { $0.kind == "single" }
        return ReportLinks(model: model, source: result?.sourceKey, text: result?.text ?? run["result"]["summary"].text)
    }

    var planLinks: some View {
        let source = TaskReport.current(self).first { $0.kind == "plan" }?.sourceKey
        return ReportLinks(model: model, source: source, text: attempt["plan"].text)
    }

    func reviewLinks(_ review: J) -> some View {
        ReportLinks(model: model, source: reportScope?.source(.review, review.id, attempt: review["attempt_id"].text),
                    text: review["feedback"].text)
    }
}

@MainActor
struct ReportLinks: View {
    let model: DesktopModel
    let source: ReportSource?
    let text: String

    var body: some View {
        let references = TaskReport.references(in: text)
        if !references.isEmpty {
            if let source {
                ForEach(references.indices, id: \.self) { index in
                    let target = references[index]
                    DocumentButton(model: model, request: .reference(source, target), title: target)
                        .id([source.scope.projectID, source.scope.taskID, source.attemptID, source.kind.rawValue, source.id, target])
                }
            } else {
                Text("This message has no verified report link. Check Reports in the task or History for a saved copy.")
                    .font(.callout).foregroundColor(.secondary)
            }
        }
    }
}

private enum DocumentRequest {
    case saved(ReportEntry)
    case reference(ReportSource, String)

    @MainActor func load(_ model: DesktopModel) async throws -> TaskReport {
        switch self {
        case .saved(let entry): return try await TaskReport.load(model, entry: entry)
        case .reference(let source, let target): return try await TaskReport.load(model, source: source, reference: target)
        }
    }
}

@MainActor
private struct DocumentButton: View {
    @ObservedObject var model: DesktopModel
    let request: DocumentRequest
    let title: String
    @State private var loading = false
    @State private var report: TaskReport?
    @State private var failure = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            Button {
                failure = ""
                loading = true
            } label: {
                Label { Text(verbatim: title).multilineTextAlignment(.leading) } icon: { Image(systemName: "doc.richtext") }
            }.desktopAction(.navigation).disabled(loading)
            if loading {
                ProgressView("Opening report…").controlSize(.small)
                    .task { await open() }
            }
            if !failure.isEmpty { Text(verbatim: failure).font(.callout).foregroundColor(.orange) }
        }
        .onDisappear { loading = false }
        .sheet(item: $report) { ReportReader(model: model, report: $0) }
    }

    private func open() async {
        let selection = DecisionContext(model, page: model.page)
        do {
            let value = try await request.load(model)
            guard !Task.isCancelled else { return }
            guard selection.page == model.page, selection.key == DecisionContext(model, page: model.page).key,
                  value.isCurrent(model) else { throw DesktopError.stale }
            report = value
        } catch {
            guard !Task.isCancelled else { return }
            failure = reportFailure(error)
        }
        loading = false
    }
}

private func reportFailure(_ error: Error) -> String {
    if error is DesktopError || error is ReportUnavailable { return error.localizedDescription }
    return "AgentPane could not read the report. Refresh and try again."
}

@MainActor
struct TaskDocuments: View {
    let context: DecisionContext
    @Binding var openedReport: TaskReport?

    var body: some View {
        let reports = TaskReport.current(context)
        VStack(alignment: .leading, spacing: 10) {
            Text("Workflow reports").font(.headline)
            if reports.isEmpty { Text("No verified reports for this revision yet.").foregroundColor(.secondary) }
            ForEach(reports) { report in
                Button(report.title) { openedReport = report }.desktopAction(.navigation)
                Text(verbatim: details(report)).font(.callout).foregroundColor(.secondary)
                ReportLinks(model: context.model, source: report.sourceKey, text: report.text)
            }
        }.taskPanel()
        SavedDocuments(model: context.model, scope: context.reportScope).taskPanel()
    }

    private func details(_ report: TaskReport) -> String {
        let author: String
        switch report.sourceKey.kind {
        case .plan: author = "Manager"
        case .single: author = "Single agent"
        case .review:
            let review = context.task["reviews"].items.first {
                $0.id == report.sourceKey.id && $0["attempt_id"].text == report.sourceKey.attemptID
            }
            let created = review?["created_at"] ?? .null
            author = (report.kind == "final" ? "Final verifier" : "Reviewer") +
                (created.timestampDate == nil ? " · Time unavailable" : " · Requested " + created.localTime)
        case .report: author = "Agent"
        }
        return author + " · " + report.status + " · Revision " + String(report.revision.prefix(12))
    }
}

@MainActor
struct SavedDocuments: View {
    @ObservedObject var model: DesktopModel
    let scope: ReportScope?
    var source: ReportSource? = nil
    @State private var cursors: [String] = []
    @State private var page: ReportPage?
    @State private var failure = ""
    @State private var reload = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(source == nil ? "Generated documents" : "Saved copies from this report").font(.headline)
            if let scope {
                let attempt = model.state.row("tasks", scope.taskID)["active_attempt"]
                let requestKey = [
                    scope.identity.instanceKey, scope.identity.incarnation, scope.projectID, scope.taskID,
                    source?.attemptID ?? "", source?.id ?? "", attempt.id, attempt["content_revision"].text,
                    attempt["plan_hash"].text, attempt["candidate_hash"].text, String(reload)
                ]
                VStack(alignment: .leading, spacing: 8) {
                    if !failure.isEmpty {
                        Text(verbatim: failure).foregroundColor(.orange)
                        Button("Reload documents") { change([]) }
                    } else if let page {
                        documents(page, attempt: attempt.id)
                    } else {
                        ProgressView("Loading documents…").controlSize(.small)
                    }
                }
                .task(id: requestKey) { await read(scope) }
            } else {
                Text("Refresh and select the task to see saved documents.")
            }
        }
    }

    @ViewBuilder private func documents(_ page: ReportPage, attempt: String) -> some View {
        let entries = page.documents
        if source != nil && entries.contains(where: { $0.superseded }) {
            Text("Superseded by a later turn").font(.callout.bold())
        }
        if entries.isEmpty {
            let empty = source == nil ? "No documents saved for this task." : "No documents saved with this report."
            Text(cursors.isEmpty ? empty : "No more saved documents.").foregroundColor(.secondary)
        }
        ForEach(entries) { entry in
            Divider()
            DocumentButton(model: model, request: .saved(entry), title: entry.name)
            Text(verbatim: entry.path).textSelection(.enabled)
            Text(verbatim: desktopWords(entry.role).capitalized + " · " + WorkspaceTicket.providerName(entry.provider)
                + " · " + J.string(entry.createdAt).localTime).foregroundColor(.secondary)
            Text(verbatim: (entry.superseded ? "Superseded · " : "") +
                (entry.attemptID == attempt ? "Latest run" : "Earlier run") +
                (entry.revision.isEmpty ? " · Unpublished" : " · Revision " + String(entry.revision.prefix(12))))
            DisclosureGroup("Document details") {
                Text(verbatim: "Run \(entry.attemptID)\nReport \(entry.resultID)\nRevision \(entry.revision)\nSHA-256 \(entry.sha256)")
                    .textSelection(.enabled)
            }
        }
        if !cursors.isEmpty || page.nextCursor != nil {
            HStack {
                Button("Previous page") { change(Array(cursors.dropLast())) }.disabled(cursors.isEmpty)
                Text("Page \(cursors.count + 1)")
                Button("Next page") {
                    if let next = page.nextCursor { change(cursors + [next]) }
                }.disabled(page.nextCursor == nil)
            }
        }
    }

    private func change(_ positions: [String]) {
        cursors = positions
        reload += 1
    }

    private func read(_ scope: ReportScope) async {
        page = nil
        failure = ""
        do {
            let result = try await scope.page(model, source: source, cursor: cursors.last)
            if let next = result.nextCursor, cursors.contains(next) { throw DesktopError.invalid }
            if !Task.isCancelled { page = result }
        } catch {
            if !Task.isCancelled { failure = reportFailure(error) }
        }
    }
}
