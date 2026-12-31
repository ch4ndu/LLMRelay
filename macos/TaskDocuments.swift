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
    @Environment(\.studio) private var studio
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
                Text("We couldn’t verify a report link here. Look for a saved copy in Reports or History.")
                    .font(.callout).foregroundColor(studio.muted)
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
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let request: DocumentRequest
    let title: String
    private struct Opening: Equatable {
        let id = UUID()
        let epoch: UUID
    }

    @State private var opening: Opening?
    @State private var report: TaskReport?
    @State private var failure = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            Button {
                failure = ""
                opening = Opening(epoch: model.selectionEpoch)
            } label: {
                Label { Text(verbatim: title).multilineTextAlignment(.leading) } icon: { Image(systemName: "doc.richtext") }
            }.desktopAction(.navigation).disabled(opening != nil)
            if let opening {
                ProgressView("Opening report…").controlSize(.small)
                    .task(id: opening) { await open(opening) }
            }
            if !failure.isEmpty { Text(verbatim: failure).font(.callout).foregroundColor(studio.colors.warning) }
        }
        .onDisappear { opening = nil }
        .sheet(item: $report) { ReportReader(model: model, report: $0) }
    }

    private func open(_ attempt: Opening) async {
        let selection = DecisionContext(model, page: model.page)
        let outcome: Result<TaskReport, Error>
        do { outcome = .success(try await request.load(model)) } catch { outcome = .failure(error) }
        guard !Task.isCancelled, opening == attempt else { return }
        opening = nil
        // A reply for the previous selection says nothing about the one now on screen.
        guard attempt.epoch == model.selectionEpoch else { return }
        switch outcome {
        case .success(let value):
            guard selection.page == model.page, selection.key == DecisionContext(model, page: model.page).key,
                  value.isCurrent(model) else { failure = reportFailure(DesktopError.stale); return }
            report = value
        case .failure(let error):
            failure = reportFailure(error)
        }
    }
}

private func reportFailure(_ error: Error) -> String {
    if error is DesktopError || error is ReportUnavailable { return error.localizedDescription }
    return "Couldn’t read this report. Refresh the task, then reopen the report."
}

@MainActor
struct TaskDocuments: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    @Binding var openedReport: TaskReport?

    var body: some View {
        let reports = TaskReport.current(context)
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Reports").font(.title2.bold())
            if reports.isEmpty {
                Text("No reports verified for this version yet. Check History for earlier reports.")
                    .foregroundColor(studio.muted)
            }
            ForEach(reports) { report in
                Divider()
                Button { openedReport = report } label: {
                    HStack(spacing: studio.gap) {
                        Image(systemName: "doc.text").foregroundColor(studio.colors.accent)
                            .frame(width: studio.row, height: studio.row)
                            .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 9))
                        VStack(alignment: .leading, spacing: 4) {
                            Text(verbatim: report.title).font(.headline)
                            Text(verbatim: details(report)).font(.callout).foregroundColor(studio.muted)
                        }
                        Spacer()
                        Image(systemName: "chevron.right").foregroundColor(studio.muted)
                    }.multilineTextAlignment(.leading).contentShape(Rectangle())
                }.buttonStyle(.plain)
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
        return author + " · " + report.status
    }
}

@MainActor
struct SavedDocuments: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let scope: ReportScope?
    var source: ReportSource? = nil
    @State private var cursors: [String] = []
    @State private var page: ReportPage?
    @State private var pageOwner: [String] = []
    @State private var failure = ""
    @State private var reload = 0

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text(source == nil ? "Saved documents" : "Saved copies from this report").font(.headline)
            if let scope {
                let attempt = model.state.row("tasks", scope.taskID)["active_attempt"]
                let requestKey = [
                    scope.identity.instanceKey, scope.identity.incarnation, scope.projectID, scope.taskID,
                    source?.attemptID ?? "", source?.id ?? "", attempt.id, attempt["content_revision"].text,
                    attempt["plan_hash"].text, attempt["candidate_hash"].text, String(reload),
                    model.selectionEpoch.uuidString
                ]
                VStack(alignment: .leading, spacing: 8) {
                    if !failure.isEmpty {
                        Text(verbatim: failure).foregroundColor(studio.colors.warning)
                        Button("Reload documents") { change([]) }.desktopAction(.secondary)
                    }
                    if let page {
                        documents(page, attempt: attempt.id)
                    } else if failure.isEmpty {
                        ProgressView("Loading documents…").controlSize(.small)
                    }
                }
                .task(id: requestKey) { await read(scope) }
            } else {
                Text("Refresh, then select the task again to see its documents.")
            }
        }
    }

    @ViewBuilder private func documents(_ page: ReportPage, attempt: String) -> some View {
        let entries = page.documents
        if source != nil && entries.contains(where: { $0.superseded }) {
            StudioBadge("A newer version exists", .pending)
        }
        if entries.isEmpty {
            let empty = source == nil ? "No documents saved for this task." : "No documents saved with this report."
            Text(cursors.isEmpty ? empty : "No more saved documents.").foregroundColor(studio.muted)
        }
        ForEach(entries) { entry in
            Divider()
            DocumentButton(model: model, request: .saved(entry), title: entry.name)
            Text(verbatim: desktopWords(entry.role).capitalized + " · " + WorkspaceTicket.providerName(entry.provider)
                + " · " + J.string(entry.createdAt).localTime).foregroundColor(studio.muted)
            Text(verbatim: (entry.superseded ? "Older version · " : "") +
                (entry.attemptID == attempt ? "Latest run" : "Earlier run") +
                (entry.revision.isEmpty ? " · No published version" : ""))
            StudioDisclosure("Document details") {
                Text(verbatim: "\(entry.path)\nRun \(entry.attemptID)\nReport \(entry.resultID)\nVersion \(entry.revision)\nSHA-256 \(entry.sha256)")
                    .font(.callout.monospaced()).textSelection(.enabled)
            }
        }
        if !cursors.isEmpty || page.nextCursor != nil {
            HStack {
                Button("Previous page") { change(Array(cursors.dropLast())) }.desktopAction(.secondary).disabled(cursors.isEmpty)
                Text("Page \(cursors.count + 1)")
                Button("Next page") {
                    if let next = page.nextCursor { change(cursors + [next]) }
                }.desktopAction(.secondary).disabled(page.nextCursor == nil)
            }
        }
    }

    private func change(_ positions: [String]) {
        cursors = positions
        reload += 1
    }

    private func read(_ scope: ReportScope) async {
        let owner = [scope.identity.instanceKey, scope.identity.incarnation, scope.projectID, scope.taskID,
                     source?.attemptID ?? "", source?.id ?? "", cursors.last ?? ""]
        // Removing the same list during a reload would close a report opened from it.
        if owner != pageOwner { page = nil }
        pageOwner = owner
        failure = ""
        let epoch = model.selectionEpoch, request = reload
        // The task key includes both values, so a newer request always replaces one dropped here.
        func isCurrent() -> Bool { !Task.isCancelled && epoch == model.selectionEpoch && request == reload }
        do {
            let result = try await scope.page(model, source: source, cursor: cursors.last)
            guard isCurrent() else { return }
            if let next = result.nextCursor, cursors.contains(next) { throw DesktopError.invalid }
            page = result
        } catch {
            if isCurrent() { failure = reportFailure(error) }
        }
    }
}
