import SwiftUI

extension J {
    var planSourceLabel: String { "Branch " + self["branch"].text + " · Commit " + self["commit"].text }

    var planChangeLabel: String {
        let version = self["source"] == "index" ? "Staged" : "Working file"
        let before = self["before"]["mode"].text, after = self["after"]["mode"].text
        let mode = before.isEmpty || after.isEmpty || before == after ? "" : " · Mode \(before) to \(after)"
        let status = self["status"].present ? " · " + self["status"].text.capitalized : ""
        return self["path"].text + " · " + version + status + mode
    }

    var planReportLabel: String {
        self["name"].text + " · " + desktopWords(self["role"].text).capitalized + " · " + self["provider"].text +
            " · " + self["created_at"].localTime + " · Task " + self["pin"]["task_id"].text
    }

    var planInputCount: String {
        let changes = self["changes"].items.count, reports = self["reports"].items.count
        return "\(changes) \(changes == 1 ? "change" : "changes") · \(reports) \(reports == 1 ? "report" : "reports")"
    }

    /// Exact references without diffs or report contents.
    func planInputLines(_ item: J) -> [String] {
        let brief = planBrief(item)
        var lines = [String]()
        for change in brief["changes"].items {
            let after = change["after"]
            lines.append("Change · \(change.planChangeLabel) · \(after.isNull ? "Deleted" : after["sha256"].text)")
        }
        for report in brief["reports"].items {
            let pin = report["pin"]
            lines.append("Report · \(report.planReportLabel) · Version \(pin["revision"].text) · \(pin["sha256"].text)")
        }
        return lines
    }
}

struct PlanInputScope: Equatable {
    let identity: DesktopIdentity
    let route: DesktopBinding
    let thread: J

    @MainActor func isCurrent(_ model: DesktopModel) -> Bool {
        model.planClient?.identity == identity && model.preparationRoute == route
    }

    @MainActor func read(_ model: DesktopModel, request: J, editing head: J? = nil) async throws -> J {
        guard isCurrent(model), let client = model.planClient else { throw DesktopError.stale }
        let status = try await client.readPlan(thread, lookup: ["kind": "inputs", "request": request])
        guard !Task.isCancelled, isCurrent(model), let inputs = status.planInputs(for: request, editing: head)
        else { throw DesktopError.stale }
        return inputs
    }
}

private struct PlanInputAsk: Equatable {
    let id = UUID()
    let scope: PlanInputScope
    let head: J
    let request: J
    var group = ""
    var change: J = .null
    var report: J = .null
}

private func inputFailure(_ error: Error) -> String {
    error is DesktopError ? error.localizedDescription : "Couldn’t read these inputs. Refresh the plan and try again."
}

struct PlanInputComparison {
    let head: J
    let project: J
    let inputs: J
    let date: Date

    func applies(to status: J) -> Bool {
        head == status["review"]["head"] && project.matches(status["project"], "project_version", "repository_digest")
    }

    func reportIssue(in status: J) -> String? {
        applies(to: status) ? status.savedReportIssue(in: inputs["reports"].items) : nil
    }

    func summary(for plan: J) -> String {
        let moved = !plan["handoff"]["source"].sameCheckout(inputs["source"])
        let changed = inputs["changes"].items.filter { $0["state"] != "unchanged" }.count +
            zip(plan.planReports, inputs["reports"].items).filter { !$0.1.isCurrentReport($0.0) }.count
        let time = date.formatted(date: .omitted, time: .standard)
        var differences = moved ? ["The branch or commit is different"] : []
        if changed > 0 { differences.append("\(changed) selected \(changed == 1 ? "input is" : "inputs are") different or unavailable") }
        return "Compared at \(time) · " + (differences.isEmpty ? "The selected inputs match" : differences.joined(separator: ". ")) +
            ". Later changes are not shown."
    }
}

@MainActor
private struct PlanDiff: View {
    let text: String
    var includeBlocked = false
    var include: (() -> Void)?
    @State private var page = 0
    @Environment(\.studio) private var studio

    var body: some View {
        let chunk = text.dropFirst(page * 4096).prefix(4096)
        let more = chunk.endIndex < text.endIndex
        VStack(alignment: .leading, spacing: studio.rowGap) {
            Text(verbatim: String(chunk)).font(studio.code).textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
            if page > 0 || more {
                HStack {
                    Button("Previous") { page -= 1 }.disabled(page == 0)
                    Text("Page \(page + 1)")
                    Button("Next") { page += 1 }.disabled(!more)
                }
            }
            if let include {
                if more { Text("Go to the last page before you include this change.").font(studio.secondary) }
                Button("Include this change", action: include).disabled(more || includeBlocked)
            }
        }
    }
}

@MainActor
private struct PlanChangeDetail: View {
    let change: J
    var title = "Saved diff"
    @Environment(\.studio) private var studio

    var body: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            Text(verbatim: change.planChangeLabel).textSelection(.enabled)
            StudioDisclosure(title) {
                PlanDiff(text: change["diff"].text)
                ForEach(["before", "after"], id: \.self) { side in
                    let content = change[side]
                    Text(verbatim: side.capitalized + " · " + (content.isNull ? "No file" :
                        "\(content["bytes"].number ?? 0) bytes · Mode \(content["mode"].text) · SHA-256 \(content["sha256"].text)"))
                }.font(studio.secondary).textSelection(.enabled)
            }
        }
    }
}

@MainActor
private struct PlanReportDetail: View {
    let report: J
    @Environment(\.studio) private var studio

    var body: some View {
        let pin = report["pin"]
        VStack(alignment: .leading, spacing: studio.rowGap) {
            Text(verbatim: report.planReportLabel).textSelection(.enabled)
            StudioDisclosure("Report reference") {
                Text(verbatim: "Run \(pin["attempt_id"].text)\nReport \(pin["result_id"].text)\nDocument \(pin["document_id"].text)\nVersion \(pin["revision"].text)\nSHA-256 \(pin["sha256"].text)")
                    .font(studio.code).textSelection(.enabled)
            }
        }
    }
}

@MainActor
struct PlanBriefView: View {
    let brief: J
    @Environment(\.studio) private var studio

    var body: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            notes("Constraints", "constraints")
            notes("Decisions", "decisions")
            notes("Open questions", "open_questions")
            Text("Unfinished changes").fontWeight(.semibold)
            if brief["changes"].items.isEmpty { Text("None") }
            ForEach(brief["changes"].items, id: \.["path"].text) { PlanChangeDetail(change: $0) }
            Text("Saved reports").fontWeight(.semibold)
            if brief["reports"].items.isEmpty { Text("None") }
            ForEach(brief["reports"].items, id: \.["pin"]["document_id"].text) { PlanReportDetail(report: $0) }
        }
    }

    @ViewBuilder private func notes(_ title: String, _ key: String) -> some View {
        let entries = brief[key].items.map(\.text)
        Text(verbatim: title).fontWeight(.semibold)
        if entries.isEmpty { Text("None") }
        ForEach(entries.indices, id: \.self) { Text(verbatim: "• " + entries[$0]) }
    }
}

@MainActor
struct PlanRetention: View {
    let plan: J
    let thread: J
    @Environment(\.studio) private var studio

    var body: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            if plan.hasPlanInputs {
                Text("What this version saves").font(studio.body.weight(.semibold))
                Text(verbatim: plan["handoff"]["source"].isNull ? "Source not reviewed" : plan["handoff"]["source"].planSourceLabel)
                    .textSelection(.enabled)
                Text(verbatim: "Your text · \(plan.planChanges.count) full diffs · \(plan.planReports.count) report references")
                Text("Saved versions stay in this workspace and can appear in its backups. Terminal output, report contents and files you did not include stay out. Saving does not change your files or start work.")
                if let size = plan.planBytes(thread: thread) {
                    Text(verbatim: "Uses \(size) of \(planByteLimit) bytes").font(studio.secondary)
                }
            } else {
                Text("Text only. This version does not record a branch, commit, unfinished change or report.")
            }
        }
    }
}

@MainActor
struct SavedPlanInputs: View {
    @ObservedObject var model: DesktopModel
    let scope: PlanInputScope
    let status: J
    let enabled: Bool
    @Binding var comparison: PlanInputComparison?
    @State private var ask: PlanInputAsk?
    @State private var failure = ""
    @Environment(\.studio) private var studio

    private var plan: J { status["review"]["plan"] }
    private var head: J { status["review"]["head"] }
    private var asking: Bool { ask != nil && ask?.head == head }

    var body: some View {
        let source = plan["handoff"]["source"]
        VStack(alignment: .leading, spacing: studio.rowGap) {
            Text("Reviewed source").font(studio.body.weight(.semibold))
            Text(verbatim: source.planSourceLabel + " · Chat v\(source["chat_version"].number ?? 0)").textSelection(.enabled)
            Text("This version keeps its original brief, diffs and report references. Newer work never replaces them.")
            recording
            if let issue = status.savedReportIssue { Text(verbatim: issue).foregroundColor(studio.colors.warning) }
            if let comparison, comparison.applies(to: status) {
                results(comparison)
            } else {
                Text("Not compared with the current source.")
            }
            if asking {
                HStack {
                    ProgressView("Comparing…").controlSize(.small)
                    Button("Cancel comparison") { ask = nil }
                }
            } else if plan["repository_digest"] != status["project"]["repository_digest"] {
                Text("The project now uses another folder or repository. You cannot compare this version.")
            } else if !status["project"]["eligible"].flag {
                Text("To compare this version, open its verified project Chat.")
            } else {
                Button("Compare with current source") { compare() }.disabled(!enabled)
            }
            if !failure.isEmpty { Text(verbatim: failure).foregroundColor(studio.colors.warning) }
        }.studioCard()
        .onChange(of: head) { _ in
            ask = nil
            failure = ""
        }
        .task(id: ask) {
            guard let ask else { return }
            do {
                let inputs = try await scope.read(model, request: ask.request)
                guard self.ask == ask else { return }
                guard plan.matchesPlanComparison(inputs) else { throw DesktopError.invalid }
                comparison = PlanInputComparison(head: ask.head, project: ask.request, inputs: inputs, date: Date())
                self.ask = nil
            } catch {
                guard !Task.isCancelled, self.ask == ask else { return }
                self.ask = nil
                failure = inputFailure(error) + " The saved version is unchanged."
            }
        }
    }

    @ViewBuilder private var recording: some View {
        switch status["context"]["recording"].text {
        case "newer_output":
            Text("The Chat has newer output. It is not part of this version.").foregroundColor(studio.colors.warning)
        case "no_newer_output":
            Text("No newer terminal output is recorded. This does not show that the brief covers every message.")
        default:
            Text("The recording is unavailable. The saved inputs remain here.")
        }
    }

    private func compare() {
        guard enabled, scope.isCurrent(model) else { return }
        // A report problem still blocks decisions until a new result replaces it.
        if comparison?.reportIssue(in: status) == nil { comparison = nil }
        failure = ""
        ask = PlanInputAsk(scope: scope, head: head, request: [
            "project_version": status["project"]["project_version"],
            "repository_digest": status["project"]["repository_digest"],
            "changes": [], "reports": [], "compare": head
        ])
    }

    @ViewBuilder private func results(_ comparison: PlanInputComparison) -> some View {
        let source = comparison.inputs["source"]
        Text(verbatim: comparison.summary(for: plan))
        if !plan["handoff"]["source"].sameCheckout(source) {
            Text(verbatim: "Current source · " + source.planSourceLabel).textSelection(.enabled)
        }
        ForEach(comparison.inputs["changes"].items, id: \.["path"].text) { row in
            switch row["state"].text {
            case "unchanged": Text(verbatim: row.planChangeLabel + " · Unchanged")
            case "changed":
                Text(verbatim: row["path"].text + " · Changed after Save").foregroundColor(studio.colors.warning)
                PlanChangeDetail(change: row["change"], title: "Current diff, not saved")
            default:
                Text(verbatim: row.planChangeLabel + " · " + row["reason"].text).foregroundColor(studio.colors.warning)
            }
        }
        ForEach(Array(zip(plan.planReports, comparison.inputs["reports"].items)), id: \.0["pin"]["document_id"].text) { report, row in
            let current = row.isCurrentReport(report)
            Text(verbatim: "Report “" + report["name"].text + "” " + (current ? "is current" : row["state"].reportChange))
                .foregroundColor(current ? studio.colors.text : studio.colors.warning)
        }
    }
}

@MainActor
struct PlanInputsEditor: View {
    @ObservedObject var model: DesktopModel
    let scope: PlanInputScope
    @Binding var draft: J
    let status: J
    @State private var ask: PlanInputAsk?
    @State private var answer: J = .null
    @State private var failure = ""
    @State private var group = ""
    @State private var path = ""
    @State private var version = ""
    @State private var task = ""
    @Environment(\.studio) private var studio

    private var proposed: J { status.proposedPlan(draft) }
    private var groups: [J] { status.newPlanGroups(draft) }
    private var source: J { draft["handoff"]["source"] }
    private var projectID: String { scope.thread["project_id"].text }
    private var ready: Bool {
        scope.isCurrent(model) && status["project"]["eligible"].flag && draft["expected_head"] == status["head"] &&
            draft.matches(status["project"], "project_version", "repository_digest")
    }
    private var current: PlanInputAsk? {
        guard let ask, ready, ask.scope == scope, ask.head == status["head"],
              ask.group.isEmpty || groups.contains(where: { $0.id == ask.group }),
              DesktopRequest.samePlan(ask.request, proposed.planInputRequest(adding: ask.change, report: ask.report))
        else { return nil }
        return ask
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Reviewed inputs").font(studio.body.weight(.semibold))
            if !draft.hasPlanInputs {
                Text("Text only. Review the project source to add a brief, unfinished changes or saved reports.")
            } else if source.isNull {
                Text("Saved changes and reports were not copied to this revision. Review the project source, then select them again.")
            } else {
                Text(verbatim: source.planSourceLabel).textSelection(.enabled)
            }
            HStack {
                Button("Review project source") { request() }.disabled(!ready)
                if draft.hasPlanInputs && !status["review"]["plan"].hasPlanInputs {
                    Button("Remove reviewed inputs") {
                        reset()
                        var next = draft.fields
                        next["handoff"] = nil
                        draft = .object(next)
                    }
                }
            }
            if !failure.isEmpty { Text(verbatim: failure).foregroundColor(studio.colors.warning) }
            if let ask = current {
                if answer.isNull {
                    HStack {
                        ProgressView("Reading the selected inputs…").controlSize(.small)
                        Button("Cancel review") { reset() }
                    }
                } else { review(ask) }
            } else if ask != nil {
                Text("Your selection or the project changed. Review the input again.").foregroundColor(studio.colors.warning)
            }
            if draft.hasPlanInputs {
                if groups.isEmpty { Text("Select a new group to write its brief. Linked drafts keep their original brief.") }
                ForEach(groups, id: \.id) { brief($0) }
                if !source.isNull && !groups.isEmpty { choices }
            }
        }.textFieldStyle(.roundedBorder)
        .task(id: ask) {
            guard let ask else { return }
            do {
                let inputs = try await scope.read(model, request: ask.request, editing: ask.head)
                if self.ask == ask { answer = inputs }
            } catch {
                guard !Task.isCancelled, self.ask == ask else { return }
                reset()
                failure = inputFailure(error) + " Your edits are kept."
            }
        }
    }

    private func reset() {
        ask = nil
        answer = .null
        failure = ""
    }

    private func request(group: String = "", change: J = .null, report: J = .null) {
        reset()
        let request = proposed.planInputRequest(adding: change, report: report)
        guard ready, request.validPlanInputRequest else {
            failure = "Select a project-relative file or saved report that is not already included. Use up to 8 of each."
            return
        }
        ask = PlanInputAsk(scope: scope, head: status["head"], request: request, group: group, change: change, report: report)
    }

    @ViewBuilder private func review(_ ask: PlanInputAsk) -> some View {
        let outdated = draft.outdatedPlanInputs(answer, reviewed: proposed)
        VStack(alignment: .leading, spacing: studio.rowGap) {
            if !source.sameCheckout(answer["source"]) || !outdated.isEmpty {
                Text(verbatim: "Current source · " + answer["source"].planSourceLabel).textSelection(.enabled)
                if !outdated.isEmpty {
                    Text("Using this source removes the inputs below from your edits. Each one changed, is unavailable or came from another branch or commit. Copy anything you need first.")
                        .foregroundColor(studio.colors.warning)
                    ForEach(outdated.indices, id: \.self) { index in
                        Text(verbatim: removalLabel(outdated[index])).textSelection(.enabled)
                    }
                }
                Button(outdated.isEmpty ? "Use this source" :
                        "Use this source and remove \(outdated.count) \(outdated.count == 1 ? "input" : "inputs")") {
                    let inputs = answer
                    // Omitted groups are not part of the request, so check that their inputs still match the list shown.
                    guard current == ask, DesktopRequest.samePlan(
                        .array(draft.outdatedPlanInputs(inputs, reviewed: proposed)), .array(outdated)) else { return }
                    var next = draft
                    next.usePlanSource(inputs["source"], removing: outdated)
                    if ask.change.isNull && ask.report.isNull || !outdated.isEmpty { reset() }
                    draft = next
                }
            } else if !ask.change.isNull, let row = answer["changes"].items.last {
                Text(verbatim: "For " + draft.row("items", ask.group).draftTitle)
                if row["change"].isNull {
                    Text(verbatim: row.planChangeLabel + " · " + row["reason"].text).foregroundColor(studio.colors.warning)
                } else {
                    Text(verbatim: row["change"].planChangeLabel).textSelection(.enabled)
                    let issue = included(row["change"], as: "changes", in: ask.group).planSizeIssue(thread: scope.thread)
                    if let issue { Text(verbatim: issue).foregroundColor(studio.colors.warning) }
                    PlanDiff(text: row["change"]["diff"].text, includeBlocked: issue != nil) {
                        include(row["change"], as: "changes", ask)
                    }.id(ask.id)
                }
            } else if !ask.report.isNull, let row = answer["reports"].items.last {
                Text(verbatim: "For " + draft.row("items", ask.group).draftTitle)
                if row["report"].isNull {
                    Text(verbatim: "This report " + row["state"].reportChange + ". Select another version.")
                        .foregroundColor(studio.colors.warning)
                } else {
                    PlanReportDetail(report: row["report"])
                    let issue = included(row["report"], as: "reports", in: ask.group).planSizeIssue(thread: scope.thread)
                    if let issue { Text(verbatim: issue).foregroundColor(studio.colors.warning) }
                    Button("Include this report") { include(row["report"], as: "reports", ask) }.disabled(issue != nil)
                }
            } else {
                Text("The branch, commit and included inputs still match your review.")
            }
            Button("Close review") { reset() }
        }.studioCard()
    }

    private func removalLabel(_ removal: J) -> String {
        let input = removal["input"], items = draft["items"].items
        let index = items.firstIndex { $0["id"] == removal["item_id"] } ?? 0
        let title = draft.row("items", removal["item_id"].text).draftTitle
        let omitted = proposed.planBrief(["id": removal["item_id"]]).isNull
        return "Group \(index + 1)" + (title.isEmpty ? "" : " · " + title) + (omitted ? " · Not included in Save" : "") + " · " +
            (removal["kind"] == "changes" ? input.planChangeLabel : input.planReportLabel)
    }

    private func included(_ input: J, as key: String, in group: String) -> J {
        var next = proposed
        next.updateBrief(draft.row("items", group)) { $0[key] = .array($0[key].items + [input]) }
        return next
    }

    private func include(_ input: J, as key: String, _ ask: PlanInputAsk) {
        guard current == ask, included(input, as: key, in: ask.group).planSizeIssue(thread: scope.thread) == nil else { return }
        var next = draft
        next.updateBrief(draft.row("items", ask.group)) { $0[key] = .array($0[key].items + [input]) }
        reset()
        path = ""
        version = ""
        draft = next
    }

    private func brief(_ item: J) -> some View {
        let brief = draft.planBrief(item)
        return VStack(alignment: .leading, spacing: studio.rowGap) {
            Text(verbatim: "Brief · " + (item.draftTitle.isEmpty ? "Untitled group" : item.draftTitle)).font(studio.body.weight(.semibold))
            Text("The brief also records this group’s scope, exclusions and exact requests. An empty list records None.")
                .font(studio.secondary)
            notes("Constraints", "constraint", "constraints", item)
            notes("Decisions", "decision", "decisions", item)
            notes("Open questions", "open question", "open_questions", item)
            ForEach(brief["changes"].items, id: \.["path"].text) { change in
                PlanChangeDetail(change: change, title: "Reviewed diff")
                Button("Remove change") { remove(change, from: "changes", item) }
            }
            ForEach(brief["reports"].items, id: \.["pin"]["document_id"].text) { report in
                PlanReportDetail(report: report)
                Button("Remove report") { remove(report, from: "reports", item) }
            }
        }.studioCard()
    }

    private func remove(_ input: J, from key: String, _ item: J) {
        reset()
        draft.updateBrief(item) { brief in brief[key] = .array(brief[key].items.filter { $0 != input }) }
    }

    @ViewBuilder private func notes(_ title: String, _ name: String, _ key: String, _ item: J) -> some View {
        let entries = draft.planBrief(item)[key].items
        Text(verbatim: title).fontWeight(.semibold)
        ForEach(entries.indices, id: \.self) { index in
            HStack {
                TextField(title, text: Binding(get: {
                    let notes = draft.planBrief(item)[key].items
                    return notes.indices.contains(index) ? notes[index].text : ""
                }, set: { value in
                    var notes = draft.planBrief(item)[key].items
                    guard notes.indices.contains(index), !notes[index].text.utf8.elementsEqual(value.utf8) else { return }
                    notes[index] = .string(value)
                    draft.updateBrief(item) { $0[key] = .array(notes) }
                }))
                Button("Remove") {
                    var notes = draft.planBrief(item)[key].items
                    guard notes.indices.contains(index) else { return }
                    notes.remove(at: index)
                    draft.updateBrief(item) { $0[key] = .array(notes) }
                }.accessibilityLabel("Remove \(name) \(index + 1)")
            }
        }
        Button("Add " + name) {
            draft.updateBrief(item) { $0[key] = .array($0[key].items + [""]) }
        }.disabled(entries.count >= planNoteLimit)
    }

    private var choices: some View {
        let chosen = groups.first { $0.id == group }
        let tasks = model.state["tasks"].items.filter { $0["project_id"].text == projectID }
        return VStack(alignment: .leading, spacing: studio.rowGap) {
            Text("Add an input").font(studio.body.weight(.semibold))
            Picker("Input group", selection: $group) {
                Text("Choose a group").tag("")
                ForEach(groups, id: \.id) { Text(verbatim: $0.draftTitle.isEmpty ? $0.id : $0.draftTitle).tag($0.id) }
            }
            Text("Unfinished change").fontWeight(.semibold)
            TextField("Project-relative file path", text: $path)
            Picker("File version", selection: $version) {
                Text("Choose a version").tag("")
                Text("Staged").tag("index")
                Text("Working file").tag("working")
            }
            Button("Review change") {
                request(group: group, change: ["path": .string(path), "source": .string(version)])
            }.disabled(!ready || chosen == nil || path.isEmpty || version.isEmpty)
            Text("Saved report").fontWeight(.semibold)
            Picker("Report task", selection: $task) {
                Text("Choose a task").tag("")
                ForEach(tasks, id: \.id) { Text(verbatim: $0["title"].text + " · " + $0.id).tag($0.id) }
            }
            if tasks.contains(where: { $0.id == task }) {
                PlanReportPicker(model: model, scope: ReportScope(identity: scope.identity, projectID: projectID, taskID: task),
                                 included: Set(proposed.planReports.map { $0["pin"]["document_id"].text }),
                                 enabled: ready && chosen != nil) { entry in
                    request(group: group, report: [
                        "task_id": .string(entry.scope.taskID), "attempt_id": .string(entry.attemptID),
                        "result_id": .string(entry.resultID), "document_id": .string(entry.id),
                        "revision": .string(entry.revision), "sha256": .string(entry.sha256)
                    ])
                }.id(task)
            }
        }.studioCard()
        .onChange(of: [group, path, version, task]) { _ in reset() }
    }
}

private struct PlanReportRead: Equatable {
    let scope: ReportScope
    let cursors: [String]
    let retry: Int
}

@MainActor
private struct PlanReportPicker: View {
    @ObservedObject var model: DesktopModel
    let scope: ReportScope
    let included: Set<String>
    let enabled: Bool
    let review: (ReportEntry) -> Void
    @State private var cursors: [String] = []
    @State private var retry = 0
    @State private var page: ReportPage?
    @State private var failure = ""
    @Environment(\.studio) private var studio

    var body: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            if !failure.isEmpty {
                Text(verbatim: failure).foregroundColor(studio.colors.warning)
                Button("Reload reports") { retry += 1 }
            } else if let page {
                if page.documents.isEmpty { Text(cursors.isEmpty ? "No reports saved for this task." : "No more saved reports.") }
                ForEach(page.documents) { entry in
                    Text(verbatim: entry.name + " · " + desktopWords(entry.role).capitalized + " · " +
                        WorkspaceTicket.providerName(entry.provider) + " · " + J.string(entry.createdAt).localTime)
                    if let reason = unavailable(entry) {
                        Text(verbatim: reason).font(studio.secondary).foregroundColor(studio.muted)
                    } else {
                        Button("Review report version") { review(entry) }.disabled(!enabled)
                            .accessibilityLabel(Text(verbatim: "Review report version " + entry.name))
                    }
                }
                if !cursors.isEmpty || page.nextCursor != nil {
                    HStack {
                        Button("Previous page") { cursors.removeLast() }.disabled(cursors.isEmpty)
                        Text("Page \(cursors.count + 1)")
                        Button("Next page") { if let next = page.nextCursor { cursors.append(next) } }
                            .disabled(page.nextCursor == nil)
                    }
                }
            } else {
                ProgressView("Loading reports…").controlSize(.small)
            }
        }
        .task(id: PlanReportRead(scope: scope, cursors: cursors, retry: retry)) {
            page = nil
            failure = ""
            do {
                let result = try await scope.page(model, source: nil, cursor: cursors.last)
                if let next = result.nextCursor, cursors.contains(next) { throw DesktopError.invalid }
                if !Task.isCancelled { page = result }
            } catch {
                if !Task.isCancelled {
                    failure = error is DesktopError || error is ReportUnavailable
                        ? error.localizedDescription : "Couldn’t load the saved reports. Try again."
                }
            }
        }
    }

    private func unavailable(_ entry: ReportEntry) -> String? {
        if included.contains(entry.id) { return "Already included" }
        if entry.superseded { return "Older version. You cannot include it." }
        if entry.revision.isEmpty { return "No published version. You cannot include it." }
        return nil
    }
}
