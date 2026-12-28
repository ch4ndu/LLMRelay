import AppKit
import SwiftUI

@MainActor
struct RequirementEvidenceView: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let result: EvidenceResult
    @Environment(\.dismiss) private var dismiss
    @State private var saved: EvidenceLinks?
    @State private var work: Task<Void, Never>?
    @State private var error = ""
    private var busy: Bool { work != nil }

    private var current: DecisionContext? {
        let context = DecisionContext(model, page: .inbox)
        return EvidenceResult.current(context) == result ? context : nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Text("How each requirement was checked").font(studio.title)
                Spacer()
                if busy { ProgressView().controlSize(.small) }
                Button("Done") { dismiss() }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
            }
            if let context = current {
                let checks = result.checks(context)
                if !error.isEmpty {
                    HStack {
                        Text(verbatim: error).foregroundColor(studio.colors.warning)
                        Button("Reload links") { load() }.desktopAction(.secondary).disabled(busy)
                    }
                }
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: studio.gap) {
                        VStack(alignment: .leading, spacing: 6) {
                            Text(verbatim: context.task["title"].text).font(.title3.bold()).textSelection(.enabled)
                            Text("Only passing checks that match a requirement count. Your links stay on this Mac. They don’t verify behavior, change your decision or go to agents.")
                                .foregroundColor(studio.muted)
                            if result.requestOnly {
                                Text("This task has no separate requirements. Review the original request below.")
                                    .foregroundColor(studio.colors.warning)
                            }
                            StudioDisclosure("Saved result · " + String(result.candidate.prefix(12))) {
                                Text(verbatim: "Task \(result.taskID) · Attempt \(result.attemptID)\nResult \(result.resultID)\nCandidate \(result.candidate) · Check selection \(result.revision)")
                                    .font(.caption.monospaced()).textSelection(.enabled)
                            }
                        }
                        ForEach(result.criteria.indices, id: \.self) { index in
                            requirement(index, context, checks).studioCard()
                        }
                        let other = checks.filter { $0.requirements.isEmpty }
                        if !other.isEmpty {
                            VStack(alignment: .leading, spacing: 8) {
                                Text("Checks without a matching requirement").font(.headline)
                                Text("You can link a saved run to a requirement for reference.").foregroundColor(studio.muted)
                                ForEach(other) { checkRow($0) }
                            }.studioCard()
                        }
                    }.padding(2)
                }
                Divider()
                HStack {
                    Text("Draft a regression check to test the fix. It won’t run until you queue the task.")
                        .font(.callout).foregroundColor(studio.muted)
                    Spacer()
                    Button("Review decisions") {
                        guard let active = current else { return }
                        dismiss()
                        model.openOverview(.decisions, revision: active.state["revision"].text,
                                           project: result.projectID, task: result.taskID)
                    }.desktopAction(.primary).disabled(busy)
                }
            } else {
                Text("This task or result changed. Close this window and reopen evidence for the current result.")
                    .foregroundColor(studio.colors.warning)
                Spacer()
            }
        }
        .foregroundColor(studio.colors.text)
        .padding(studio.inset).frame(width: 720, height: 610)
        .onAppear { load() }
        .onDisappear { work?.cancel() }
        .desktopDialog()
    }

    private func requirement(_ index: Int, _ context: DecisionContext, _ checks: [RequirementCheck]) -> some View {
        let covered = checks.filter { $0.requirements.contains(index) }
        let links = saved?.links.filter { $0.requirement == index } ?? []
        let choices = checks.filter { check in
            check.requirements.contains(index) || links.contains { $0.source == .check(id: check.id, receipt: check.receiptID) }
        }
        let reported = context.run["result"]["acceptance_rows"].items
        let report = context.single && reported.indices.contains(index) ? reported[index] : J.null
        let unverified = covered.isEmpty || covered.contains { !$0.passed } ||
            report["status"] == "unmet" || report["evidence"].items.contains { $0["kind"] == "not_run" }
        return VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Text(result.requestOnly ? "Request" : "Requirement \(index + 1)").font(.headline)
                Spacer()
                if unverified {
                    StudioBadge("Not verified", .pending)
                } else {
                    StudioBadge("Matching checks passed", .success)
                }
            }
            Text(verbatim: result.criteria[index]).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            if !report.isNull {
                StudioDisclosure("Agent’s assessment · " + report["status"].text) {
                    ForEach(Array(report["evidence"].items.enumerated()), id: \.offset) { _, item in
                        Text(verbatim: desktopWords(item["kind"].text).capitalized + " · " + item["detail"].text)
                            .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
                    }
                }
            }
            if covered.isEmpty { Text("No check matches this requirement uniquely and exactly.").foregroundColor(studio.muted) }
            ForEach(covered) { checkRow($0) }
            ForEach(links, id: \.self) { linked($0, checks) }
            Divider()
            HStack {
                linkMenu(index, checks, links).disabled(saved == nil || busy)
                Spacer()
                if !choices.isEmpty {
                    Menu("Draft regression check") {
                        ForEach(choices) { check in
                            Button { draft(index, check) } label: { Text(verbatim: check.name) }
                        }
                        Button("Use only this requirement") { draft(index, nil) }
                    }.fixedSize().help("Choose a check to include in a new task.")
                } else {
                    Button("Draft regression check") { draft(index, nil) }.desktopAction(.secondary)
                }
            }.frame(minHeight: studio.row).disabled(busy)
        }
    }

    private func checkRow(_ check: RequirementCheck) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack(alignment: .top) {
                Text(verbatim: check.name).font(.headline).textSelection(.enabled)
                Spacer()
                StudioBadge(check.outcome, check.passed ? .success : .neutral)
            }
            Text(verbatim: check.history).font(.callout).foregroundColor(studio.muted)
            if !check.receiptID.isEmpty && check.requirements.count > 1 {
                Text("This run covers \(check.requirements.count) requirements. They share one receipt.").font(.callout)
            }
            if !check.receiptID.isEmpty {
                Text(verbatim: [check.date, "Run " + check.receiptID].filter { !$0.isEmpty }.joined(separator: " · "))
                    .font(.caption.monospaced()).foregroundColor(studio.muted).textSelection(.enabled)
            }
        }
        .padding(studio.gap).frame(maxWidth: .infinity, alignment: .leading)
        .background(studio.colors.canvas, in: RoundedRectangle(cornerRadius: 10))
    }

    private func linkMenu(_ index: Int, _ checks: [RequirementCheck], _ links: [EvidenceLinks.Link]) -> some View {
        Menu("Link a file or check run") {
            Button("Screenshot…") { chooseMedia(index, recording: false) }
            Button("Recording…") { chooseMedia(index, recording: true) }
            Divider()
            ForEach(checks.filter { !$0.requirements.contains(index) && !$0.receiptID.isEmpty }) { check in
                let link = EvidenceLinks.Link(requirement: index, source: .check(id: check.id, receipt: check.receiptID))
                Button { update(adding: link) } label: {
                    Text(verbatim: check.name + " · " + check.outcome)
                }.disabled(links.contains(link))
            }
        }.fixedSize()
    }

    private func linked(_ link: EvidenceLinks.Link, _ checks: [RequirementCheck]) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Divider()
            switch link.source {
            case .check(let id, let receipt):
                VStack(alignment: .leading, spacing: 4) {
                    Text("Linked by you").font(.caption.bold()).foregroundColor(studio.muted)
                    if let check = checks.first(where: { $0.id == id && $0.receiptID == receipt }) {
                        checkRow(check)
                    } else {
                        Text(verbatim: "Earlier or unavailable run · " + receipt).foregroundColor(studio.colors.warning)
                    }
                }
            case .media(let file):
                Label { Text(verbatim: file.url.lastPathComponent).textSelection(.enabled).help(file.path) } icon: {
                    Image(systemName: file.recording ? "film" : "photo")
                }
                Button("Show in Finder") { reveal(file) }.desktopAction(.navigation)
                    .help("Check that this local file is unchanged before showing it in Finder.")
            }
            Button("Remove link") { update(removing: link) }.desktopAction(.destructive)
                .help("Keep the original file or check run.")
        }.disabled(busy)
    }

    private func draft(_ index: Int, _ check: RequirementCheck?) {
        guard let active = current, check == nil || result.checks(active).contains(where: {
            $0.id == check?.id && $0.receiptID == check?.receiptID
        }) else { error = DesktopError.stale.localizedDescription; return }
        if model.newFollowUpDraft(projectID: result.projectID, taskID: result.taskID,
                                  request: result.regressionRequest(at: index, check: check?.name),
                                  criteria: [result.criteria[index]], regressionChecks: check.map { [$0.id] } ?? []) {
            dismiss()
        } else {
            error = model.newTicketBlock ?? "Save your edits, wait for pending requests, then check project setup."
        }
    }

    private func chooseMedia(_ index: Int, recording: Bool) {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = recording ? EvidenceMedia.recordings : EvidenceMedia.screenshots
        panel.resolvesAliases = false
        panel.prompt = "Link"
        panel.message = "Keep the original file in place. Argus Prime saves its path and fingerprint on this Mac to check for changes."
        guard panel.runModal() == .OK, let url = panel.url, current != nil else { return }
        perform {
            let file = try await EvidenceMedia.inspect(url)
            guard file.recording == recording else { throw EvidenceMedia.Failure.unavailable }
            try await save(adding: .init(requirement: index, source: .media(file)))
        }
    }

    private func reveal(_ file: EvidenceMedia) {
        perform {
            guard try await EvidenceMedia.inspect(file.url) == file else { throw EvidenceMedia.Failure.changed }
            try Task.checkCancellation()
            guard current != nil else { throw DesktopError.stale }
            NSWorkspace.shared.activateFileViewerSelecting([file.url])
        }
    }

    private func load() {
        perform { saved = try await model.journal.evidenceLinks(for: result) }
    }

    private func update(adding: EvidenceLinks.Link? = nil, removing: EvidenceLinks.Link? = nil) {
        perform { try await save(adding: adding, removing: removing) }
    }

    private func save(adding: EvidenceLinks.Link?, removing: EvidenceLinks.Link? = nil) async throws {
        try Task.checkCancellation()
        guard let active = current, var next = saved else { throw DesktopError.stale }
        if let adding {
            if case .check(let id, let receipt) = adding.source,
               !result.checks(active).contains(where: { $0.id == id && $0.receiptID == receipt }) {
                throw DesktopError.stale
            }
            if !next.links.contains(adding) { next.links.append(adding) }
        }
        if let removing { next.links.removeAll { $0 == removing } }
        saved = try await model.journal.evidenceLinks(for: result, replacing: saved, with: next)
    }

    private func perform(_ operation: @escaping @MainActor () async throws -> Void) {
        guard !busy, current != nil else { return }
        error = ""
        work = Task {
            defer { work = nil }
            do { try await operation() }
            catch is CancellationError { return }
            catch let failure as EvidenceMedia.Failure { error = failure.localizedDescription }
            catch {
                self.error = "Couldn’t verify the local evidence links. Reload links and check the original file before trying again."
            }
        }
    }
}
