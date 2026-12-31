import Foundation

let planByteLimit = 65_536
private let planInputLimit = 8
let planNoteLimit = 32

extension J {
    var hasPlanInputs: Bool { fields["handoff"] != nil }
    var planChanges: [J] { self["handoff"]["briefs"].items.flatMap { $0["changes"].items } }
    var planReports: [J] { self["handoff"]["briefs"].items.flatMap { $0["reports"].items } }

    private func hasExactly(_ keys: String...) -> Bool { Set(fields.keys) == Set(keys) }

    private func list(_ key: String) -> [J]? {
        if case .array(let rows)? = fields[key] { return rows }
        return nil
    }

    private var validPlanPath: Bool {
        guard text.allSatisfy(\.isASCII), (1...1024).contains(text.utf8.count),
              text.rangeOfCharacter(from: CharacterSet.controlCharacters.union(CharacterSet(charactersIn: "\\:*?["))) == nil
        else { return false }
        return text.split(separator: "/", omittingEmptySubsequences: false).allSatisfy { part in
            !part.isEmpty && !part.hasSuffix(".") && !part.hasSuffix(" ") && ![".git", "git~1"].contains(part.lowercased())
        }
    }

    private var validPlanSelection: Bool { self["path"].validPlanPath && self["source"].oneOf("index", "working") }

    private var validPlanCapture: Bool {
        let branch = self["branch"], commit = self["commit"].text.utf8
        guard hasExactly("branch", "commit", "chat_version", "output_end"), branch.present, branch.text.utf8.count <= 255,
              branch.text.rangeOfCharacter(from: .controlCharacters) == nil,
              commit.count == 40, commit.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }),
              let version = self["chat_version"].number, let end = self["output_end"].number else { return false }
        return version > 0 && end >= 0
    }

    private var validPlanContent: Bool {
        hasExactly("mode", "bytes", "sha256") && self["mode"].oneOf("100644", "100755") &&
            (self["bytes"].number ?? -1) >= 0 && self["sha256"].validWorkspaceKey
    }

    private var validPlanChange: Bool {
        let before = self["before"], after = self["after"]
        guard hasExactly("path", "source", "status", "before", "after", "diff"), validPlanSelection,
              before.isNull || before.validPlanContent, after.isNull || after.validPlanContent,
              before != after, !self["diff"].text.isEmpty else { return false }
        return self["status"].text == (before.isNull ? "added" : after.isNull ? "deleted" : "modified")
    }

    private var validPlanReportPin: Bool {
        guard hasExactly("task_id", "attempt_id", "result_id", "document_id", "revision", "sha256"),
              self["document_id"].planUUID, self["sha256"].validWorkspaceKey else { return false }
        return ["task_id", "attempt_id", "result_id", "revision"].allSatisfy {
            self[$0].present && self[$0].text.utf8.count <= 256
        }
    }

    private var validPlanReport: Bool {
        hasExactly("pin", "name", "format", "role", "provider", "created_at") && self["pin"].validPlanReportPin &&
            has("name", "role", "provider", "created_at") && self["format"].oneOf("markdown", "html")
    }

    private static func distinctPlanInputs(changes: [J], pins: [J]) -> Bool {
        changes.count <= planInputLimit && pins.count <= planInputLimit &&
            Set(changes.map { $0["path"].text.lowercased() }).count == changes.count &&
            Set(pins.map { $0["document_id"].text.lowercased() }).count == pins.count
    }

    var planInputsIssue: String? {
        guard let handoff = fields["handoff"] else { return nil }
        let refresh = "Review the project source again."
        guard handoff.hasExactly("format", "source", "briefs"), handoff["format"] == "chat_inputs_v1",
              let briefs = handoff.list("briefs") else { return refresh }
        guard !handoff["source"].isNull else { return "Choose Review project source before you save this version." }
        guard handoff["source"].validPlanCapture else { return refresh }
        var items = Set<String>()
        for brief in briefs {
            let item = row("items", brief["item_id"].text)
            guard brief.hasExactly("item_id", "constraints", "decisions", "open_questions", "changes", "reports"),
                  item["selected"].flag, items.insert(item.id).inserted,
                  let changes = brief.list("changes"), changes.allSatisfy(\.validPlanChange),
                  let reports = brief.list("reports"), reports.allSatisfy(\.validPlanReport) else { return refresh }
            for key in ["constraints", "decisions", "open_questions"] {
                guard let notes = brief.list(key), notes.count <= planNoteLimit,
                      notes.allSatisfy({ $0.present && $0.text.utf8.count <= 2_000 }) else {
                    return "Complete or remove each constraint, decision and open question. Use up to 32 of each, 2,000 bytes per entry."
                }
            }
        }
        guard Self.distinctPlanInputs(changes: planChanges, pins: planReports.map { $0["pin"] }) else {
            return "Include up to 8 changes and 8 reports. Use each file and report once."
        }
        return nil
    }

    func planBytes(thread: J) -> Int? {
        guard let version = self["expected_head"].isNull ? 0 : self["expected_head"]["version"].number, version < Int64.max
        else { return nil }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes]
        let payload: [J] = [thread, .int(version + 1), self]
        return try? encoder.encode(payload).count
    }

    func planSizeIssue(thread: J) -> String? {
        guard let size = planBytes(thread: thread) else { return "Refresh the project and plan version." }
        if size <= planByteLimit { return nil }
        if !hasPlanInputs { return "Keep the complete plan within 64 KB." }
        return "This plan uses \(size) of \(planByteLimit) bytes. Remove a change or shorten a brief."
    }

    func planBrief(_ item: J) -> J {
        self["handoff"]["briefs"].items.first { $0["item_id"] == item["id"] } ?? .null
    }

    // The host writes this text into the Idea. Both copies must match byte for byte.
    func planDescription(for item: J) -> String {
        var text = item["scope"].text + "\n\nExclusions\n" + item["exclusions"].text
        let brief = planBrief(item)
        guard !brief.isNull else { return text }
        let requests = item["request_ids"].items.map { row("requests", $0.text)["text"].text }
        func notes(_ key: String) -> [String] { brief[key].items.map(\.text) }
        for (heading, entries) in [("Requirements", requests), ("Constraints", notes("constraints")),
                                   ("Decisions", notes("decisions")), ("Open questions", notes("open_questions"))] {
            text += "\n\n" + heading + (entries.isEmpty ? "\nNone" : entries.map { "\n- " + $0 }.joined())
        }
        return text
    }
}

extension J {
    private static func emptyBrief(_ item: J) -> J {
        ["item_id": item["id"], "constraints": [], "decisions": [], "open_questions": [], "changes": [], "reports": []]
    }

    mutating func updateBrief(_ item: J, _ edit: (inout J) -> Void) {
        var briefs = self["handoff"]["briefs"].items
        let index = briefs.firstIndex { $0["item_id"] == item["id"] }
        var brief = index.map { briefs[$0] } ?? Self.emptyBrief(item)
        edit(&brief)
        if let index { briefs[index] = brief } else { briefs.append(brief) }
        self["handoff"]["briefs"] = .array(briefs)
    }

    mutating func removePlanGroup(_ item: J) {
        self["items"] = .array(self["items"].items.filter { $0.id != item.id }.map { group in
            var next = group
            if group["prerequisite_id"] == item["id"] { next["prerequisite_id"] = .null }
            return next
        })
        guard hasPlanInputs else { return }
        self["handoff"]["briefs"] = .array(self["handoff"]["briefs"].items.filter { $0["item_id"] != item["id"] })
    }

    /// Keeps written notes, except for groups that already have a draft. The user must choose the source, changes and reports again.
    func revisedPlanInputs(in status: J) -> J {
        let unlinked = self["handoff"]["briefs"].items.filter { status.planItem($0["item_id"])["link"].isNull }
        let briefs = unlinked.map { saved -> J in
            var brief = saved
            brief["changes"] = []
            brief["reports"] = []
            return brief
        }
        return ["format": "chat_inputs_v1", "source": .null, "briefs": .array(briefs)]
    }

    func newPlanGroups(_ plan: J) -> [J] {
        plan.selectedPlanItems.filter { planItem($0["id"])["link"].isNull }
    }

    func proposedPlan(_ draft: J) -> J {
        guard draft.hasPlanInputs else { return draft }
        var plan = draft
        plan["handoff"]["briefs"] = .array(newPlanGroups(draft).map(draft.submittedBrief))
        return plan
    }

    private func submittedBrief(_ item: J) -> J {
        let brief = planBrief(item)
        return brief.isNull ? Self.emptyBrief(item) : brief
    }

    /// A saved plan omits the briefs of deselected and already linked groups. An omitted brief matches only when it is empty.
    func matchesSavedEdits(_ draft: J) -> Bool {
        guard hasPlanInputs, draft.hasPlanInputs else { return DesktopRequest.samePlan(draft, self) }
        var submitted = draft
        submitted["handoff"]["briefs"] = .array(self["handoff"]["briefs"].items.map {
            draft.submittedBrief(row("items", $0["item_id"].text))
        })
        return DesktopRequest.samePlan(submitted, self) && draft["handoff"]["briefs"].items.allSatisfy { brief in
            DesktopRequest.samePlan(brief, submittedBrief(["id": brief["item_id"]]))
        }
    }

    func briefIssue(_ plan: J) -> String? {
        guard plan.hasPlanInputs else {
            return self["review"]["plan"].hasPlanInputs
                ? "The saved plan has reviewed inputs. Choose Review project source before you save a revision." : nil
        }
        let complete = plan.selectedPlanItems.allSatisfy { item in
            plan.planBrief(item).isNull != planItem(item["id"])["link"].isNull
        }
        return complete ? nil : "Refresh the plan. Only new selected groups can have a brief."
    }

    func matchesPlanBriefs(_ rows: [J], version: Int64) -> Bool {
        guard hasPlanInputs else { return true }
        return zip(self["items"].items, rows).allSatisfy { item, row in
            let unlinkedAtSave = row["link"].isNull || (row["link"]["origin_version"].number ?? 0) >= version
            return planBrief(item).isNull != (item["selected"].flag && unlinkedAtSave)
        }
    }

    func planInputRequest(adding change: J = .null, report: J = .null) -> J {
        var changes = planChanges.map { saved -> J in ["path": saved["path"], "source": saved["source"]] }
        var pins = planReports.map { $0["pin"] }
        if !change.isNull { changes.append(change) }
        if !report.isNull { pins.append(report) }
        return ["project_version": self["project_version"], "repository_digest": self["repository_digest"],
                "changes": .array(changes), "reports": .array(pins)]
    }

    /// Returns nil when the reply is for another project version, or for another plan version than the edits started from.
    func planInputs(for request: J, editing head: J? = nil) -> J? {
        guard self["project"]["eligible"].flag,
              self["project"].matches(request, "project_version", "repository_digest") else { return nil }
        if let head, self["head"] != head { return nil }
        return self["inputs"]
    }

    var validPlanInputRequest: Bool {
        guard let changes = list("changes"), let pins = list("reports"),
              fields.count == (fields["compare"] == nil ? 4 : 5),
              (self["project_version"].number ?? 0) > 0, self["repository_digest"].validWorkspaceKey,
              changes.allSatisfy({ $0.hasExactly("path", "source") && $0.validPlanSelection }),
              pins.allSatisfy(\.validPlanReportPin), Self.distinctPlanInputs(changes: changes, pins: pins)
        else { return false }
        guard let head = fields["compare"] else { return true }
        return head.validPlanHead && changes.isEmpty && pins.isEmpty
    }

    private func validPlanChangeRow(comparing: Bool) -> Bool {
        guard hasExactly("item_id", "path", "source", "state", "reason", "plan_bytes", "change"), validPlanSelection,
              comparing ? self["item_id"].planUUID : self["item_id"].isNull,
              let bytes = self["plan_bytes"].number, self["reason"].isString else { return false }
        let change = self["change"]
        if self["state"].oneOf("not_unfinished", "excluded", "unreviewable", "unavailable") {
            return change.isNull && bytes == 0 && self["reason"].present
        }
        return (comparing ? self["state"].oneOf("unchanged", "changed") : self["state"] == "available") &&
            self["reason"].text.isEmpty && bytes > 0 && change.validPlanChange && change.matches(self, "path", "source")
    }

    private func validPlanReportRow(attached: Bool) -> Bool {
        guard hasExactly("item_id", "pin", "state", "plan_bytes", "report"), self["pin"].validPlanReportPin,
              attached ? self["item_id"].planUUID : self["item_id"].isNull,
              let bytes = self["plan_bytes"].number else { return false }
        let report = self["report"]
        if self["state"].oneOf("changed", "superseded", "unavailable") { return report.isNull && bytes == 0 }
        return self["state"] == "current" && bytes > 0 && report.validPlanReport &&
            DesktopRequest.samePlan(report["pin"], self["pin"])
    }

    func matchesPlanInputs(_ request: J) -> Bool {
        let comparing = request.fields["compare"] != nil
        let limits: J = ["plan_bytes": .int(Int64(planByteLimit)), "changes": .int(Int64(planInputLimit)),
                         "reports": .int(Int64(planInputLimit))]
        guard request.validPlanInputRequest, hasExactly("compared", "source", "changes", "reports", "limits"),
              self["compared"] == request["compare"], self["source"].validPlanCapture, self["limits"] == limits,
              let changes = list("changes"), changes.allSatisfy({ $0.validPlanChangeRow(comparing: comparing) }),
              let reports = list("reports"), reports.allSatisfy({ $0.validPlanReportRow(attached: comparing) })
        else { return false }
        let pins = reports.map { $0["pin"] }
        if comparing { return Self.distinctPlanInputs(changes: changes, pins: pins) }
        let selections = changes.map { row -> J in ["path": row["path"], "source": row["source"]] }
        return DesktopRequest.samePlan(.array(selections), request["changes"]) &&
            DesktopRequest.samePlan(.array(pins), request["reports"])
    }

    private func matchesPlanReports(_ rows: [J]) -> Bool {
        let saved = self["handoff"]["briefs"].items.flatMap { brief in
            brief["reports"].items.map { (brief["item_id"], $0["pin"]) }
        }
        return rows.count == saved.count && zip(rows, saved).allSatisfy { row, saved in
            row["item_id"] == saved.0 && DesktopRequest.samePlan(row["pin"], saved.1)
        }
    }

    func matchesPlanComparison(_ inputs: J) -> Bool {
        let saved = self["handoff"]["briefs"].items.flatMap { brief in
            brief["changes"].items.map { (brief["item_id"], $0) }
        }
        let rows = inputs["changes"].items
        guard rows.count == saved.count, matchesPlanReports(inputs["reports"].items) else { return false }
        return zip(rows, saved).allSatisfy { row, saved in
            guard row["item_id"] == saved.0, row.matches(saved.1, "path", "source") else { return false }
            if row["change"].isNull { return true }
            return row["change"].matches(saved.1, "before", "after") == (row["state"] == "unchanged")
        }
    }

    func matchesPlanContext(_ plan: J) -> Bool {
        guard hasExactly("recording", "output_end", "reports"), let reports = list("reports"),
              reports.allSatisfy({ $0.validPlanReportRow(attached: true) }), plan.matchesPlanReports(reports)
        else { return false }
        guard let end = self["output_end"].number else {
            return self["output_end"].isNull && self["recording"] == "unavailable"
        }
        let newer = end > (plan["handoff"]["source"]["output_end"].number ?? 0)
        return end >= 0 && self["recording"].text == (newer ? "newer_output" : "no_newer_output")
    }

    // More output after the first newer output does not change what the user reviewed.
    var planDecisionView: J {
        guard fields["context"] != nil else { return self }
        var status = self
        status["context"]["output_end"] = .null
        return status
    }

    /// A report that changed after Save blocks new decisions on this version.
    var savedReportIssue: String? { savedReportIssue(in: self["context"]["reports"].items) }

    func savedReportIssue(in rows: [J]) -> String? {
        for (report, row) in zip(self["review"]["plan"].planReports, rows) where !row.isCurrentReport(report) {
            return "The saved report “\(report["name"].text)” \(row["state"].reportChange). Choose Revise plan and select a report again. Version \(self["review"]["head"]["version"].number ?? 0) stays unchanged."
        }
        return nil
    }

    func isCurrentReport(_ saved: J) -> Bool {
        self["state"] == "current" && DesktopRequest.samePlan(self["report"], saved)
    }

    var reportChange: String {
        switch text {
        case "superseded": return "was replaced"
        case "unavailable": return "is unavailable"
        default: return "changed"
        }
    }

    // Swift treats differently encoded names as equal. Git does not.
    func sameCheckout(_ source: J) -> Bool {
        ["branch", "commit"].allSatisfy { key in
            self[key].present && self[key].text.utf8.elementsEqual(source[key].text.utf8)
        }
    }

    private func groupedPlanInputs(_ kind: String) -> [J] {
        self["handoff"]["briefs"].items.flatMap { brief in
            brief[kind].items.map { input -> J in
                ["item_id": brief["item_id"], "kind": .string(kind), "input": input]
            }
        }
    }

    /// Returns each input that using the new source removes from this draft, with its group.
    /// Another checkout removes every diff. Otherwise, request order pairs each reviewed input with its row.
    func outdatedPlanInputs(_ inputs: J, reviewed plan: J) -> [J] {
        let moved = !self["handoff"]["source"].sameCheckout(inputs["source"])
        let changes = moved ? groupedPlanInputs("changes") :
            zip(plan.groupedPlanInputs("changes"), inputs["changes"].items)
                .filter { !DesktopRequest.samePlan($0.0["input"], $0.1["change"]) }.map(\.0)
        let reports = zip(plan.groupedPlanInputs("reports"), inputs["reports"].items)
            .filter { !DesktopRequest.samePlan($0.0["input"], $0.1["report"]) }.map(\.0)
        return changes + reports
    }

    mutating func usePlanSource(_ source: J, removing outdated: [J]) {
        let briefs = self["handoff"]["briefs"].items.map { saved -> J in
            var brief = saved
            for kind in ["changes", "reports"] {
                let removed = outdated.filter { $0["item_id"] == saved["item_id"] && $0["kind"].text == kind }
                brief[kind] = .array(saved[kind].items.filter { input in
                    !removed.contains { DesktopRequest.samePlan($0["input"], input) }
                })
            }
            return brief
        }
        self["handoff"] = ["format": "chat_inputs_v1", "source": source, "briefs": .array(briefs)]
    }
}
