import SwiftUI

extension DesktopRequest {
    var setsCapacity: Bool { path == "/api/command" && (kind == "set_capacity" || kind == "set_provider_capacity") }
}

extension J {
    private var taskLimit: Bool { (1...4).contains(number ?? 0) }

    var providerLimitsValid: Bool {
        guard self["provider"].oneOf("codex", "claude", "agy"), self["limit"].taskLimit,
              let total = self["limit"].number, let managers = self["manager_limit"].number else { return false }
        return (0..<total).contains(managers)
    }

    func providerRow(_ provider: J) -> J {
        self["capacity"]["providers"].items.first { $0["provider"] == provider } ?? .null
    }

    var sessionUsage: String {
        guard providerLimitsValid else { return "Provider limits unavailable" }
        let total = self["limit"].number ?? 0
        let managers = self["manager_limit"].number ?? 0
        let used = self["managers"].number ?? 0
        let roles = managers == 0 && used == 0 ? "Workers only" :
            "\(used) of \(managers) \(managers == 1 ? "Manager" : "Managers")"
        return WorkspaceTicket.providerName(self["provider"].text) +
            " · \(self["active"].number ?? 0) of \(total) \(total == 1 ? "session" : "sessions") · " + roles
    }

    var validCapacityCommand: Bool {
        guard self["operation_id"].deliveryUUID, (0..<Int64.max).contains(self["expected_version"].number ?? -1) else { return false }
        if self["kind"] == "set_provider_capacity" { return fields.count == 6 && providerLimitsValid }
        return fields.count == 5 && self["kind"] == "set_capacity" && self["limit"].taskLimit &&
            (fields["project_id"] == J.null || self["project_id"].deliveryIdentifier)
    }

    var validCapacity: Bool {
        let policy = self["capacity"]
        guard policy["maximum"] == 4, policy["global_limit"].taskLimit,
              (policy["version"].number ?? -1) >= 0, (policy["active"].number ?? -1) >= 0,
              case .array(let projects) = policy["projects"], case .array(let parked) = policy["parked"],
              case .array(let providers) = policy["providers"] else { return false }
        var ids = Set(self["projects"].items.map(\.id))
        for row in projects {
            guard ids.remove(row["project_id"].text) != nil, row["limit"].taskLimit,
                  (row["active"].number ?? -1) >= 0 else { return false }
        }
        guard ids.isEmpty else { return false }
        var names = Set<String>()
        for row in providers {
            guard row.providerLimitsValid, names.insert(row["provider"].text).inserted,
                  let managers = row["managers"].number, let active = row["active"].number,
                  managers >= 0, managers <= active else { return false }
        }
        var attempts = Set<String>()
        for row in parked {
            guard row.has("task_id", "attempt_id"), attempts.insert(row["attempt_id"].text).inserted else { return false }
        }
        return true
    }

    func taskLimitRow(_ projectID: J) -> J {
        let capacity = self["capacity"]
        if projectID.isNull { return ["limit": capacity["global_limit"], "active": capacity["active"]] }
        return capacity["projects"].items.first { $0["project_id"].matchesIdentifier(projectID) } ?? .null
    }

    func capacityReviewScope(_ command: J) -> [J]? {
        if command["kind"] == "set_provider_capacity" {
            let provider = command["provider"]
            return providerRow(provider).providerLimitsValid ? [provider] : nil
        }
        return capacityScope(command["project_id"])
    }

    func capacityUsage(_ command: J) -> String {
        command["kind"] == "set_provider_capacity" ? providerRow(command["provider"]).sessionUsage :
            taskLimitRow(command["project_id"]).placeUsage
    }

    var placeUsage: String {
        guard let active = self["active"].number, let limit = self["limit"].number else { return "Task places unavailable" }
        return "\(active) of \(limit) \(limit == 1 ? "task place" : "task places") in use"
    }

    func parkedTask(_ task: J) -> Bool {
        task.isolatedTask && self["capacity"]["parked"].items.contains {
            $0["task_id"].matchesIdentifier(task["id"]) && $0["attempt_id"].matchesIdentifier(task["active_attempt"]["id"])
        }
    }

    func taskWait(_ task: J) -> String? {
        let start = startRequest(for: task.id)
        if start["version"] == task["version"], start["reason"].present { return start["reason"].text }
        let project = row("projects", task["project_id"].text)
        let decision = TicketQueueState(task: task, project: project, decisions: self["decisions"].items).decision
        let blocker = decision["primary_blocker"]
        if blocker["code"] == decision["reason_code"], blocker["message"].present { return blocker["message"].text }
        if task["progress"]["waiting_reason"].present { return task["progress"]["waiting_reason"].text }
        let delivery = self.delivery(for: task.acceptedDeliveryTarget)
        if delivery["state"] == "rework", delivery["reason"].present { return delivery["reason"].text }
        return nil
    }

    var taskConcurrency: String {
        if mainCheckout { return "Original folder · Legacy" }
        return self["workflow"]["allow_parallel"].flag ? "May run alongside other tasks" : "Run alone in this repository"
    }

    func capacityScope(_ owner: J) -> [J]? {
        if owner.isNull { return [.null] }
        let project = row("projects", owner.text)
        guard project["id"].matchesIdentifier(owner), project.has("display_name", "repository_identity", "repository_path"),
              project["version"].number != nil else { return nil }
        return [owner, project["version"], project["display_name"], project["repository_identity"], project["repository_path"]]
    }
}

struct RunAloneChoice: View {
    @Binding var parallel: Bool

    var body: some View {
        Toggle("Run alone", isOn: Binding(get: { !parallel }, set: { parallel = !$0 }))
        Text(parallel ? "This task can run alongside compatible tasks when there is room. It still waits for Run alone tasks." :
                "Wait for other work in this repository to finish. Keep other tasks in the repository from starting while this task runs.")
            .font(.callout).fixedSize(horizontal: false, vertical: true)
    }
}

struct TaskPlaces: View {
    let state: J
    let task: J

    var body: some View {
        if task.isolatedTask || task["workspace_mode"] == "main_checkout" {
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: task.taskConcurrency).font(.headline)
                if state.parkedTask(task) {
                    Label("Local task place released", systemImage: "checkmark.circle")
                    Text("This task no longer counts toward the app or project limit. Its branch and workspace stay reserved. A repair needs a free task place.")
                }
                Text(verbatim: "App · " + state.taskLimitRow(.null).placeUsage + "\nProject · " + state.taskLimitRow(task["project_id"]).placeUsage)
                if let reason = state.taskWait(task) { Text(verbatim: reason).textSelection(.enabled) }
            }.font(.callout).fixedSize(horizontal: false, vertical: true)
        }
    }
}

@MainActor
struct TaskLimitMenu: View {
    let current: J
    let scope: String
    let review: (Int64) -> Void

    var body: some View {
        Menu("Change task limit…") {
            ForEach(1..<5, id: \.self) { count in
                Button(count == 1 ? "1 task…" : "\(count) tasks…") { review(Int64(count)) }
                    .disabled(current.number == Int64(count))
            }
        }.fixedSize().accessibilityLabel("Change task limit for " + scope)
    }
}

@MainActor
struct CapacitySettings: View {
    @ObservedObject var model: DesktopModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text("Task limits").font(.title2).accessibilityAddTraits(.isHeader)
                Text("Choose 1–4 task places for the app and each project. Both start at two. Manual starts and repairs need room in both. Lower limits leave current work running.")
                Text("Automatic starts also follow the project’s Run limits. Parallel implementers share one task place.")
                if let issue = model.capacityBlock { Text(verbatim: issue).font(.headline) }
                limit(.null, name: "All projects combined")
                ForEach(model.state["projects"].items, id: \.id) { project in
                    limit(project["id"], name: project["display_name"].text)
                }
                Divider()
                Text("Provider sessions").font(.headline).accessibilityAddTraits(.isHeader)
                Text("Across all projects, up to four agent sessions can run at once. Each provider starts with two sessions, including one Manager. A task may need several sessions.")
                Text("Choose 1–4 sessions per provider. Managers and their reservations must leave at least one place for workers on that provider and across the app. Workers only means zero Managers. Lowering a limit never stops current work.")
                let providers = model.state["capacity"]["providers"].items
                if providers.isEmpty { Text("Provider session counts unavailable.") }
                ForEach(providers, id: \.capacityProvider) { row in
                    providerLimit(row)
                }
            }.padding().frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func providerLimit(_ row: J) -> some View {
        let origin = model.binding
        let version = model.state["capacity"]["version"]
        let name = WorkspaceTicket.providerName(row.capacityProvider)
        return VStack(alignment: .leading, spacing: 5) {
            Text(verbatim: row.sessionUsage).font(.headline)
            Menu("Change \(name) limits…") {
                ForEach(1..<5, id: \.self) { total in
                    ForEach(0..<total, id: \.self) { managers in
                        let sessions = total == 1 ? "1 session" : "\(total) sessions"
                        let roles = managers == 0 ? "Workers only" : managers == 1 ? "1 Manager" : "\(managers) Managers"
                        Button("\(sessions) · \(roles)…") {
                            guard model.binding == origin else {
                                model.showError(DesktopError.stale.localizedDescription)
                                return
                            }
                            model.reviewProviderCapacity(row["provider"], version: version, limit: Int64(total), managerLimit: Int64(managers))
                        }.disabled(row["limit"].number == Int64(total) && row["manager_limit"].number == Int64(managers))
                    }
                }
            }.fixedSize().disabled(model.capacityBlock != nil || model.busy || model.confirmation != nil)
        }.studioCard()
    }

    private func limit(_ owner: J, name: String) -> some View {
        let row = model.state.taskLimitRow(owner)
        let version = model.state["capacity"]["version"]
        let scope = model.state.capacityScope(owner)
        let origin = model.binding
        return VStack(alignment: .leading, spacing: 5) {
            Text(verbatim: name).font(.headline)
            if !owner.isNull { Text(verbatim: model.state.row("projects", owner.text)["repository_path"].text).textSelection(.enabled) }
            Text(verbatim: row.placeUsage)
            TaskLimitMenu(current: row["limit"], scope: name) { next in
                guard origin == model.binding, scope == model.state.capacityScope(owner) else {
                    model.showError(DesktopError.stale.localizedDescription)
                    return
                }
                model.reviewCapacity(owner, version: version, limit: next)
            }.disabled(model.capacityBlock != nil || model.busy || model.confirmation != nil || scope == nil)
            if scope == nil { Text("Refresh to verify this project before changing its limit.") }
        }.studioCard()
    }
}

private extension J {
    var capacityProvider: String { self["provider"].text }
}
