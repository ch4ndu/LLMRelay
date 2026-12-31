import SwiftUI

extension DesktopIdentity {
    func planKey(_ thread: J) -> String { instanceKey + "/" + incarnation + "/" + thread.planReference }
}

struct PlanIdeaCheck {
    let binding: DesktopBinding
    let identity: DesktopIdentity
    let status: J

    @MainActor func conversion(for input: J, model: DesktopModel) -> J? {
        let origin = model.state.planOrigin(idea: input.id), source = origin["source"]
        let row = status.planItem(source["item_id"]), project = status["project"]
        guard model.binding == binding, model.planClient?.identity == identity, !model.workspaceIndex.restoreHeld,
              status.matchesOrigin(origin), row["state"] == "editable", row["blocked"] == false,
              row["link"]["idea_version"] == input["expected_version"], source["thread"]["project_id"] == input["project_id"],
              project["project_version"] == model.state.row("projects", input["project_id"].text)["version"],
              project["repository_digest"] == status["review"]["plan"]["repository_digest"] else { return nil }
        return ["kind": "convert_chat_idea", "source": source, "project_version": project["project_version"],
                "prerequisite": row["prerequisite"]]
    }
}

@MainActor
struct LinkedIdeaReview: View {
    @ObservedObject var model: DesktopModel
    let link: J
    var checked: Binding<PlanIdeaCheck?>? = nil
    @State private var check: PlanIdeaCheck?
    @State private var failure = ""
    @State private var retry = 0
    @Environment(\.studio) private var studio

    var body: some View {
        let source = link["source"], thread = source["thread"]
        VStack(alignment: .leading, spacing: studio.rowGap) {
            ChatPlanButton(model: model, thread: thread, link: link)
            if let check, check.binding == model.binding, check.status.matchesOrigin(link) {
                let row = check.status.planItem(source["item_id"])
                let plan = check.status["review"]["plan"]
                let suggestion = plan.row("items", source["item_id"].text)
                Text(verbatim: "Approved suggestion · " + suggestion.draftTitle + ". Later edits have their own version.")
                let brief = plan.planBrief(suggestion)
                if !brief.isNull {
                    Text(verbatim: "Reviewed inputs · " + plan["handoff"]["source"].planSourceLabel + " · " + brief.planInputCount +
                        ". Open the original Chat plan to review them.").textSelection(.enabled)
                }
                if row["blocked"].flag {
                    Text(verbatim: check.status.holdMessage(row)).foregroundColor(studio.colors.warning)
                } else if row["prerequisite"]["task_id"].present {
                    Text(verbatim: check.status.prerequisiteLabel(row, in: model.state))
                } else { Text("No prerequisite") }
                if check.status["project"]["repository_digest"] != plan["repository_digest"] {
                    Text("The project folder changed. Conversion is unavailable.").foregroundColor(studio.colors.warning)
                }
            } else {
                Text(verbatim: failure.isEmpty ? "Checking the original decision…" : failure)
            }
            Button("Recheck draft") { model.refresh(); retry += 1 }.disabled(model.busy)
        }.font(studio.secondary)
        .task(id: PlanRead(route: model.binding, lookup: link, retry: retry)) {
            let binding = model.binding
            if let checked { checked.wrappedValue = nil }
            check = nil
            failure = ""
            do {
                guard let client = model.planClient else { throw DesktopError.unavailable }
                let status = try await client.readPlan(thread, lookup: ["kind": "idea", "idea_id": link["idea_id"]])
                guard !Task.isCancelled, binding == model.binding, model.identity == client.identity,
                      model.state.planOrigin(idea: link["idea_id"].text) == link,
                      status.matchesOrigin(link), status.planLinksMatch(model.state),
                      status["project"]["project_version"] == model.state.row("projects", thread["project_id"].text)["version"]
                else { throw DesktopError.stale }
                let verified = PlanIdeaCheck(binding: binding, identity: client.identity, status: status)
                check = verified
                if let checked { checked.wrappedValue = verified }
            } catch {
                if !Task.isCancelled { failure = "Couldn’t verify the source. Recheck before converting." }
            }
        }
    }
}

private struct PlanLocation: Identifiable {
    let id = UUID()
    let identity: DesktopIdentity
    let route: DesktopBinding
    let thread: J
    let link: J

    var lookup: J {
        if link.isNull { return ["kind": "review"] }
        if link["task_id"].present { return ["kind": "task", "task_id": link["task_id"]] }
        return ["kind": "idea", "idea_id": link["idea_id"]]
    }
}

@MainActor
struct ChatPlanButton: View {
    @ObservedObject var model: DesktopModel
    let thread: J
    var link: J = .null
    @State private var location: PlanLocation?

    var body: some View {
        let disabled = model.busy || model.confirmation != nil || model.planClient == nil || !model.terminalOwner.isEmpty ||
            (link.isNull && model.chatBlock() != nil)
        Button(link.isNull ? "Plan tasks" : "Original Chat plan · v\(link["source"]["head"]["version"].number ?? 0)") {
            guard !disabled, let identity = model.planClient?.identity,
                  !link.isNull || model.chatTarget?.row(in: model.state).planThread == thread else { return }
            location = PlanLocation(identity: identity, route: model.preparationRoute, thread: thread, link: link)
        }.disabled(disabled)
        .help(model.terminalOwner.isEmpty ? "Review the saved project plan" : "Disconnect the terminal first")
        .sheet(item: $location) { location in
            ChatPlanSheet(model: model, location: location).interactiveDismissDisabled()
        }
    }
}

extension J {
    var planUUID: Bool { deliveryUUID && text != "00000000-0000-0000-0000-000000000000" }
    var planThread: J { ["project_id": self["project_id"], "chat_id": self["id"], "epoch": self["epoch"]] }
    var validPlanThread: Bool {
        fields.count == 3 && self["project_id"].planUUID && self["chat_id"].planUUID && self["epoch"].planUUID
    }
    var validPlanHead: Bool {
        fields.count == 2 && (self["version"].number ?? 0) > 0 && self["digest"].validWorkspaceKey
    }
    var validPlanSource: Bool {
        fields.count == 3 && self["thread"].validPlanThread && self["head"].validPlanHead && self["item_id"].planUUID
    }
    var validPlanPin: Bool {
        fields.count == 2 && self["task_id"].boundedIdentifier && (self["version"].number ?? 0) > 0
    }
    var planReference: String {
        "--project " + self["project_id"].text + " --chat " + self["chat_id"].text + " --epoch " + self["epoch"].text
    }
    var planStatusCommand: String { "agentpane workflow chat-plan-status " + planReference }
    var unconfirmedPlan: String {
        "Delivery remains unconfirmed. Nothing was resent. Inspect the saved plan read-only in this workspace. Add --version N for an earlier version.\n" + planStatusCommand
    }
    var planSupported: Bool { if case .array = self["chat_plan_origins"] { return true }; return false }
    var invalidPlanOrigins: Bool { fields["chat_plan_origins"] != nil && !planSupported }

    func ideaRow(_ id: String) -> J {
        guard !id.isEmpty else { return .null }
        return self["ideas"].items.first { $0.id.caseInsensitiveCompare(id) == .orderedSame } ?? .null
    }

    func planOrigin(idea id: String) -> J {
        self["chat_plan_origins"].items.first { $0["idea_id"].text.caseInsensitiveCompare(id) == .orderedSame } ?? .null
    }

    func planOrigin(task id: String) -> J {
        self["chat_plan_origins"].items.first { $0["task_id"].matchesIdentifier(.string(id)) } ?? .null
    }

    var validPlanOrigins: Bool {
        guard let value = fields["chat_plan_origins"] else { return true }
        guard case .array(let origins) = value, origins.count <= self["ideas"].items.count + self["tasks"].items.count
        else { return false }
        let ideas = Dictionary(uniqueKeysWithValues: self["ideas"].items.map { ($0.id.lowercased(), $0) })
        let tasks = Dictionary(uniqueKeysWithValues: self["tasks"].items.map { ($0.id, $0) })
        var seen = Set<String>(), converted = Set<String>(), items = Set<String>(), digests = [String: J]()
        for origin in origins {
            let source = origin["source"], idea = origin["idea_id"].text.lowercased(), task = origin["task_id"]
            guard origin.fields.count == 3, origin.fields["task_id"] != nil, origin["idea_id"].planUUID,
                  source.validPlanSource, seen.insert(idea).inserted,
                  items.insert(source["thread"].planReference + source["item_id"].text.lowercased()).inserted
            else { return false }
            let version = source["thread"].planReference + "/" + String(source["head"]["version"].number ?? 0)
            if let previous = digests[version], previous != source["head"]["digest"] { return false }
            digests[version] = source["head"]["digest"]
            let project = source["thread"]["project_id"]
            if task.isNull {
                guard ideas[idea]?["project_id"] == project else { return false }
            } else {
                guard ideas[idea] == nil, task.boundedIdentifier, converted.insert(task.text).inserted,
                      tasks[task.text]?["project_id"] == project else { return false }
            }
        }
        return true
    }

    var selectedPlanItems: [J] { self["items"].items.filter { $0["selected"].flag } }

    func planIssue(thread: J) -> String? {
        let prior = self["expected_head"], requests = self["requests"].items, items = self["items"].items
        let version = prior["version"].number ?? 0
        guard fields.count == (hasPlanInputs ? 6 : 5), fields["expected_head"] != nil, prior.isNull || prior.validPlanHead,
              version < Int64.max, (self["project_version"].number ?? 0) > 0, self["repository_digest"].validWorkspaceKey
        else { return "Refresh the project and plan version." }
        guard (1...32).contains(requests.count), (1...32).contains(items.count) else {
            return "Add requests and groups, up to 32 of each."
        }
        var ids = Set<String>(), remaining = Set<String>()
        for request in requests {
            guard request.fields.count == 2, request["id"].planUUID, ids.insert(request.id.lowercased()).inserted,
                  request["text"].present else { return "Enter text for every request." }
            remaining.insert(request.id)
        }
        for item in items {
            guard item.fields.count == 9, item["id"].planUUID, ids.insert(item.id.lowercased()).inserted,
                  case .bool = item["selected"], item.fields["prerequisite_id"] != nil,
                  !item["request_ids"].items.isEmpty,
                  item["request_ids"].items.allSatisfy({ remaining.remove($0.text) != nil })
            else { return "Assign each request once and give every group at least one request." }
            guard item.has("title", "rationale", "scope", "exclusions", "finish_line"),
                  item.draftTitle == item["title"].text, item.draftTitle.unicodeScalars.count <= 200,
                  J.validDraftContent(description: planDescription(for: item), criteria: [item["finish_line"].text]) else {
                return hasPlanInputs
                    ? "Complete each group. Trim titles to 200 characters, the scope, exclusions, requests and brief to 16 KB together, and finish line to 2,000 bytes."
                    : "Complete each group. Trim titles to 200 characters, scope and exclusions to 16 KB together, and finish line to 2,000 bytes."
            }
            var next = item["prerequisite_id"], chain: Set<String> = [item.id]
            while !next.isNull {
                let parent = row("items", next.text)
                guard !parent.isNull, chain.insert(parent.id).inserted else {
                    return "Choose a group in this plan and remove any prerequisite cycle."
                }
                next = parent["prerequisite_id"]
            }
        }
        guard remaining.isEmpty else { return "Choose a group for every request." }
        guard !selectedPlanItems.isEmpty else { return "Select at least one draft." }
        return planInputsIssue ?? planSizeIssue(thread: thread)
    }

    func planItem(_ id: J) -> J { self["items"].items.first { $0["item_id"] == id } ?? .null }

    func holdMessage(_ row: J) -> String {
        let plan = self["review"]["plan"]
        let required = row["link"].fields["prerequisite_id"] ?? plan.row("items", row["item_id"].text)["prerequisite_id"]
        let parent = planItem(required)
        let name = plan.row("items", required.text).draftTitle
        let reason: String
        switch parent["state"].text {
        case "unlinked", "editable": reason = "Create the prerequisite’s Backlog task first."
        case "rejected": reason = "The prerequisite was rejected. You can still reject this draft in Ideas."
        case "deleted": reason = "The prerequisite task was deleted. You can still reject this draft in Ideas."
        default: reason = "The prerequisite task is unavailable. Review its original decision."
        }
        return "Conversion held for \(name.isEmpty ? required.text : name). " + reason
    }

    func prerequisiteLabel(_ row: J, in snapshot: J) -> String {
        let pin = row["prerequisite"], id = pin["task_id"].text
        return "Prerequisite · \(id) · \(snapshot.row("tasks", id)["title"].text) · v\(pin["version"].number ?? 0)"
    }

    func selectionIssue(_ plan: J) -> String? {
        for item in plan.selectedPlanItems where planItem(item["id"])["link"].isNull {
            let required = item["prerequisite_id"]
            if required.isNull { continue }
            let parent = planItem(required)
            if parent["link"].isNull {
                if !plan.row("items", required.text)["selected"].flag { return "Select the prerequisite in this batch." }
            } else if !parent["state"].oneOf("editable", "converted") {
                return "The prerequisite for “\(item.draftTitle)” is unavailable. Skip this new draft or revise its prerequisite."
            }
        }
        return nil
    }

    var validPlanQuery: Bool {
        let lookup = self["lookup"], thread = self["thread"]
        guard fields.count == 2, thread.validPlanThread else { return false }
        switch lookup["kind"].text {
        case "review": return lookup.fields.count == 1 || (lookup.fields.count == 2 && (lookup["version"].number ?? 0) > 0)
        case "idea": return lookup.fields.count == 2 && lookup["idea_id"].planUUID
        case "task": return lookup.fields.count == 2 && lookup["task_id"].boundedIdentifier
        case "operation":
            let command = lookup["command"]
            let request = DesktopRequest(path: "/api/operation", body: ["kind": "workflow", "command": command])
            guard lookup.fields.count == 2, command["operation_id"].planUUID else { return false }
            if command.validPlanCommand { return thread == command["thread"] }
            guard request.validIdeaCommand else { return false }
            if command["kind"] == "convert_chat_idea" { return thread == command["source"]["thread"] }
            if command["kind"] == "delete_idea" { return true }
            let entries = command["ideas"].items
            return entries.count == 1 && entries[0]["project_id"] == thread["project_id"] && entries[0]["expected_version"] != 0
        case "inputs": return lookup.fields.count == 2 && lookup["request"].validPlanInputRequest
        default: return false
        }
    }

    var validPlanCommand: Bool {
        guard fields.count == 4, self["operation_id"].planUUID, self["thread"].validPlanThread else { return false }
        if self["kind"] == "save_chat_plan" { return self["plan"].planIssue(thread: self["thread"]) == nil }
        return self["kind"].oneOf("approve_chat_plan", "create_chat_drafts") && self["head"].validPlanHead
    }

    func matchesPlanResult(_ command: J) -> Bool {
        let detail = self["detail"], head = command["head"], saving = command["kind"] == "save_chat_plan"
        let creating = command["kind"] == "create_chat_drafts"
        let selected = detail["selected"].items, drafts = detail["drafts"].items
        guard command.validPlanCommand, fields.count == 6, self["operation_id"] == command["operation_id"],
              self["entity_kind"] == "chat_plan", self["entity_id"] == command["thread"]["chat_id"],
              self["state"] == (saving ? "saved" : creating ? "created" : "approved"),
              detail.fields.count == 5, detail["thread"] == command["thread"], detail["original_operation_id"].planUUID,
              detail["digest"].validWorkspaceKey, (1...32).contains(selected.count), selected.allSatisfy(\.planUUID),
              Set(selected.map { $0.text.lowercased() }).count == selected.count, case .array = detail["drafts"],
              drafts.count == (creating ? selected.count : 0),
              Set(drafts.map { $0["idea_id"].text.lowercased() }).count == drafts.count,
              zip(drafts, selected).allSatisfy({ draft, id in
                  draft.fields.count == 2 && draft["item_id"] == id && draft["idea_id"].planUUID
              })
        else { return false }
        if saving {
            let plan = command["plan"]
            return self["version"].number == (plan["expected_head"]["version"].number ?? 0) + 1 &&
                selected == plan.selectedPlanItems.map { $0["id"] }
        }
        return head["version"] == self["version"] && head["digest"] == detail["digest"]
    }

    private func validPlanRows(_ rows: [J], version: Int64, latest: Int64) -> Bool {
        let review = self["review"], groups = review["plan"]["items"].items
        guard rows.count == groups.count else { return false }
        var ideas = Set<String>(), tasks = Set<String>()
        for (item, row) in zip(groups, rows) {
            let state = row["state"], link = row["link"], pin = row["prerequisite"]
            guard row.fields.count == 5, row["item_id"] == item["id"], row.fields["link"] != nil,
                  row.fields["prerequisite"] != nil, pin.isNull || pin.validPlanPin else { return false }
            if link.isNull {
                guard state == "unlinked", review["creation_id"].isNull || !item["selected"].flag else { return false }
            } else {
                let task = link["task_id"], taskVersion = link["task_version"]
                guard link.fields.count == 6, link["idea_id"].planUUID, ideas.insert(link["idea_id"].text.lowercased()).inserted,
                      let origin = link["origin_version"].number, (1...latest).contains(origin),
                      origin > version || link["prerequisite_id"] == item["prerequisite_id"],
                      origin != version || (item["selected"].flag && review["creation_id"].present),
                      review["creation_id"].isNull || !item["selected"].flag || origin <= version,
                      link.fields["prerequisite_id"] != nil, link["prerequisite_id"].isNull || link["prerequisite_id"].planUUID,
                      (link["idea_version"].number ?? 0) >= (state == "editable" ? 1 : 2),
                      link.fields["task_id"] != nil, link.fields["task_version"] != nil else { return false }
                if task.isNull {
                    guard state.oneOf("editable", "rejected"), taskVersion.isNull else { return false }
                } else {
                    guard task.boundedIdentifier, tasks.insert(task.text).inserted,
                          taskVersion.isNull ? state == "deleted" :
                            state.oneOf("converted", "unavailable") && (taskVersion.number ?? 0) > 0 else { return false }
                }
            }
            let required = link.isNull ? item["prerequisite_id"] : link["prerequisite_id"]
            let blocked = required.present && pin.isNull && state.oneOf("editable", "unlinked")
            guard row["blocked"] == .bool(blocked) else { return false }
            // A later link can point to a prerequisite added after this historical version.
            let parent = planItem(required)
            if !required.isNull && parent.isNull && (link["origin_version"].number ?? 0) > version { continue }
            if parent["state"] == "converted" {
                guard pin["task_id"] == parent["link"]["task_id"], pin["version"] == parent["link"]["task_version"]
                else { return false }
            } else if !pin.isNull { return false }
        }
        return true
    }

    func matchesPlanRead(_ query: J) -> Bool {
        let lookup = query["lookup"], project = self["project"], head = self["head"], review = self["review"]
        let inputs = fields["inputs"], context = fields["context"]
        guard query.validPlanQuery, fields.count == 6 + (inputs == nil ? 0 : 1) + (context == nil ? 0 : 1),
              (inputs != nil) == (lookup["kind"] == "inputs"), self["thread"] == query["thread"], project.fields.count == 4,
              (project["project_version"].number ?? 0) > 0, project["repository_digest"].validWorkspaceKey,
              case .bool = project["eligible"], case .bool = project["recording_available"],
              !project["eligible"].flag || project["recording_available"].flag,
              fields["head"] != nil, head.isNull ? project["recording_available"].flag : head.validPlanHead,
              fields["review"] != nil, let receipt = fields["receipt"], case .array(let rows) = self["items"],
              rows.count <= 32 else { return false }
        if let inputs {
            return review.isNull && receipt.isNull && rows.isEmpty && context == nil && inputs.matchesPlanInputs(lookup["request"])
        }
        if lookup["kind"] == "operation" {
            guard review.isNull, context == nil else { return false }
            if receipt.isNull { return rows.isEmpty }
            let request = DesktopRequest(path: "/api/operation", body: ["kind": "workflow", "command": lookup["command"]])
            return !head.isNull && !rows.isEmpty && request.matchesPlanReceipt(receipt)
        }
        guard receipt.isNull else { return false }
        if review.isNull { return context == nil && head.isNull && rows.isEmpty && lookup == ["kind": "review"] }
        let plan = review["plan"], saved = review["head"]
        guard let latest = head["version"].number, let version = saved["version"].number,
              saved.validPlanHead, version <= latest, version != latest || saved == head,
              review.fields.count == 9, review["actor_key"] == "human_control", review["save_id"].planUUID,
              review["saved_at"].present, plan.planIssue(thread: query["thread"]) == nil,
              (plan["expected_head"]["version"].number ?? 0) == version - 1,
              review["creation_id"].isNull || !review["approval_id"].isNull,
              validPlanRows(rows, version: version, latest: latest), plan.matchesPlanBriefs(rows, version: version),
              plan.hasPlanInputs ? context?.matchesPlanContext(plan) == true : context == nil else { return false }
        for (key, time) in [("approval_id", "approved_at"), ("creation_id", "created_at")] {
            guard let id = review.fields[key], let date = review.fields[time],
                  id.isNull ? date.isNull : id.planUUID && date.present else { return false }
        }
        switch lookup["kind"].text {
        case "review": return version == (lookup["version"].number ?? latest)
        case "idea", "task":
            return rows.contains { row in
                let link = row["link"]
                guard link["origin_version"] == saved["version"] else { return false }
                return lookup["kind"] == "idea"
                    ? link["idea_id"].text.lowercased() == lookup["idea_id"].text.lowercased()
                    : link["task_id"].matchesIdentifier(lookup["task_id"])
            }
        default: return false
        }
    }

    func matchesOrigin(_ origin: J) -> Bool {
        let source = origin["source"], row = planItem(source["item_id"])
        return source.validPlanSource && self["thread"] == source["thread"] && self["review"]["head"] == source["head"] &&
            row["link"]["origin_version"] == source["head"]["version"] &&
            row["link"]["idea_id"].text.lowercased() == origin["idea_id"].text.lowercased() &&
            row["link"]["task_id"] == origin["task_id"]
    }

    func planLinksMatch(_ snapshot: J) -> Bool {
        guard snapshot.planSupported else { return false }
        for origin in snapshot["chat_plan_origins"].items where origin["source"]["thread"] == self["thread"] {
            let row = planItem(origin["source"]["item_id"])
            if row.isNull {
                guard (origin["source"]["head"]["version"].number ?? 0) > (self["review"]["head"]["version"].number ?? 0),
                      !self["head"].isNull else { return false }
            } else if row["link"]["idea_id"].text.lowercased() != origin["idea_id"].text.lowercased() { return false }
        }
        for row in self["items"].items {
            let link = row["link"]
            if link.isNull { continue }
            let id = link["idea_id"].text, idea = snapshot.ideaRow(id)
            let task = snapshot.row("tasks", link["task_id"].text), origin = snapshot.planOrigin(idea: id)
            if row["state"].oneOf("rejected", "deleted") {
                guard idea.isNull, task.isNull, origin.isNull else { return false }
                continue
            }
            let source = origin["source"]
            guard source["thread"] == self["thread"], source["item_id"] == row["item_id"],
                  source["head"]["version"] == link["origin_version"], origin["task_id"] == link["task_id"],
                  link["origin_version"] != self["review"]["head"]["version"] || source["head"] == self["review"]["head"]
            else { return false }
            if row["state"] == "editable" {
                guard idea["version"] == link["idea_version"] else { return false }
                if idea["version"] == 1 && source["head"] == self["review"]["head"] {
                    let item = self["review"]["plan"].row("items", row["item_id"].text)
                    guard idea["title"].text.utf8.elementsEqual(item.draftTitle.utf8),
                          idea["description"].text.utf8.elementsEqual(self["review"]["plan"].planDescription(for: item).utf8),
                          idea["acceptance_criteria"] == [item["finish_line"]], idea["priority"] == 0,
                          idea["selection"].isNull else { return false }
                }
            } else {
                guard task["version"] == link["task_version"] else { return false }
                let available = !task["archived"].flag && task["lifecycle"] != "cancelled" && !snapshot.endBlocksWork(task)
                guard available == (row["state"] == "converted") else { return false }
            }
        }
        return true
    }

    func confirmsPlanReceipt(_ receipt: J, command: J, source: J) -> Bool {
        let review = self["review"], detail = receipt["detail"]
        if command.validPlanCommand {
            let saving = command["kind"] == "save_chat_plan", creating = command["kind"] == "create_chat_drafts"
            let key = saving ? "save_id" : creating ? "creation_id" : "approval_id"
            let selected = review["plan"].selectedPlanItems
            guard review["head"]["digest"] == detail["digest"], review["head"]["version"] == receipt["version"],
                  review[key] == detail["original_operation_id"], selected.map({ $0["id"] }) == detail["selected"].items,
                  !saving || DesktopRequest.samePlan(review["plan"], command["plan"])
            else { return false }
            if !creating { return true }
            let mapping = selected.map { item -> J in
                ["item_id": item["id"], "idea_id": planItem(item["id"])["link"]["idea_id"]]
            }
            return detail["drafts"] == .array(mapping)
        }
        let row = planItem(source["item_id"]), link = row["link"]
        let input = command["ideas"].items.first ?? command
        let id = command["kind"] == "save_ideas" ? input["id"] : command["idea_id"]
        guard source["head"] == review["head"], link["origin_version"] == source["head"]["version"],
              link["idea_id"].text.lowercased() == id.text.lowercased(),
              let version = link["idea_version"].number, let expected = input["expected_version"].number,
              version > expected else { return false }
        switch command["kind"].text {
        case "delete_idea": return row["state"] == "rejected" && link["idea_version"] == receipt["version"]
        case "save_ideas": return version > expected + 1 || row["state"] == "editable"
        case "convert_chat_idea":
            let pin = command["prerequisite"], required = link["prerequisite_id"]
            guard version == expected + 1, row["state"].oneOf("converted", "deleted", "unavailable"),
                  link["task_id"].matchesIdentifier(receipt["entity_id"]),
                  link["task_version"].isNull || (link["task_version"].number ?? 0) >= (receipt["version"].number ?? 0)
            else { return false }
            if required.isNull { return pin.isNull }
            let parent = planItem(required)["link"]
            return parent["task_id"].matchesIdentifier(pin["task_id"]) &&
                (parent["task_version"].isNull || (parent["task_version"].number ?? 0) >= (pin["version"].number ?? 0))
        default: return false
        }
    }
}

private struct PlanRead: Equatable {
    let route: DesktopBinding
    let lookup: J
    let retry: Int
}

@MainActor
private struct ChatPlanSheet: View {
    @ObservedObject var model: DesktopModel
    let location: PlanLocation
    @Environment(\.studio) private var studio
    @Environment(\.dismiss) private var dismiss
    @State private var lookup: J = .null
    @State private var retry = 0
    @State private var verified: PlanRead?
    @State private var status: J = .null
    @State private var comparison: J = .null
    @State private var draft: J = .null
    @State private var failure = ""
    @State private var confirmation = ""
    @State private var leaving = false
    @State private var inputComparison: PlanInputComparison?
    @State private var keepingSaved = false

    private var thread: J { location.thread }
    private var key: String { location.identity.planKey(thread) }
    private var read: PlanRead {
        PlanRead(route: model.binding, lookup: lookup.isNull ? location.lookup : lookup, retry: retry)
    }
    private var review: J { status["review"] }
    private var plan: J { review["plan"] }
    private var head: J { review["head"] }
    private var version: Int64 { head["version"].number ?? 0 }
    private var latest: Int64 { status["head"]["version"].number ?? 0 }
    private var projectID: String { thread["project_id"].text }
    private var inputScope: PlanInputScope {
        PlanInputScope(identity: location.identity, route: location.route, thread: thread)
    }
    private var reportIssue: String? { status.savedReportIssue ?? inputComparison?.reportIssue(in: status) }
    private var here: Bool {
        guard model.planClient?.identity == location.identity, model.preparationRoute == location.route,
              model.visibleProjectID.isEmpty || model.visibleProjectID == projectID else { return false }
        if location.link.isNull { return model.chatTarget?.row(in: model.state).planThread == thread }
        return model.state.planOrigin(idea: location.link["idea_id"].text) == location.link
    }
    private var current: Bool { here && verified == read && !model.busy && model.confirmation == nil }
    private var canWrite: Bool {
        current && location.link.isNull && head == status["head"] && status["project"]["eligible"].flag &&
            model.chatBlock() == nil && model.state.chatProject(projectID) != nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Text(draft.isNull ? "Review plan" : "Plan tasks").font(studio.title)
                Spacer()
                Button("Refresh") { confirmation = ""; inputComparison = nil; model.refresh(); retry += 1 }.disabled(model.busy)
                Button("Close") {
                    if draft.isNull { dismiss() } else { leaving = true }
                }.keyboardShortcut(.cancelAction).disabled(model.busy)
            }
            if !here {
                Text("The workspace or project changed. Return to the original project to continue.")
            } else {
                Text(verbatim: model.state.row("projects", projectID)["display_name"].text).font(studio.body.weight(.semibold))
                Text("Only the text and inputs you select here are saved. The project plan is separate from Chat and stays after recording deletion. The local human CLI can read it with this reference.")
                Text(verbatim: thread.planReference).textSelection(.enabled).font(studio.secondary)
                if model.pending != nil {
                    Text("Delivery unconfirmed. Close this sheet and choose Check request status. Nothing will be resent automatically.")
                        .foregroundColor(studio.colors.warning)
                } else if !model.busy && !failure.isEmpty {
                    Text(verbatim: failure).foregroundColor(studio.colors.warning)
                } else if !model.busy && verified == nil && !model.message.isEmpty {
                    Text(verbatim: model.message + " Refresh the plan before confirming again.").foregroundColor(studio.colors.warning)
                } else if model.busy || verified != read {
                    ProgressView("Checking saved version…").controlSize(.small)
                } else if !model.message.isEmpty {
                    Text(verbatim: model.message).font(studio.secondary).textSelection(.enabled)
                }
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        if !draft.isNull {
                            let edits = Binding(get: { draft }, set: { if here && !model.busy { update($0) } })
                            Group {
                                PlanEditor(draft: edits, status: status)
                                PlanInputsEditor(model: model, scope: inputScope, draft: edits, status: status)
                            }.disabled(model.busy || model.pending != nil || status.isNull)
                            save
                        } else if !status.isNull {
                            savedVersion
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading).padding(3)
                }
            }
        }.padding(studio.inset).frame(minWidth: 570, idealWidth: 680, minHeight: 460, idealHeight: 660)
        .onAppear {
            if location.link.isNull, let edits = model.chatPlanEdits[key] { update(edits) }
        }
        .onDisappear { model.trackEdits(location.id, name: "Chat plan", dirty: false) }
        .task(id: read) { await load(read) }
        .alert("Keep unsaved plan edits?", isPresented: $leaving) {
            Button("Continue editing", role: .cancel) {}
            Button("Keep for this session") { dismiss() }
            Button("Discard edits", role: .destructive) { update(.null); dismiss() }
        } message: {
            Text("Reopen Plan tasks in this Chat to resume. Unsaved edits last only until you quit the app.")
        }
    }

    private func load(_ request: PlanRead) async {
        verified = nil
        failure = ""
        do {
            guard here, let client = model.planClient else { throw DesktopError.stale }
            let result = try await client.readPlan(thread, lookup: request.lookup)
            guard request == read, here, !Task.isCancelled,
                  result["project"]["project_version"] == model.state.row("projects", projectID)["version"],
                  result.planLinksMatch(model.state),
                  location.link.isNull || request.lookup != location.lookup || result.matchesOrigin(location.link)
            else { throw DesktopError.stale }
            if !review.isNull && head != result["review"]["head"] { comparison = review }
            if !DesktopRequest.samePlan(status.planDecisionView, result.planDecisionView) { confirmation = "" }
            status = result
            verified = request
        } catch {
            guard !Task.isCancelled, request == read else { return }
            confirmation = ""
            failure = "Couldn’t verify this plan. Refresh the project and try again. Your edits are kept."
        }
    }

    private func update(_ value: J) {
        draft = value
        model.chatPlanEdits[key] = value.isNull ? nil : value
        model.trackEdits(location.id, name: "Chat plan", dirty: !value.isNull)
    }

    private func revise() {
        guard canWrite, draft.isNull else { return }
        var next: J = ["expected_head": head, "project_version": status["project"]["project_version"],
                       "repository_digest": status["project"]["repository_digest"],
                       "requests": plan.fields["requests"] ?? [], "items": plan.fields["items"] ?? []]
        if review.isNull { next["requests"] = [["id": .string(UUID().uuidString), "text": ""]] }
        if plan.hasPlanInputs { next["handoff"] = plan.revisedPlanInputs(in: status) }
        confirmation = ""
        update(next)
    }

    @ViewBuilder private var save: some View {
        let proposed = status.proposedPlan(draft)
        PlanRetention(plan: proposed, thread: thread)
        if !status.isNull { omittedBriefs(from: proposed) }
        if draft["expected_head"] != status["head"] || !draft.matches(status["project"], "project_version", "repository_digest") {
            Text("The project or saved plan changed. Copy your edits before discarding them and revising the latest version.")
                .foregroundColor(studio.colors.warning)
        } else if let issue = status.briefIssue(proposed) ?? proposed.planIssue(thread: thread) ?? status.selectionIssue(proposed) {
            Text(verbatim: issue).foregroundColor(studio.colors.warning)
        } else if canWrite {
            Button("Save version") { send("save_chat_plan", title: "Save version") }.desktopAction(.primary)
        } else if !model.busy {
            Text(verbatim: model.chatBlock() ?? "A verified project Chat and current plan are required to save.")
        }
    }

    @ViewBuilder private func omittedBriefs(from proposed: J) -> some View {
        let omitted = draft["handoff"]["briefs"].items.filter { brief in
            proposed.planBrief(["id": brief["item_id"]]).isNull &&
                ["constraints", "decisions", "open_questions", "changes", "reports"].contains { !brief[$0].items.isEmpty }
        }
        if !omitted.isEmpty {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Text("Briefs not included in Save").font(studio.body.weight(.semibold))
                Text("Save version leaves out these briefs because their groups are not selected or already have linked drafts. Copy anything you need before you discard your edits.")
                    .foregroundColor(studio.colors.warning)
                ForEach(omitted, id: \.["item_id"].text) { brief in
                    let title = draft.row("items", brief["item_id"].text).draftTitle
                    Text(verbatim: "Brief · " + (title.isEmpty ? "Untitled group" : title)).font(studio.body.weight(.semibold))
                    PlanBriefView(brief: brief)
                }
            }.textSelection(.enabled).studioCard()
        }
    }

    @ViewBuilder private var savedVersion: some View {
        if !status["project"]["recording_available"].flag {
            Text("The recording is unavailable. The saved plan and its decisions remain here.")
        }
        if version > 0 {
            HStack {
                Text("Version \(version) of \(latest)").font(studio.body.weight(.semibold))
                Spacer()
                if version > 1 { Button("Previous") { show(version - 1) } }
                if version < latest {
                    Button("Next") { show(version + 1) }
                    Button("Latest") { lookup = ["kind": "review"] }
                }
            }
            Text(verbatim: "Digest · " + head["digest"].text).textSelection(.enabled).font(studio.secondary)
            decision("Saved", "save_id", "saved_at")
            decision("Approved", "approval_id", "approved_at")
            decision("Drafts recorded", "creation_id", "created_at")
            if plan.hasPlanInputs {
                SavedPlanInputs(model: model, scope: inputScope, status: status, enabled: current,
                                comparison: Binding(get: { inputComparison }, set: { next in
                                    inputComparison = next
                                    keepingSaved = false
                                    if next?.reportIssue(in: status) != nil { confirmation = "" }
                                }))
            } else {
                Text("Text only. This version has no reviewed branch, commit, unfinished changes or reports.")
            }
            Text("Approval covers these suggestions only. Later edits, execution choices and tasks are separate.")
            Text("Normal priority · Workflow and team stay unset until Run with.")
            Text("Starting work is a separate decision. A Separate workspace task uses its starting branch and latest eligible local commit, not automatically this plan’s commit, file versions or diffs. To include unfinished edits, select them later in Workspace setup.")
            ForEach(plan["items"].items, id: \.id) { group in
                planCard(group)
            }
        } else { Text("Enter the requests to plan. No terminal output is collected or sent.") }
        if canWrite {
            if version > 0 { decisions }
            if confirmation.isEmpty {
                Button(version == 0 ? "Enter requests" : "Revise plan") { revise() }
                if version > 0 {
                    Text("Changes require a new version and approval. Existing links, draft edits and rejected IDs stay intact.")
                }
            }
        } else if current && location.link.isNull && version == latest {
            Text(verbatim: model.chatBlock() ?? "Only a verified open or closed project Chat can save decisions.")
        }
    }

    private func show(_ version: Int64) {
        guard current else { return }
        confirmation = ""
        lookup = ["kind": "review", "version": .int(version)]
    }

    @ViewBuilder private func decision(_ label: String, _ id: String, _ time: String) -> some View {
        if review[id].present {
            Text(verbatim: "\(label) · \(review["actor_key"].actorName) · \(review[time].localTime) · \(review[id].text)")
                .font(studio.secondary).textSelection(.enabled)
        }
    }

    @ViewBuilder private var decisions: some View {
        let displayed = status
        let approving = review["approval_id"].isNull
        let kind = approving ? "approve_chat_plan" : "create_chat_drafts"
        let title = approving ? "Approve plan" : "Create selected drafts"
        if !plan.matches(status["project"], "project_version", "repository_digest") {
            Text("The project has changed. Save and review a new version.")
        } else if review["creation_id"].isNull {
            if let issue = status.selectionIssue(plan) {
                Text(verbatim: issue).foregroundColor(studio.colors.warning)
            } else if let issue = reportIssue {
                Text(verbatim: issue).foregroundColor(studio.colors.warning)
            } else if confirmation == kind {
                Text(verbatim: "\(title) · Version \(version) · " + head["digest"].text).textSelection(.enabled)
                if approving {
                    Text("Record this decision only. No Ideas, tasks, jobs, grants or workspaces will be created.")
                } else {
                    let selected = plan.selectedPlanItems
                    let fresh = selected.filter { status.planItem($0["id"])["link"].isNull }.count
                    Text("\(selected.count) selected · \(fresh) new Ideas · \(selected.count - fresh) already linked. Skipped groups create nothing. No tasks will start.")
                    ForEach(selected, id: \.id) { item in
                        let row = status.planItem(item["id"])
                        Text(verbatim: item.draftTitle + (row["link"].isNull ? " · New" : " · Keep existing") +
                            (row["blocked"].flag ? " · Held for prerequisite" : ""))
                    }
                }
                if plan.hasPlanInputs { savedInputChoice }
                HStack {
                    Button("Cancel") { confirmation = "" }
                    Button(approving ? "Confirm approval" : "Confirm creation") {
                        send(kind, title: title, displayed: displayed)
                    }.desktopAction(.primary).disabled(plan.hasPlanInputs && !keepingSaved)
                }
            } else {
                Button(title + "…") {
                    guard canWrite, DesktopRequest.samePlan(displayed, status) else { return }
                    keepingSaved = false
                    confirmation = kind
                }.desktopAction(.primary)
            }
        }
    }

    private var comparisonSummary: String {
        guard let inputComparison, inputComparison.applies(to: status) else { return "Not compared with the current source." }
        return inputComparison.summary(for: plan)
    }

    @ViewBuilder private var savedInputChoice: some View {
        Text(verbatim: "Saved inputs · " + plan["handoff"]["source"].planSourceLabel).textSelection(.enabled)
        ForEach(plan.selectedPlanItems, id: \.id) { item in
            ForEach(plan.planInputLines(item), id: \.self) { Text(verbatim: item.draftTitle + " · " + $0) }
        }
        Text(verbatim: comparisonSummary)
        if status["context"]["recording"] == "newer_output" {
            Text("The Chat has newer output. It is not part of this version.").foregroundColor(studio.colors.warning)
        }
        Text("New Ideas receive the brief text. Diffs and report references stay with this saved plan. No files transfer to a task.")
        Toggle("Use saved version \(version) without newer changes", isOn: $keepingSaved)
        Button("Revise plan instead") { revise() }
    }

    private func send(_ kind: String, title: String, displayed: J? = nil) {
        let saving = kind == "save_chat_plan"
        let edits = draft, proposed = status.proposedPlan(edits)
        guard canWrite, saving ? !draft.isNull && status.briefIssue(proposed) == nil :
                (draft.isNull && confirmation == kind && reportIssue == nil && (keepingSaved || !plan.hasPlanInputs))
        else { return }
        if !saving {
            verified = nil
            guard let displayed, DesktopRequest.samePlan(displayed, status) else {
                confirmation = ""
                failure = "The review changed. Refresh the plan before confirming again."
                return
            }
        }
        var command: J = ["kind": .string(kind), "operation_id": .string(UUID().uuidString), "thread": thread]
        command[saving ? "plan" : "head"] = saving ? proposed : head
        var detail = saving ? "Save the supplied requests and groups for review." : "Version \(version) · " + head["digest"].text
        if !saving && plan.hasPlanInputs {
            detail += "\nYou kept the saved inputs. " + comparisonSummary
        }
        confirmation = ""
        model.submitPlan(command, reviewedStatus: displayed, title: title,
                         detail: detail, origin: model.binding) { result in
            guard here, result["thread"] == thread else { return }
            if saving && DesktopRequest.samePlan(draft, edits) && proposed.matchesSavedEdits(edits) { update(.null) }
            if !review.isNull && head != result["review"]["head"] { comparison = review }
            status = result
            lookup = ["kind": "review", "version": result["review"]["head"]["version"]]
            retry += 1
        }
    }

    @ViewBuilder private func planCard(_ group: J) -> some View {
        let row = status.planItem(group["id"]), link = row["link"]
        let prior = comparison["plan"].row("items", group.id)
        VStack(alignment: .leading, spacing: studio.rowGap) {
            if group["id"] == location.link["source"]["item_id"] { StudioBadge("Original group") }
            suggestion(group, in: plan)
            if !comparison.isNull && comparison["head"] != head {
                let other = comparison["head"]["version"].number ?? 0
                if prior.isNull { Text("Absent in version \(other)") }
                else {
                    DisclosureGroup("Compare with version \(other)") { suggestion(prior, in: comparison["plan"]) }
                }
            }
            if row["blocked"].flag {
                Text(verbatim: status.holdMessage(row)).foregroundColor(studio.colors.warning)
            }
            if row["prerequisite"]["task_id"].present {
                Text(verbatim: status.prerequisiteLabel(row, in: model.state))
            }
            if !link.isNull { linkedDraft(row) }
        }.studioCard()
    }

    private func suggestion(_ group: J, in plan: J) -> some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            HStack {
                StudioBadge(group["selected"].flag ? "Selected" : "Skipped")
                StudioBadge("Normal")
                Text(verbatim: group.draftTitle).font(studio.body.weight(.semibold))
            }
            ForEach(group["request_ids"].items.map(\.text), id: \.self) { id in
                Text(verbatim: "Request · " + plan.row("requests", id)["text"].text)
            }
            Text(verbatim: "Grouping · " + group["rationale"].text)
            Text(verbatim: "Scope · " + group["scope"].text)
            Text(verbatim: "Exclusions · " + group["exclusions"].text)
            Text(verbatim: "Finish line · " + group["finish_line"].text)
            let brief = plan.planBrief(group)
            if !brief.isNull {
                StudioDisclosure("Reviewed brief · " + brief.planInputCount) { PlanBriefView(brief: brief) }
            }
            let required = plan.row("items", group["prerequisite_id"].text)
            Text(verbatim: required.isNull ? "No prerequisite" : "Requires · " + required.draftTitle)
            Text(verbatim: "Group · " + group.id).font(studio.secondary).foregroundColor(studio.muted)
        }.textSelection(.enabled)
    }

    @ViewBuilder private func linkedDraft(_ row: J) -> some View {
        let link = row["link"], idea = model.state.ideaRow(link["idea_id"].text)
        let local = model.ideaForms.first { $0.containsIdea(link["idea_id"].text) }
        let task = model.state.row("tasks", link["task_id"].text)
        let source = link["origin_version"].number ?? 0
        let canOpen = current && model.quickAddBlock == nil
        Divider()
        Text(verbatim: "Now · " + desktopWords(row["state"].text) + " · Idea v\(link["idea_version"].number ?? 0) · " + link["idea_id"].text)
            .font(studio.secondary).textSelection(.enabled)
        if source != version { Button("Original decision · v\(source)") { show(source) }.disabled(!current) }
        if let local {
            Text(verbatim: "Local edits on this Mac · " + (local.fields["rows"].items.first?["title"].text ?? ""))
                .foregroundColor(studio.colors.warning)
        }
        if row["state"] == "editable" && !idea.isNull {
            Text(verbatim: "Current Idea · " + idea["title"].text).font(studio.body.weight(.semibold))
            Text(verbatim: idea["description"].text).textSelection(.enabled)
            Text(verbatim: "Finish line · " + idea["acceptance_criteria"].items.map(\.text).joined(separator: "\n"))
            if let local, local.scope.identity != location.identity {
                Text("Local edits belong to an earlier workspace session. Review them in Tasks → Ideas first.")
            } else if canOpen {
                Button(local == nil ? "Open and edit" : "Resume edits") {
                    guard current, model.quickAddBlock == nil, model.state.ideaRow(idea.id) == idea,
                          model.ideaForms.first(where: { $0.containsIdea(idea.id) }) == local,
                          local == nil || local?.scope.identity == location.identity else { return }
                    dismiss()
                    model.openIdea(local?.fields ?? ["rows": [.ideaEdit(idea)]], resuming: local)
                }
            }
            Text("To reject this draft, select it in Tasks → Ideas. Resolve local edits first.").font(studio.secondary)
        } else if row["state"] == "rejected" {
            Text("Rejected permanently. Later versions cannot replace this draft.")
        } else if link["task_id"].present {
            Text(verbatim: "Task · " + link["task_id"].text + " · " + (task.isNull ? "Deleted" : task["title"].text))
            if canOpen && !task.isNull {
                Button(task["archived"].flag ? "Open task history" : "Open task") {
                    guard current, model.quickAddBlock == nil, model.state.row("tasks", task.id) == task else { return }
                    dismiss()
                    model.openOverview(task["archived"].flag ? .history : .tickets, revision: model.binding.revision,
                                       project: projectID, task: task.id)
                }
            }
        }
    }
}

@MainActor
private struct PlanEditor: View {
    @Binding var draft: J
    let status: J
    @Environment(\.studio) private var studio

    private var groups: [J] { draft["items"].items }
    private var requests: [J] { draft["requests"].items }
    private var published: J { status["review"]["plan"] }

    private func field(_ list: String, _ id: String, _ key: String) -> Binding<J> {
        Binding(get: { draft.row(list, id)[key] }, set: { value in
            var rows = draft[list].items
            guard let index = rows.firstIndex(where: { $0.id == id }) else { return }
            rows[index][key] = value
            draft[list] = .array(rows)
        })
    }

    private func text(_ list: String, _ id: String, _ key: String) -> Binding<String> {
        let value = field(list, id, key)
        return Binding(get: { value.wrappedValue.text }, set: { value.wrappedValue = .string($0) })
    }

    private func assign(_ request: J, to id: String) {
        guard published.row("requests", request.id).isNull else { return }
        draft["items"] = .array(groups.map { group in
            var next = group
            var assigned = group["request_ids"].items.filter { $0 != request["id"] }
            if group.id == id { assigned.append(request["id"]) }
            next["request_ids"] = .array(assigned)
            return next
        })
    }

    private func name(_ item: J) -> String {
        let index = groups.firstIndex(where: { $0.id == item.id }) ?? 0
        return "Group \(index + 1)" + (item.draftTitle.isEmpty ? "" : " · " + item.draftTitle)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Requests").font(studio.body.weight(.semibold))
            Text("Add one request at a time. Assign related requests to the same group. Published groups and assignments are permanent.")
            ForEach(requests, id: \.id) { request in
                requestEntry(request)
            }
            HStack {
                Button("Add request") {
                    draft["requests"] = .array(requests + [["id": .string(UUID().uuidString), "text": ""]])
                }.disabled(requests.count >= 32)
                Button("Add group") {
                    let group: J = ["id": .string(UUID().uuidString), "request_ids": [], "title": "", "rationale": "",
                                    "scope": "", "exclusions": "", "finish_line": "", "selected": false, "prerequisite_id": .null]
                    draft["items"] = .array(groups + [group])
                }.disabled(groups.count >= 32)
            }
            Text("New Ideas receive the title, scope, exclusions, finish line and any reviewed brief, including its requests. Diffs and reports stay with this plan. Choose workflow and team later in Run with. Select any unfinished edits for the task separately in Workspace setup.")
                .font(studio.secondary)
            ForEach(groups, id: \.id) { group in
                groupEntry(group)
            }
        }.textFieldStyle(.roundedBorder)
    }

    private func requestEntry(_ request: J) -> some View {
        let assigned = groups.first { $0["request_ids"].items.contains(request["id"]) }
        let fixed = !published.row("requests", request.id).isNull
        return VStack(alignment: .leading, spacing: studio.rowGap) {
            TextEditor(text: text("requests", request.id, "text"))
                .frame(minHeight: studio.bodySize * 3).border(studio.border).accessibilityLabel("Requested change")
            HStack {
                Picker("Group", selection: Binding(get: { assigned?.id ?? "" }, set: { assign(request, to: $0) })) {
                    Text("Choose a group").tag("")
                    ForEach(groups, id: \.id) { group in Text(verbatim: name(group)).tag(group.id) }
                }.disabled(fixed || groups.isEmpty)
                if !fixed {
                    Button("Remove request") {
                        assign(request, to: "")
                        draft["requests"] = .array(requests.filter { $0.id != request.id })
                    }
                }
            }
        }
    }

    private func groupEntry(_ item: J) -> some View {
        let selected = field("items", item.id, "selected")
        let required = field("items", item.id, "prerequisite_id")
        let linked = !status.planItem(item["id"])["link"].isNull
        return VStack(alignment: .leading, spacing: studio.gap) {
            Text(verbatim: name(item)).font(studio.body.weight(.semibold))
            HStack {
                Toggle("Include draft", isOn: Binding(get: { selected.wrappedValue.flag }, set: { selected.wrappedValue = .bool($0) }))
                StudioBadge("Normal")
                Text("\(item["request_ids"].items.count) requests")
                Spacer()
                if published.row("items", item.id).isNull {
                    Button("Remove group") { draft.removePlanGroup(item) }
                }
            }
            TextField("Title", text: text("items", item.id, "title"))
            TextField("Why group these requests?", text: text("items", item.id, "rationale"))
            Text("Scope")
            TextEditor(text: text("items", item.id, "scope")).frame(minHeight: studio.bodySize * 4)
                .border(studio.border).accessibilityLabel("Scope")
            TextField("Exclusions", text: text("items", item.id, "exclusions"))
            TextField("Finish line", text: text("items", item.id, "finish_line"))
            Picker("Prerequisite", selection: Binding(get: { required.wrappedValue.text }, set: {
                if !linked { required.wrappedValue = $0.isEmpty ? .null : .string($0) }
            })) {
                Text("None").tag("")
                ForEach(groups.filter { $0.id != item.id }, id: \.id) { group in
                    Text(verbatim: name(group)).tag(group.id)
                }
            }.disabled(linked)
            if linked {
                Text("Linked already. This suggestion cannot change the saved draft, replace a spent ID or alter the prerequisite.")
                    .font(studio.secondary)
            }
        }.studioCard()
    }
}
