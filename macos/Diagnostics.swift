import AppKit
import Combine
import Darwin
import SwiftUI

private extension J {
    var recorded: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    var asserted: Bool { flag || number == 1 }
    var words: String { desktopWords(text) }
    var metric: String {
        switch self {
        case .int(let n): return String(n)
        case .double(let n): return String(format: "%.1f", n)
        default: return "unavailable"
        }
    }

    func named(_ id: String) -> J {
        guard !id.isEmpty else { return .null }
        return items.first { $0.id == id } ?? .null
    }

    func agrees(with other: J, on keys: String...) -> Bool {
        keys.allSatisfy { self[$0].recorded && self[$0] == other[$0] }
    }

    var validProcess: Bool {
        (self["pid"].number ?? 0) > 0 && (self["process_group_id"].number ?? 0) > 0
            && self["native_start_marker"].recorded && self["observed_started_at"].recorded
    }

    var restoreHold: J? {
        self["decisions"].items.first { $0["subject"]["recovery_id"] == "database-restore-hold" }
    }

    func retiredExecution(for task: J) -> Bool {
        let recipe = task["recipe_provenance"]
        for source in [task["workflow"], recipe] {
            if ["repository_research", "build_and_review"].contains(source["preset"].text)
                || ["agentpane-repository-research-v1", "agentpane-build-and-review-v1"].contains(source["definition_id"].text) {
                return true
            }
        }
        let schedule = self["recipe_schedules"].named(recipe["schedule_id"].text)
        return schedule["occurrences"].items.contains { $0["task_id"] == task["id"] && $0["authorization_id"].recorded }
    }
}

private extension DesktopModel {
    var diagnosticIdentity: [String] { [identity?.instanceKey ?? "", identity?.incarnation ?? ""] }

    var diagnosticSelection: [String] {
        diagnosticIdentity + [projectID, taskID, sessionID]
    }

    func changedSelection() { showError(DesktopError.stale.localizedDescription) }
}

private struct DiagnosticCard<Content: View>: View {
    @Environment(\.studio) private var studio
    let title: String
    let symbol: String
    @ViewBuilder var content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack(spacing: studio.gap) {
                Image(systemName: symbol)
                    .foregroundColor(studio.colors.accent)
                    .frame(width: studio.row, height: studio.row)
                    .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 9))
                Text(verbatim: title).font(.title3.bold()).accessibilityAddTraits(.isHeader)
            }
            content()
        }.studioCard()
    }
}

private struct DiagnosticDetails: View {
    @Environment(\.studio) private var studio
    let lines: [String]

    init(_ lines: String...) { self.lines = lines.filter { !$0.isEmpty } }

    var body: some View {
        if !lines.isEmpty {
            StudioDisclosure("Technical details") {
                Text(verbatim: lines.joined(separator: "\n"))
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .font(.callout.monospaced()).textSelection(.enabled)
                    .padding(studio.gap)
                    .background(studio.colors.canvas, in: RoundedRectangle(cornerRadius: 8))
            }
        }
    }
}

@MainActor
private struct DiagnosticRead<Content: View>: View {
    @ObservedObject var model: DesktopModel
    let path: String
    @ViewBuilder var content: (J) -> Content
    @State private var response: J = .null
    @State private var error = ""
    @State private var refresh = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if !error.isEmpty {
                StudioBadge("Couldn’t load service data", .error)
                Text("Check the background service, then try again.")
                Button("Try again") { refresh += 1 }.desktopAction(.secondary)
                DiagnosticDetails(error)
            } else if response.isNull {
                ProgressView("Reading from the service…")
            } else {
                content(response)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .task(id: refresh) {
            error = ""
            do {
                let reply = try await model.read(path)
                try Task.checkCancellation()
                response = reply
            } catch {
                guard !Task.isCancelled else { return }
                self.error = (error as? DesktopError ?? .stale).localizedDescription
            }
        }
    }
}

extension J {
    // Restart records remain in history after they close. An open record can
    // still need attention while the service has no action to offer.
    func isOpenRestart(for task: J, session: J) -> Bool {
        self["state"].recorded && !["resumed", "released_fresh_dispatch", "cancelled"].contains(self["state"].text)
            && !task["archived"].flag && !["done", "cancelled"].contains(task["lifecycle"].text)
            && task["id"] == self["task_id"] && task["active_attempt"]["id"] == self["attempt_id"]
            && session["id"].recorded && session["id"] == self["session_id"]
            && session.agrees(with: self, on: "task_id", "attempt_id")
    }

    func openRestarts(for task: J, sessionID: String) -> [J] {
        guard !task.id.isEmpty else { return [] }
        return self["restart_candidates"].items.filter { candidate in
            let id = candidate["session_id"].text
            guard candidate["task_id"].text == task.id, sessionID.isEmpty || sessionID == id else { return false }
            return candidate.isOpenRestart(for: task, session: self["active_sessions"].named(id))
        }
    }
}

@MainActor
struct DiagnosticsView: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    enum Section: String, CaseIterable {
        case service = "Service", agents = "Agent checks", recovery = "Recovery"
        case restart = "Restart", legacy = "Import"
    }

    @State private var section: Section
    @State private var restartLink: String
    private var interrupted: [J] { model.state.openRestarts(for: model.task, sessionID: model.sessionID) }
    @State private var refresh = 0

    init(model: DesktopModel) {
        self.model = model
        let fromSession = model.returnPage == .sessions && !model.sessionID.isEmpty && model.target.isNull
        let restart = fromSession && model.state.openRestarts(for: model.task, sessionID: model.sessionID).count == 1
        _restartLink = State(initialValue: restart ? model.sessionID : "")
        let recovery = fromSession || (model.target.isNull && model.workspaceIndex.restoreHeld)
        _section = State(initialValue: model.diagnosticSection ?? (restart ? .restart : recovery ? .recovery : .service))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Text("Diagnostics").font(studio.title).accessibilityAddTraits(.isHeader)
                Spacer()
                if !model.state.isNull {
                    StudioBadge(model.readOnly ? "Last known status" : "Service running", model.readOnly ? .pending : .success)
                }
            }
            if let saved = model.pending, !model.busy, !model.readOnly {
                requestGuidance(saved)
            }
            if model.state.isNull {
                ScrollView {
                    DiagnosticCard(title: "Live diagnostics unavailable", symbol: "wifi.slash") {
                        Text("Open Recovery steps in Service status to check the service and data folder. Restarting won’t clear a restore hold.")
                        Button("Refresh diagnostics") { model.refresh() }.desktopAction(.primary).disabled(model.refreshing)
                    }.padding(1)
                }
            } else if model.target["kind"] == "recovery_record" {
                ScrollView {
                    RecoveryPanel(model: model, target: model.target)
                        .id(model.target["recovery_id"].text)
                }
            } else {
                HStack {
                    Picker("Diagnostics section", selection: model.guardedSelection($section)) {
                        ForEach(Section.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                    }.pickerStyle(.segmented).labelsHidden().controlSize(.large)
                    Button("Refresh diagnostics") {
                        refresh += 1
                        model.refresh()
                    }.desktopAction(.secondary).disabled(model.refreshing)
                }
                if !model.task.isNull || !model.project.isNull {
                    Text(verbatim: [model.project["display_name"].text, model.task["title"].text]
                        .filter { !$0.isEmpty }.joined(separator: "  /  "))
                        .font(.callout).foregroundColor(studio.muted)
                        .lineLimit(2).textSelection(.enabled)
                }
                let matches = interrupted
                if section != .restart && section != .legacy && !matches.isEmpty {
                    Button(matches.count == 1 ? "Review interrupted session" : "Review interrupted sessions") {
                        guard matches == interrupted else { return model.changedSelection() }
                        guard model.canDiscardEdits() else { return }
                        restartLink = matches.count == 1 ? matches[0]["session_id"].text : ""
                        model.sessionID = restartLink
                        section = .restart
                    }.desktopAction(.navigation)
                }
                if section == .restart {
                    RestartPanel(model: model, refresh: refresh, linkedSession: $restartLink) { section = .recovery }
                        .id(model.diagnosticIdentity)
                } else if section == .legacy {
                    LegacyImport(model: model).id(model.diagnosticIdentity)
                } else {
                    ScrollView {
                        VStack(alignment: .leading, spacing: studio.gap) {
                            switch section {
                            case .service:
                                ServiceDiagnostics(model: model, refresh: refresh, interrupted: !matches.isEmpty) { section = .recovery }
                            case .agents:
                                AgentDiagnostics(model: model, refresh: refresh)
                            case .recovery:
                                RecoveryPanel(model: model, target: .null)
                            case .restart, .legacy:
                                EmptyView()
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(1)
                        .id(model.diagnosticSelection)
                    }.id(section)
                }
            }
        }
        .padding(studio.inset)
        .foregroundColor(studio.colors.text)
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            refresh += 1
        }
        .onChange(of: model.taskID) { _ in restartLink = "" }
        .reviewTicketFolder(model, project: model.project)
        .onChange(of: section) { model.diagnosticSection = $0 }
        .onChange(of: model.target) { target in
            if target["kind"] == "diagnostics" { section = .service }
        }
    }

    private func requestGuidance(_ saved: SavedMutation) -> some View {
        let sameService = saved.identity == model.identity
        let projectID = saved.request?.body?["project_id"].text ?? ""
        let project = model.state["projects"].named(projectID)
        return VStack(alignment: .leading, spacing: 4) {
            Label("Check the saved request before trying again", systemImage: "exclamationmark.triangle").font(.headline)
            if sameService && !project.isNull {
                Text(verbatim: "\(saved.title) · \(project["display_name"].text)").font(.headline)
            }
            if sameService && saved.recovery == .resend {
                Text("Check request status won’t repeat the action or prove delivery. Resend saved request can perform a change that never arrived.")
            } else if saved.recovery == .inspect || !sameService {
                Text("Check request status reads the workspace without repeating the action. Delivery is unknown. Open Details and check the affected work. Resend is unavailable here.")
            }
            Text(saved.reconciliationID == nil
                ? "Removing this notice won’t stop work or undo changes. A new request could repeat the action."
                : "Removing the recovery notice leaves the original request saved. It won’t stop work or undo changes.")
        }
        .font(.callout).frame(maxWidth: .infinity, alignment: .leading)
        .padding(studio.gap)
        .background(studio.colors.warningFill, in: RoundedRectangle(cornerRadius: 12))
    }
}

@MainActor
private struct DiagnosticTaskLink: View {
    @ObservedObject var model: DesktopModel
    let project: J
    var reviewFolder = false

    var body: some View {
        let task = model.task["project_id"] == project["id"] ? model.task.id : ""
        let revision = model.state["revision"].text
        Button(reviewFolder ? "Review folder" : task.isEmpty ? "Open board" : "Open task") {
            let page: DesktopPage = reviewFolder ? .projects : task.isEmpty ? .board : .inbox
            model.openOverview(page, revision: revision, project: project.id, task: task)
        }.desktopAction(.navigation)
    }
}

@MainActor
private struct ServiceDiagnostics: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let refresh: Int
    let interrupted: Bool
    let recover: () -> Void
    @State private var search = ""
    @State private var showAll = false

    private var notices: [J] {
        model.state["attention"].items.filter { item in
            let target = item["target"]
            if !showAll {
                if !model.projectID.isEmpty && !target["project_id"].text.isEmpty &&
                    target["project_id"].text != model.projectID { return false }
                if !model.taskID.isEmpty && !target["task_id"].text.isEmpty &&
                    target["task_id"].text != model.taskID { return false }
            }
            return item["target"]["kind"] == "project_setup" || item["target"]["kind"] == "diagnostics"
                || ["coordinator_deferred:", "native_turn_failure:", "codex_capacity:",
                    "provider_failure_hold:", "recovery_record:"].contains(where: { item.id.hasPrefix($0) })
        }
    }

    var body: some View {
        let access = model.teamAccess(model.project, ticket: model.task)
        let taskNeedsChecks = model.task["lifecycle"] == "backlog" && access.applies(to: model.task, project: model.project)
        let needsAttention = !model.project.isNull && (access.folderChanged || taskNeedsChecks) &&
            !notices.contains { $0["target"]["kind"] == "project_setup" && $0["target"]["project_id"].text == model.projectID }
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Label("Current service issues", systemImage: "server.rack").font(.title3.bold())
                Spacer()
                if !model.projectID.isEmpty || !model.taskID.isEmpty {
                    Toggle("All projects", isOn: $showAll).toggleStyle(.checkbox)
                }
            }
            if model.workspaceIndex.restoreHeld {
                StudioBadge("Work paused after restore", .pending)
                Text("Verify the restored data before resuming work. Restarting won’t clear this pause.")
                Button("View recovery steps", action: recover).desktopAction(.primary)
            } else if needsAttention {
                Text(verbatim: access.hint)
                DiagnosticTaskLink(model: model, project: model.project, reviewFolder: access.folderChanged)
            } else if notices.isEmpty && !interrupted {
                StudioBadge(showAll ? "No active alerts" : "No alerts for this selection")
            }
        }.studioCard()
        ForEach(notices, id: \.id) { item in
            let target = item["target"]
            DiagnosticCard(title: item["title"].text, symbol: "exclamationmark.triangle") {
                VStack(alignment: .leading, spacing: studio.gap) {
                    if item["task_title"].recorded { Text(verbatim: item["task_title"].text) }
                    Text(verbatim: item["reason"].text).textSelection(.enabled)
                    DiagnosticDetails(item["details"].text)
                    switch target["kind"].text {
                    case "project_setup":
                        Button("Project setup") { model.openAttention(target, id: item.id) }
                    case "session":
                        HStack {
                            Button("Open session") { model.openAttention(target, id: item.id) }
                            Button("Review task recovery") {
                                let session = model.state["active_sessions"].named(target["session_id"].text)
                                let task = model.state["tasks"].named(target["task_id"].text)
                                guard model.state["attention"].items.contains(item),
                                      session.agrees(with: target, on: "role_generation_id", "task_id", "attempt_id"),
                                      task.agrees(with: target, on: "project_id"),
                                      task["active_attempt"]["id"] == target["attempt_id"]
                                else { return model.changedSelection() }
                                model.openOverview(.diagnostics, revision: model.state["revision"].text,
                                                   project: target["project_id"].text, task: task.id)
                                guard model.task == task, model.target.isNull else { return }
                                model.sessionID = session.id
                                recover()
                            }
                        }
                    case "task": Button("Open task") { model.openAttention(target, id: item.id) }
                    case "recovery_record": Button("Open recovery record") { model.openAttention(target, id: item.id) }
                    default: EmptyView()
                    }
                }.desktopAction(.secondary)
            }
        }
        StudioDisclosure("Capacity and technical details") {
            ResourceSummary(resources: model.state["resources"])
        }.studioCard()
        StudioDisclosure("Recent service events") {
            serviceEvents
        }.studioCard()
    }

    @ViewBuilder private var serviceEvents: some View {
        Text("Search events").font(.headline)
        TextField("Component, outcome or code", text: $search).desktopFind()
        DiagnosticRead(model: model, path: "/api/diagnostics") { reply in
            let events = reply["events"].items.filter { event in
                search.isEmpty || ["event_code", "component", "outcome", "severity", "operation_id"].contains {
                    event[$0].text.localizedCaseInsensitiveContains(search)
                }
            }
            if events.isEmpty {
                Text(search.isEmpty ? "No service events recorded." : "No matching events. Try another term.")
            }
            LazyVStack(alignment: .leading, spacing: 8) {
                ForEach(events.indices, id: \.self) { index in
                    eventRow(events[index])
                    Divider()
                }
            }
        }.id([model.state["revision"].text, String(refresh)])
    }

    private func eventRow(_ event: J) -> some View {
        let code = event["event_code"].text
        let deferred = event["outcome"] == "deferred"
        let detail = event["detail"]
        return VStack(alignment: .leading, spacing: 4) {
            if deferred && code == "coordinator.tick" {
                Text("A workflow step failed. AgentPane will retry it.").font(.headline)
            } else if deferred && code == "recipe.intake" {
                Text("The service will try to create this scheduled draft again.").font(.headline)
            } else if code == "coordinator.tick" && event["outcome"] == "completed" {
                Text("A workflow step completed.").font(.headline)
            }
            Text(verbatim: [event["timestamp"].localTime, event["component"].words, event["severity"].words,
                            event["outcome"].words].filter { !$0.isEmpty }.joined(separator: " · "))
            DiagnosticDetails(code, event["operation_id"].text, detail["reason"].text, detail["cause"].text,
                              detail["message"].text, detail["error"].text,
                              detail["truncated"].flag ? "The service shortened this event." : "")
        }
    }
}

private struct ResourceSummary: View {
    @Environment(\.studio) private var studio
    let resources: J

    var body: some View {
        let capacity = resources["capacity"]
        let processes = resources["processes"].items
        VStack(alignment: .leading, spacing: 6) {
            Text(verbatim: resources["observed_at"].recorded ? resources["observed_at"].localTime : "Sample time unavailable")
                .foregroundColor(studio.muted)
            Text("Sessions \(resources["active_sessions"].metric) · Checks \(resources["running_checks"].metric) · Queued guidance \(resources["queued_guidance"].metric) · Active controls \(resources["active_controls"].metric)")
            Text("Occupied \(capacity["occupied_global"].metric) of \(capacity["global_processes"].metric) · Reservations \(capacity["issued_reservations"].metric)")
            ForEach(["codex", "claude", "agy"], id: \.self) { provider in
                let occupied = capacity["occupied_by_provider"][provider].metric
                let managers = capacity["occupied_managers_by_provider"][provider].metric
                Text("\(provider == "agy" ? "Antigravity" : provider.capitalized) · Invocations \(occupied)/\(capacity["active_invocations_per_provider"].metric) · Managers \(managers)/\(capacity["managers_per_provider"].metric)")
            }
            Text(verbatim: capacity["policy"].text).foregroundColor(studio.muted)
            if processes.isEmpty {
                Text("No process samples available.")
            } else {
                StudioDisclosure("Processes (\(processes.count))") {
                    ForEach(processes.indices, id: \.self) { index in
                        let row = processes[index]
                        let rss = row["rss_bytes"].number.map { ByteCountFormatter.string(fromByteCount: $0, countStyle: .memory) }
                        let cpu = row["cpu_percent"].isNull ? "unavailable" : row["cpu_percent"].metric + "%"
                        Text("PID \(row["pid"].metric) · \(row["state"].words) · Memory \(rss ?? "unavailable") · CPU \(cpu)\nSession \(row["session_id"].text)")
                            .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
                    }
                }
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }
}

@MainActor
private struct RestoreHold: View {
    @ObservedObject var model: DesktopModel

    var body: some View {
        if let hold = model.state.restoreHold {
            let prerequisites = hold["prerequisites"].items
            let paused = prerequisites.filter { $0["code"] == "restore.affected_task" }
            let checks = prerequisites.filter { $0["code"] != "restore.affected_task" }
            DiagnosticCard(title: "Review restored data before resuming work", symbol: "externaldrive.badge.exclamationmark") {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Work is paused across all projects. Restarting won’t clear this pause.")
                    Text("1. Review interrupted sessions, checks and reservations. Resolve each open record.")
                    ForEach(checks.indices, id: \.self) { index in
                        prerequisite(checks[index])
                    }
                    Text("2. Open Workspace recovery and check the data folder. Review active work before stopping the service.")
                    Text("3. Stop the service. Use the offline database tools to verify the restored backup before releasing the hold. Paused tasks stay paused.")
                    if let root = model.managedDataDirectory, let key = model.identity?.instanceKey,
                       desktopDigest(root) == key, let command = BundledCLI.databaseCommand(for: root) {
                        DiagnosticDetails("Confirm this is the correct workspace before releasing the hold.",
                                          "\(command) release-hold")
                    } else {
                        Text("Open Workspace recovery to confirm the data folder before releasing the hold.")
                    }
                    if !paused.isEmpty {
                        StudioDisclosure("Tasks that will stay paused (\(paused.count))") {
                            ForEach(paused.indices, id: \.self) { index in
                                let task = model.state["tasks"].named(paused[index]["evidence"]["task_id"].text)
                                Text(verbatim: task.isNull ? "Task unavailable" : task["title"].text)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                        }
                    }
                    Text("To use a new empty folder and keep this data, resolve saved requests and disable start at login. Then choose Start fresh in Workspace recovery.")
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    private func prerequisite(_ item: J) -> some View {
        let evidence = item["evidence"]
        let task = model.state["tasks"].named(evidence["task_id"].text)
        let project = model.state["projects"].named(task["project_id"].text)
        let revision = model.state["revision"].text
        let notice = model.state["attention"].items.first { $0.id == "recovery_record:" + evidence.id }
        return VStack(alignment: .leading, spacing: 4) {
            Text(verbatim: [project["display_name"].text, task["title"].text, checkName(item)]
                .filter { !$0.isEmpty }.joined(separator: " · ")).font(.callout.bold())
            if evidence["path"].recorded {
                Text(verbatim: evidence["path"].text).textSelection(.enabled)
            }
            if model.target["kind"] != "recovery_record" && item["state"] != "satisfied" {
                if evidence["kind"] == "recovery", let notice {
                    let target = notice["target"]
                    if target["kind"] == "project_setup" ||
                        (target["kind"] == "recovery_record" && target["recovery_id"] == evidence["id"]
                            && target["task_id"] == task["id"] && target["attempt_id"] == task["active_attempt"]["id"]) {
                        Button(target["kind"] == "project_setup" ? "Review project settings" : "Review recovery record") {
                            model.openAttention(target, id: notice.id)
                        }.desktopAction(.navigation)
                    } else {
                        Text("No current action is available. Check the record in Service before releasing the hold.")
                    }
                } else if !task.isNull && !project.isNull {
                    Button("Review task in Decisions") {
                        model.openOverview(.decisions, revision: revision, project: project.id, task: task.id)
                    }.desktopAction(.navigation).accessibilityLabel("Review restore hold for \(task["title"].text)")
                }
            }
            DiagnosticDetails(item["code"].text, item["state"].words, item["message"].text, evidence.id)
        }
    }

    private func checkName(_ item: J) -> String {
        switch item["code"].text {
        case "restore.journal_identity": return "Verify the restore record offline."
        case "restore.completed_phase": return "Check offline that the restore finished."
        case "restore.displaced_inventory": return "Check offline for work from the previous workspace."
        case "restore.boot_identity": return "Check offline whether this Mac needs a restart."
        case "restore.external_reference": return "Verify this folder is available offline."
        case "restore.claim_unresolved": return "Check the interrupted reservation."
        case "restore.freeze_unresolved": return "Check the interrupted snapshot."
        case "restore.recovery_unresolved": return "Resolve the open recovery record."
        case "restore.check_unresolved": return "Verify that the check finished."
        case "restore.session_unresolved": return "Check whether the session stopped."
        default: return "Review this restore check before proceeding."
        }
    }
}

struct ProfileEvidence {
    let project: J
    let setup: J
    let selection: J

    var role: J { selection["role"] }
    var profile: J { selection["profile"] }

    var setupProven: Bool {
        setup["probe_receipts"].items.contains {
            $0["result"] == "success" && $0["capability_key"].recorded &&
                $0.agrees(with: selection, on: "role", "profile_hash") && $0.agrees(with: profile, on: "provider")
                && $0["adapter_hash"].recorded && $0["adapter_hash"] == selection["current_adapter_hash"]
        }
    }

    func currentCapability(_ bindings: [J], capabilities: [J]) -> J {
        let trip = project["trip"]
        let active = project["settings"]["roles"][role.text]
        guard setup["state"] == "activated", trip["readiness"] == "ready",
              trip.agrees(with: setup, on: "setup_operation_id"),
              active.agrees(with: profile, on: "provider", "model", "effort"),
              let binding = bindings.first(where: {
                  $0["project_id"].text == project.id && $0.agrees(with: setup, on: "setup_operation_id")
                      && $0.agrees(with: selection, on: "role", "profile_hash")
                      && $0["adapter_hash"] == selection["current_adapter_hash"]
                      && $0["project_config_revision_id"] == trip["active_config_revision_id"]
              }),
              published(binding, configuration: trip["configuration"]["configuration_hash"])
        else { return .null }
        return latestRecord(binding, capabilities: capabilities)
    }

    // A saved test cannot override a newer observation for the same tool, version and role.
    func latestRecord(_ binding: J, capabilities: [J]) -> J {
        guard binding["capability_id"].recorded else { return .null }
        let candidate = capabilities.first { $0.id == binding["capability_id"].text } ?? .null
        guard candidate["status"] == "supported", candidate["mode"] == "interactive_pty",
              candidate["config_hash"] == binding["capability_key"], candidate["role"] == role,
              candidate["provider"] == profile["provider"], candidate["version"].recorded,
              candidate["checked_at"].recorded, let row = candidate["rowid"].number else { return .null }
        for other in capabilities where other.agrees(with: candidate, on: "provider", "role", "mode", "version") {
            let checked = other["checked_at"].text
            if checked > candidate["checked_at"].text { return .null }
            if checked == candidate["checked_at"].text && other.id != candidate.id {
                guard let otherRow = other["rowid"].number, otherRow < row else { return .null }
            }
        }
        return candidate
    }

    private func published(_ binding: J, configuration: J) -> Bool {
        setup["runtime_admissions"].items.contains { admission in
            admission["project_id"].text == project.id && admission.fields["task_id"] == J.null
                && admission["probes"].items.contains { probe in
                    probe["state"] == "published" && probe["settings_revision"].isNull
                        && probe.agrees(with: binding, on: "role", "project_config_revision_id",
                                        "adapter_hash", "capability_id", "capability_key")
                        && probe["profile_hash"] == binding["runtime_profile_hash"]
                        && probe["profile"].agrees(with: profile, on: "provider", "model", "effort")
                        && (!configuration.recorded || probe["project_configuration_hash"] == configuration)
                }
        }
    }
}

@MainActor
private struct AgentDiagnostics: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let refresh: Int
    @State private var bindings: [J] = []
    @State private var error = ""
    @State private var loaded: [String] = []
    private var stamp: [String] { [model.state["revision"].text, String(refresh)] }

    private var setups: [J] {
        let current = model.state["trip_setups"].items.filter {
            $0["state"] != "aborted" && $0["state"] != "superseded"
        }
        return model.state["projects"].items.compactMap { project in
            guard model.projectID.isEmpty || project.id == model.projectID else { return nil }
            let id = project["trip"]["setup_operation_id"]
            return current.first { $0["project_id"].text == project.id && (id.isNull || $0["setup_operation_id"] == id) }
        }
    }

    var body: some View {
        let setups = self.setups
        let capabilities = model.state["capabilities"].items
        let rows = setups.flatMap { setup in
            setup["selected_profiles"].items.filter { $0["selection_state"] == "selected" && !$0["profile"].isNull }.map {
                ProfileEvidence(project: model.state["projects"].named(setup["project_id"].text), setup: setup, selection: $0)
            }
        }
        let current = rows.map { $0.currentCapability(loaded == stamp ? bindings : [], capabilities: capabilities) }
        let previous = capabilities.filter { item in !current.contains { !$0.isNull && $0.id == item.id } }
        DiagnosticCard(title: "Agent check history", symbol: "checkmark.shield") {
            Text("Project setup saves these checks. AgentPane confirms access again before work starts.")
            if !model.project.isNull {
                let access = model.teamAccess(model.project, ticket: model.task)
                if access.folderChanged || (model.task["lifecycle"] == "backlog" && access.applies(to: model.task, project: model.project)) {
                    Text(verbatim: access.hint)
                }
                DiagnosticTaskLink(model: model, project: model.project, reviewFolder: access.folderChanged)
            } else {
                Text("Choose a project to see its saved results.")
                Button("Open board") { model.navigate(.board) }.desktopAction(.navigation)
            }
            if loaded != stamp {
                ProgressView("Checking saved results…")
            } else if !error.isEmpty {
                StudioBadge("Couldn’t check task permissions", .error)
                Text("Check the service and refresh diagnostics.")
                DiagnosticDetails(error)
            }
        }.task(id: stamp) { await readBindings(stamp) }
        ForEach(setups.indices, id: \.self) { index in
            setupFailures(setups[index])
        }
        UnresolvedChecks(model: model)
        if !model.projectID.isEmpty {
            Button("Open project check history") {
                model.openProjectSetup()
                if model.page == .projects { model.projectSetupPanel = "History" }
            }.desktopAction(.navigation)
        }
        if rows.isEmpty { Text("No team checks yet. Choose your team in Project setup.") }
        ForEach(rows.indices, id: \.self) { index in
            let row = rows[index]
            let verified = current[index]
            DiagnosticCard(title: "\(row.project["display_name"].text) · \(row.role.words.capitalized)", symbol: "cpu") {
                VStack(alignment: .leading, spacing: studio.gap) {
                    Text(verbatim: [row.profile["provider"].text, row.profile["model"].text, row.profile["effort"].text].joined(separator: " · "))
                    StudioBadge(verified.isNull ? "No current access check" : "Task access verified", verified.isNull ? .pending : .success)
                    if row.setupProven { Text("Team response check saved") }
                    compatibility(row.selection["compatibility"])
                    if !verified.isNull {
                        DiagnosticDetails(verified["version"].text, verified["checked_at"].localTime, verified["config_hash"].text)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        StudioDisclosure("Earlier results (\(previous.count))") {
            ForEach(previous.indices, id: \.self) { index in
                let item = previous[index]
                VStack(alignment: .leading, spacing: 4) {
                    Text(verbatim: "\(item["provider"].text) · \(item["role"].words) · \(item["mode"].words) · \(item["status"].words)")
                    Text(verbatim: item["checked_at"].localTime).foregroundColor(studio.muted)
                    compatibility(item["compatibility"])
                    DiagnosticDetails(item["version"].text, item["config_hash"].text,
                                      item["gaps"].items.map(\.words).joined(separator: "\n"))
                    Divider()
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    private func readBindings(_ origin: [String]) async {
        bindings = []
        error = ""
        do {
            let reply = try await model.read("/api/diagnostics/runtime-bindings")
            let fields = ["project_id", "setup_operation_id", "profile_hash", "runtime_profile_hash",
                          "project_config_revision_id", "adapter_hash", "capability_id", "capability_key"]
            let roles = ["manager", "explorer", "plan_reviewer", "implementer", "code_reviewer", "final_verifier"]
            let rows = reply["bindings"].items
            guard rows.allSatisfy({ row in
                roles.contains(row["role"].text) && fields.allSatisfy { row[$0].recorded }
            }) else { throw DesktopError.invalid }
            guard !Task.isCancelled, stamp == origin else { return }
            bindings = rows
        } catch {
            guard !Task.isCancelled, stamp == origin else { return }
            self.error = (error as? DesktopError ?? .stale).localizedDescription
        }
        loaded = origin
    }

    @ViewBuilder private func compatibility(_ value: J) -> some View {
        if value["message"].recorded {
            Text(verbatim: value["message"].text)
            DiagnosticDetails(value["status"].words, value["observed_version"].text, value["action"].words,
                              value["pack_revision"].recorded ? "Compatibility revision " + value["pack_revision"].text : "",
                              value["contract_id"].text,
                              value["missing_evidence"].items.map(\.words).joined(separator: "\n"))
        }
    }

    @ViewBuilder private func setupFailures(_ setup: J) -> some View {
        let project = model.state["projects"].named(setup["project_id"].text)
        let failures = [setup["error"], setup["destination_preview_error"], setup["agents_file"]["error"]]
            + setup["sessions"].items.map { $0["launch_error"] }
            + setup["runtime_admissions"].items.flatMap { admission in
                [admission["failure_reason"]] + admission["probes"].items.map { $0["failure_reason"] }
            }
        if failures.contains(where: \.recorded) || !setup["recoveries"].items.isEmpty {
            Text(verbatim: "\(project["display_name"].text) · Some agent checks need attention").font(.headline)
            DiagnosticDetails(setup["setup_operation_id"].text, failures.filter(\.recorded).map(\.text).joined(separator: "\n"))
            if !setup["recoveries"].items.isEmpty || setup["state"].oneOf("applying", "recovery_required") {
                Button("Review interrupted work") {
                    model.openOverview(.projects, revision: model.state["revision"].text, project: project.id)
                }.desktopAction(.navigation)
            } else {
                DiagnosticTaskLink(model: model, project: project)
            }
        }
    }
}

private struct RestartRow: Identifiable {
    let candidate: J
    let task: J
    let project: J
    let session: J
    let action: J
    var id: String { candidate["session_id"].text }
    let current: Bool
    var resumable: Bool { action["kind"] == "exact_resume" && action["operation"] == "restart_resume" }
    var selectionKey: J {
        ["binding": action["binding"], "transcript_epoch": session["transcript_epoch"],
         "project": project["display_name"], "path": project["repository_path"],
         "repository": project["repository_identity"], "title": task["title"],
         "provider": session["provider"], "role": session["role"], "version": session["launch"]["executable_version"],
         "resume_count": session["resume_count"], "updated_at": candidate["updated_at"]]
    }
    var projectName: String {
        project["display_name"].recorded ? project["display_name"].text : "Project unavailable"
    }
    var label: String {
        let title = task["title"].recorded ? task["title"].text : "Task unavailable"
        return [projectName, title, session["role"].words, session["provider"].text, session["launch"]["executable_version"].text]
            .filter { !$0.isEmpty }.joined(separator: " · ")
    }

    init(_ candidate: J, state: J) {
        self.candidate = candidate
        let task = state["tasks"].named(candidate["task_id"].text)
        let session = state["active_sessions"].named(candidate["session_id"].text)
        self.task = task
        self.session = session
        let attempt = task["active_attempt"]
        let project = state["projects"].named(task["project_id"].text)
        self.project = project
        current = !project.isNull && candidate.isOpenRestart(for: task, session: session)
        guard current else { action = .null; return }
        action = state["continuation_actions"].items.first { item in
            let binding = item["binding"]
            guard item["enabled"].flag, item["owner"] == "human",
                  binding.agrees(with: candidate, on: "task_id", "attempt_id", "session_id"),
                  binding.agrees(with: session, on: "role_generation_id", "task_id", "attempt_id"),
                  binding["candidate_state"] == candidate["state"], binding["project_id"] == project["id"],
                  binding["expected_project_version"] == project["version"],
                  binding["expected_task_version"] == task["version"],
                  binding["settings_revision"] == session["config_revision"],
                  binding["selected_checks_revision"] == attempt["selected_checks_revision"],
                  binding["plan_hash"] == attempt["plan_hash"], binding["candidate_hash"] == attempt["candidate_hash"]
            else { return false }
            switch item["kind"].text {
            case "exact_resume":
                return item["operation"] == "restart_resume" && state.restoreHold == nil
                    && session["status"] == "exited" && session["generation_status"] == "exited"
                    && !session["has_newer_generation"].asserted && ["parked", "failed"].contains(candidate["state"].text)
                    && session["transcript_epoch"].recorded && session["provider_failure_holds"].items.isEmpty
                    && !session["failure_stop_fenced"].flag && session["validation_cell"].isNull
                    && !state.retiredExecution(for: task)
            case "continue_fresh_dispatch": return item["operation"] == "continue"
            case "recover_ownership": return item["operation"] == "resolve_recovery"
            default: return false
            }
        } ?? .null
    }
}

private struct RestartSelection {
    static let limit = 200
    let chosen: [RestartRow]
    let visible: [RestartRow]
    let hidden: Set<String>
    let linkUnavailable: Bool
    let stale: Bool
    let count: Int

    init(rows: [RestartRow], selection: [String: J], filter: String, linkedSession: String, linkValid: Bool,
         project: String, task: String) {
        let matches = rows.filter { row in
            guard project.isEmpty || row.project.id == project,
                  task.isEmpty || row.task.id == task else { return false }
            guard linkedSession.isEmpty || (linkValid && row.id == linkedSession) else { return false }
            return filter.isEmpty || row.label.localizedCaseInsensitiveContains(filter)
                || row.project["repository_path"].text.localizedCaseInsensitiveContains(filter)
                || row.id.localizedCaseInsensitiveContains(filter)
        }
        let selected = rows.filter { selection[$0.id] != nil }
        count = selection.count
        chosen = selected
        visible = matches
        linkUnavailable = !linkedSession.isEmpty && !linkValid
        hidden = Set(selection.keys).subtracting(matches.map(\.id))
        stale = selected.count != selection.count || Set(selected.map(\.id)) != Set(selection.keys)
            || selected.contains { !$0.resumable || selection[$0.id] != $0.selectionKey }
    }

    var counts: String { "\(count) selected · \(count - hidden.count) visible · \(hidden.count) hidden" }

    var projects: [String] {
        let groups = Dictionary(grouping: chosen, by: { $0.project.id })
        return groups.values.compactMap { rows -> String? in
            guard let first = rows.first else { return nil }
            let hiddenCount = rows.filter { hidden.contains($0.id) }.count
            let path = first.project["repository_path"].text
            let location = path.isEmpty ? first.project.id : path
            return "\(first.projectName) · \(rows.count) selected · \(hiddenCount) hidden\n\(location)"
        }.sorted()
    }
}

@MainActor
private struct RestartPanel: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let refresh: Int
    @Binding var linkedSession: String
    let recover: () -> Void
    @State private var allSessions = false
    private var scoped: Bool { !allSessions && (!model.projectID.isEmpty || !model.taskID.isEmpty) }
    @State private var previewStamp: [String]?
    @State private var previewNumber = 0
    @State private var selection: [String: J] = [:]
    @State private var receipt: J = .null
    @State private var receiptLabels: [String: String] = [:]
    @State private var filter = ""
    private var revision: String { model.state["revision"].text }
    private var stamp: [String] { model.diagnosticSelection + [revision, String(refresh)] }
    private var scope: RestartSelection {
        let rows = model.state["restart_candidates"].items.map { RestartRow($0, state: model.state) }
        let linked = rows.filter { $0.id == linkedSession }
        let valid = linkedSession == model.sessionID && linked.count == 1 && linked.allSatisfy { row in
            row.current && row.session.id == linkedSession
                && (model.taskID.isEmpty || row.task == model.task)
                && (model.projectID.isEmpty || row.project == model.project)
        }
        return RestartSelection(rows: rows, selection: selection, filter: filter, linkedSession: linkedSession, linkValid: valid,
                                project: scoped ? model.projectID : "", task: scoped ? model.taskID : "")
    }

    var body: some View {
        let scope = self.scope
        VStack(alignment: .leading, spacing: 10) {
            ScrollView {
                VStack(alignment: .leading, spacing: studio.gap) {
                    Label("Interrupted sessions", systemImage: "arrow.clockwise").font(.title2.bold()).accessibilityAddTraits(.isHeader)
                    if model.workspaceIndex.restoreHeld {
                        Text("Review the restored data in Recovery before resuming sessions.")
                        Button("View recovery steps", action: recover).desktopAction(.navigation)
                    }
                    VStack(alignment: .leading, spacing: studio.gap) { autoResume }.studioCard()
                    if !receipt.isNull { outcomes }
                    VStack(alignment: .leading, spacing: studio.gap) { restartPreview }.studioCard()
                    VStack(alignment: .leading, spacing: studio.gap) { restartList(scope) }.studioCard()
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
            reviewSelection(scope)
        }
    }

    @ViewBuilder private var restartPreview: some View {
        HStack {
            Button("Preview restart") {
                previewStamp = stamp
                previewNumber += 1
            }.desktopAction(.secondary)
            Text("Preview won’t stop or resume work. Check active sessions before stopping the service.")
                .font(.callout).foregroundColor(studio.muted)
            DesktopHelp("Restart checks", "Wait for a confirmed stop before starting the service again. A restart won’t clear recovery or provider holds. Preview checks all projects, regardless of the filter.")
        }
        if let previewStamp {
            if previewStamp == stamp {
                DiagnosticRead(model: model, path: "/api/restart-preview") { reply in
                    preview(reply)
                }.id(previewNumber)
            } else {
                Text("The workspace changed. Choose Preview restart again.")
            }
        }
    }

    @ViewBuilder private func restartList(_ scope: RestartSelection) -> some View {
        let active = scope.visible.filter(\.current)
        let earlier = scope.visible.filter { !$0.current }
        let eligible = active.filter(\.resumable)
        let additions = eligible.filter { selection[$0.id] == nil }
        let overLimit = selection.count + additions.count > RestartSelection.limit
        HStack {
            let heading = scoped ? (model.taskID.isEmpty ? "This project" : "This task") : "Sessions across all projects"
            Text(linkedSession.isEmpty ? heading : "Selected session").font(.headline)
            DesktopHelp("Restart", "A session keeps its original provider and command-line tool. After an upgrade, check compatibility in AI tools. A new session requires a separate decision. Filtering keeps all selections.")
            Spacer()
            if scoped || !linkedSession.isEmpty || !filter.isEmpty {
                Button("Show all sessions") {
                    allSessions = true
                    linkedSession = ""
                    filter = ""
                }.desktopAction(.navigation)
            } else if !model.projectID.isEmpty || !model.taskID.isEmpty {
                Button("Return to selection") { allSessions = false }.desktopAction(.navigation)
            }
        }
        if !linkedSession.isEmpty {
            if scope.linkUnavailable {
                Text("The linked session changed or is unavailable. Reopen it from Sessions or choose Show all sessions to review the list.")
            }
            DiagnosticDetails("Session " + linkedSession)
        }
        Text("Filter sessions").font(.headline)
        TextField("Project, folder, task, role or session", text: $filter).desktopFind()
        HStack {
            Text("\(scope.visible.count) matching · \(eligible.count) eligible to resume")
            Spacer()
            Button("Select eligible sessions") {
                for row in additions { selection[row.id] = row.selectionKey }
            }.desktopAction(.secondary).disabled(additions.isEmpty || overLimit || scope.stale)
        }
        if overLimit { Text("Narrow the filter or clear some selections. You can request up to \(RestartSelection.limit) sessions.") }
        if scope.visible.isEmpty && linkedSession.isEmpty && filter.isEmpty {
            Text("No interrupted sessions here. Preview restart to check active sessions without stopping work.")
        } else if scope.visible.isEmpty && !filter.isEmpty {
            Text("No matches. Change the filter or choose Show all sessions.")
        }
        ForEach(active) { row in restartRow(row) }
        if !linkedSession.isEmpty || active.isEmpty {
            ForEach(earlier) { row in restartRow(row) }
        } else if !earlier.isEmpty {
            StudioDisclosure("Other restart records (\(earlier.count))") {
                ForEach(earlier) { row in restartRow(row) }
            }
        }
    }

    @ViewBuilder private func reviewSelection(_ scope: RestartSelection) -> some View {
        Text(verbatim: scope.counts).font(.headline)
        if scope.stale {
            Text("A selected session changed or disappeared. Clear the selection and review the current list.")
        } else if !scope.chosen.isEmpty {
            ScrollView {
                Text(verbatim: scope.projects.joined(separator: "\n"))
                    .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
            }.frame(maxHeight: 80)
        }
        if !scope.hidden.isEmpty && !scope.stale {
            Text("Hidden sessions are also selected. Choose Show all sessions to review them.").font(.callout.bold())
        }
        Text("AgentPane checks one session now or queues up to four if you select several. Resuming can use credits.")
            .font(.callout)
        HStack {
            Button("Clear selection") { selection = [:] }.desktopAction(.secondary).disabled(selection.isEmpty)
            Spacer()
            Button("Resume selected (\(scope.count))…") { resume(scope) }
                .desktopAction(.primary)
                .disabled(scope.stale || scope.linkUnavailable || scope.chosen.isEmpty
                          || scope.count > RestartSelection.limit || model.pending != nil)
        }
    }

    @ViewBuilder private var autoResume: some View {
        let settings = model.state["instance_settings"]
        if case .bool(let enabled) = settings["auto_resume_eligible"],
           let version = settings["version"].number, version >= 0, version < Int64.max {
            let title = enabled ? "Ask before resuming" : "Resume interrupted sessions automatically"
            let effect = enabled
                ? "Wait for you to resume interrupted sessions across all projects. Queued requests and running agents can still finish."
                : "The service may resume eligible sessions now and after future restarts without asking again. This can use provider quota across all projects, regardless of your selection or filter."
            HStack {
                Text(enabled
                    ? "Interrupted sessions can resume automatically in all projects. This can use credits even when nothing is selected here."
                    : "Interrupted sessions wait for you to resume them in all projects.")
                .fixedSize(horizontal: false, vertical: true)
                Spacer()
                Button(title + "…") {
                    guard model.state["instance_settings"] == settings else { return model.changedSelection() }
                    let projects = model.state["projects"].items.map {
                        "\($0["display_name"].text) · \($0["repository_path"].text)"
                    }.sorted().joined(separator: "\n")
                    let scope = projects.isEmpty ? "Applies to future projects." : "Current projects\n" + projects
                    let command: J = ["kind": "set_auto_resume", "operation_id": .string(UUID().uuidString),
                                      "expected_version": .int(version), "enabled": .bool(!enabled)]
                    model.submit("/api/command", body: command, confirm: title,
                                 detail: "\(effect)\n\n\(scope)\n\nSettings version \(version)", validate: { reply in
                        let result = reply["result"]
                        let expected: J = enabled ? "auto_resume_disabled" : "auto_resume_enabled"
                        return result["entity_kind"] == "instance_settings" && result["entity_id"] == "local"
                            && result["state"] == expected && result["version"].number == version + 1
                    }, onSuccess: { _ in
                        model.showError(enabled ? "Interrupted sessions now wait for you." : "Interrupted sessions can now resume automatically.")
                    })
                }.desktopAction(.secondary).disabled(model.pending != nil)
            }
        } else {
            Text("Couldn’t load the resume setting. Refresh diagnostics.")
        }
    }

    private func preview(_ reply: J) -> some View {
        let snapshot = reply["snapshot"]
        let sessions = reply["sessions"].items
        return DiagnosticCard(title: "Restart preview", symbol: "list.bullet") {
            VStack(alignment: .leading, spacing: 6) {
                Text("All projects · Checked \(snapshot["captured_at"].localTime). The service checks again before resuming.")
                if snapshot["draining"].flag || snapshot["dispatch_enabled"] == false {
                    Text("The service isn’t accepting new work. Wait for the stop to finish or check Workspace recovery.")
                }
                if snapshot["process_inventory"] != "satisfied" || snapshot["boot_identity"] != "satisfied" {
                    Text("The service couldn’t verify all running processes. Check again before restarting.")
                }
                DiagnosticDetails(snapshot["notice"].text, "Processes " + snapshot["process_inventory"].words,
                                  "System startup " + snapshot["boot_identity"].words)
                if sessions.isEmpty { Text("No recorded sessions.") }
                ForEach(sessions.indices, id: \.self) { index in
                    previewSession(sessions[index])
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @ViewBuilder private func previewSession(_ entry: J) -> some View {
        let decision = entry["decision"]
        let subject = decision["subject"]
        let task = model.state["tasks"].named(subject["task_id"].text)
        let project = model.state["projects"].named(subject["project_id"].text)
        let session = model.state["active_sessions"].named(subject["session_id"].text)
        Divider()
        Text(verbatim: [project["display_name"].text, task["title"].text, session["role"].words, entry["classification"].words]
            .filter { !$0.isEmpty }.joined(separator: " · ")).font(.headline)
        if entry["can_resume_now"].flag {
            Text("Eligible for a new check. Review the restart list before requesting resume.")
        } else if entry["could_resume_after_confirmed_shutdown"].flag {
            Text("This session must stop first. Wait for a confirmed shutdown and check again after restart.")
        } else if decision["reason_code"] == "restart.restore_hold_active" {
            Text("Open Recovery to check the restored workspace first.")
        } else {
            switch entry["classification"].text {
            case "complete": Text("No restart action is needed.")
            case "uncertain": Text("The service can’t confirm the last session stopped. Check Recovery and History before continuing.")
            case "fresh_only": Text("This session can’t resume. Review the task in Decisions before starting new work.")
            case "awaiting_approval": Text("Review the task’s approvals and queue status in Decisions.")
            default: Text("Resume is blocked. Review the task in Decisions and check provider compatibility in AI tools.")
            }
        }
        DiagnosticDetails(subject["session_id"].text, subject["attempt_id"].text,
                          decision["reason_code"].text, decision["primary_blocker"]["message"].text)
    }

    private func restartRow(_ row: RestartRow) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack {
                if row.resumable {
                    Toggle(row.label, isOn: Binding(get: { selection[row.id] != nil }, set: { check in
                        guard !check || selection.count < RestartSelection.limit else { return }
                        selection[row.id] = check ? row.selectionKey : nil
                    })).toggleStyle(.checkbox)
                        .disabled(selection[row.id] == nil && selection.count >= RestartSelection.limit)
                        .accessibilityLabel("Select \(row.label), session \(row.id)")
                } else { Text(verbatim: row.label).font(.headline) }
                Spacer()
                if row.task["active_attempt"]["id"].recorded && row.task["active_attempt"]["id"] == row.candidate["attempt_id"] {
                    Button("Open Decisions") { openDecisions(row) }
                        .desktopAction(.navigation)
                        .accessibilityLabel("Open Decisions for \(row.label)")
                }
            }
            Text(verbatim: row.project["repository_path"].text).font(.callout).textSelection(.enabled)
            if row.resumable {
                Text("Eligible for another check. Resume continues this session with its original provider.")
            } else if row.candidate["state"] == "skipped" {
                Text("This skipped session can’t resume. If it still blocks work, see the recovery instructions for stale sessions in Operations.")
            } else if !row.session["provider_failure_holds"].items.isEmpty {
                Text("A provider pause blocks this session. Review the provider hold before lifting it.")
                Button("Review provider hold") { reviewHold(row) }.desktopAction(.navigation)
                    .accessibilityLabel("Review provider hold for \(row.label)")
            } else if row.candidate["state"] == "queued_capacity" || row.candidate["state"] == "admitting" {
                Text("The service is checking or waiting to resume this session. Refresh diagnostics for its latest status.")
            } else if row.candidate["state"] == "pending_reconciliation" {
                Text("The service must confirm the previous session stopped. Check Recovery before continuing.")
            } else if ["resumed", "released_fresh_dispatch", "cancelled"].contains(row.candidate["state"].text) {
                Text("This record is closed. Check History for the outcome.")
            } else if row.action["kind"] == "continue_fresh_dispatch" {
                Text("This session can’t resume. Review a new start in Decisions.")
            } else if row.action["kind"] == "recover_ownership" {
                Text("Open Decisions to review the recovery record first.")
            } else {
                Text("No resume is available. Preview restart to check current conditions.")
            }
            DiagnosticDetails("Session " + row.id, row.action["reason"].text, row.candidate["state"].words,
                              row.candidate["reason"].text, row.candidate["updated_at"].localTime,
                              row.candidate["attempt_id"].text, row.session["role_generation_id"].text, row.session["transcript_epoch"].text)
            Divider()
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private func reviewHold(_ row: RestartRow) {
        guard model.state["restart_candidates"].items.contains(row.candidate),
              model.state["active_sessions"].named(row.id) == row.session,
              row.session.agrees(with: row.candidate, on: "task_id", "attempt_id"),
              model.state["tasks"].named(row.task.id) == row.task,
              row.task["active_attempt"]["id"] == row.candidate["attempt_id"],
              row.project.id == row.task["project_id"].text, !row.project.id.isEmpty
        else { return model.changedSelection() }
        model.openOverview(.diagnostics, revision: revision, project: row.project.id, task: row.task.id)
        guard model.task == row.task, model.target.isNull else { return }
        model.sessionID = row.id
        recover()
    }

    private func openDecisions(_ row: RestartRow) {
        guard model.state["tasks"].named(row.task.id) == row.task,
              model.state["restart_candidates"].items.contains(row.candidate),
              RestartRow(row.candidate, state: model.state).action == row.action else { return model.changedSelection() }
        let recoveryID = row.action["binding"]["recovery_id"]
        if recoveryID.recorded {
            guard let notice = model.state["attention"].items.first(where: {
                let target = $0["target"]
                return target["kind"] == "recovery_record" && target["recovery_id"] == recoveryID
                    && target["project_id"] == row.project["id"]
                    && target.agrees(with: row.candidate, on: "task_id", "attempt_id")
            }) else { return model.changedSelection() }
            model.openAttention(notice["target"], id: notice.id)
        } else {
            model.openOverview(.decisions, revision: revision, project: row.task["project_id"].text, task: row.task.id)
        }
    }

    private func resume(_ reviewed: RestartSelection) {
        let chosen = reviewed.chosen
        let ids = chosen.map(\.id)
        let currentScope = scope
        guard !reviewed.stale, !currentScope.stale, !reviewed.linkUnavailable, !currentScope.linkUnavailable,
              currentScope.hidden == reviewed.hidden,
              (1...RestartSelection.limit).contains(ids.count), Set(ids) == Set(selection.keys), Set(ids).count == ids.count,
              chosen.allSatisfy({ row in
                  let current = RestartRow(row.candidate, state: model.state)
                  return model.state["restart_candidates"].items.contains(row.candidate)
                      && current.resumable && current.session == row.session && current.selectionKey == row.selectionKey
                      && selection[row.id] == current.selectionKey
              }) else { return model.changedSelection() }
        let body: J = ["kind": "restart_resume", "operation_id": .string(UUID().uuidString),
                       "session_ids": .array(ids.map(J.string))]
        let targets = chosen.map { row in
            let visibility = reviewed.hidden.contains(row.id) ? "Hidden by filter" : "Visible"
            return """
            \(visibility) · \(row.label)
            Project \(row.project.id) · Ticket \(row.task.id) · Run \(row.candidate["attempt_id"].text)
            Session \(row.id) · Epoch \(row.session["transcript_epoch"].text)
            """
        }
        let effect = ids.count == 1 ? "Check this session now." : "Queue up to four selected sessions. The service lists any it skips."
        let detail = """
        \(reviewed.counts)
        \(effect) Eligible sessions can resume work and use provider quota.\(reviewed.hidden.isEmpty ? "" : " Hidden selections are included.")

        Affected projects
        \(reviewed.projects.joined(separator: "\n\n"))

        \(targets.joined(separator: "\n\n"))
        """
        model.submit("/api/operation", body: body, confirm: "Resume selected sessions",
                     detail: detail, validate: { reply in
            let result = reply["result"]
            let queued = result["queued_ids"].items.map(\.text)
            let omitted = result["omitted_ids"].items.map(\.text)
            let outcomes = result["outcomes"].items
            guard result["selected_ids"] == body["session_ids"], outcomes.count == ids.count,
                  Set(outcomes.map { $0["session_id"].text }) == Set(ids),
                  Set(queued).count == queued.count, queued.count <= 4,
                  Set(omitted).count == omitted.count, result["omitted_count"].number == Int64(omitted.count),
                  Set(queued).isDisjoint(with: omitted), Set(queued + omitted).isSubset(of: Set(ids)) else { return false }
            return outcomes.allSatisfy { outcome in
                let id = outcome["session_id"].text
                switch outcome["state"].text {
                case "queued":
                    return ids.count > 1 && queued.contains(id) && result["state"] == "queued"
                        && outcome["batch_operation_id"] == body["operation_id"]
                case "queued_capacity": return ids.count == 1 && queued.contains(id) && result["state"] == "queued"
                case "admitting", "resumed": return ids.count == 1 && queued.isEmpty && omitted.isEmpty && result["state"] == outcome["state"]
                case "omitted", "failed", "blocked", "held", "stale_outcome_ignored":
                    return omitted.contains(id) && result["state"] == (queued.isEmpty ? "completed" : "queued")
                default: return false
                }
            }
        }, onSuccess: { reply in
            receiptLabels = Dictionary(uniqueKeysWithValues: chosen.map { ($0.id, $0.label) })
            receipt = reply["result"]
            selection = [:]
            previewStamp = nil
            model.showError("Resume requested. Check Sessions for progress and Last resume request for details.")
        })
    }

    private var outcomes: some View {
        let results = receipt["outcomes"].items
        return DiagnosticCard(title: "Last resume request", symbol: "clock.arrow.circlepath") {
            VStack(alignment: .leading, spacing: 5) {
                Text("Queued \(receipt["queued_ids"].items.count) · Skipped \(receipt["omitted_count"].metric). The service checks each queued session again before it starts.")
                ForEach(results.indices, id: \.self) { index in
                    let outcome = results[index]
                    let label = receiptLabels[outcome["session_id"].text] ?? "Session"
                    Text(verbatim: "\(label) · \(outcome["state"].words)").font(.headline)
                    if outcome["delivery"] == "uncertain_or_delivered" {
                        Text("The session may already have resumed. Check Sessions and History before requesting more work.")
                    } else if outcome["reason_code"] == "restart.provider_failure_hold" {
                        Text("Open Recovery to review the provider hold.")
                    } else if outcome["reason_code"] == "restart.trip_not_ready" {
                        Text("Review this project in Project setup.")
                    } else if receipt["omitted_ids"].items.contains(outcome["session_id"]) {
                        Text("Preview restart and review the current conditions before trying again.")
                    }
                    if outcome["next_due_at"].recorded { Text("Next check \(outcome["next_due_at"].localTime)") }
                    DiagnosticDetails(outcome["session_id"].text, outcome["reason"].text)
                }
                DiagnosticDetails(receipt["operation_id"].text)
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

private enum ImportFileProblem: LocalizedError {
    case missing, unreadable, notFile, tooLarge, empty

    var errorDescription: String? {
        switch self {
        case .missing: return "File not found. Choose a Markdown file you can open."
        case .unreadable: return "Can’t read this file. Check access in Finder or choose a readable copy."
        case .notFile: return "Choose a single Markdown file instead of a folder or device."
        case .tooLarge: return "This file exceeds 2 MiB. Choose a smaller legacy task."
        case .empty: return "This file is empty. Choose a legacy task with its header and sections."
        }
    }

    // The service resolves symbolic links before parsing. Bind the preview to that same file.
    static func resolve(_ path: String) async throws -> String {
        guard let resolved = realpath(path, nil) else {
            throw errno == ENOENT || errno == ENOTDIR ? Self.missing : Self.unreadable
        }
        defer { free(resolved) }
        guard let source = String(validatingUTF8: resolved),
              let attributes = try? FileManager.default.attributesOfItem(atPath: source),
              let size = attributes[.size] as? NSNumber else { throw Self.unreadable }
        guard attributes[.type] as? FileAttributeType == .typeRegular else { throw Self.notFile }
        guard FileManager.default.isReadableFile(atPath: source) else { throw Self.unreadable }
        guard size.int64Value > 0 else { throw Self.empty }
        guard size.int64Value <= 2 * 1024 * 1024 else { throw Self.tooLarge }
        return source
    }
}

@MainActor
private struct LegacyImport: View {
    @Environment(\.studio) private var studio
    private struct Preview {
        let input: String
        let destination: J
        let result: J
    }

    @ObservedObject var model: DesktopModel
    @State private var path = ""
    @State private var preview: Preview?
    @State private var reading = false
    @State private var error = ""
    @State private var sequence = 0
    @State private var importedID = ""
    private var project: J { model.project }
    private var tripReady: Bool { model.state.workflowForProject(project.id).tripReady }
    private var version: J { project["version"] }
    private var pathProblem: String? {
        if path.isEmpty { return "Choose a file or enter its full path." }
        if !path.hasPrefix("/") || path.utf8.contains(0) {
            return "Enter a full file path starting with / or use Choose file."
        }
        if version.number == nil { return "Refresh diagnostics to check the destination project." }
        return nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ScrollView {
                VStack(alignment: .leading, spacing: studio.gap) {
                    HStack {
                        Label("Import an earlier task", systemImage: "square.and.arrow.down").font(.title2.bold()).accessibilityAddTraits(.isHeader)
                        DesktopHelp("Legacy Markdown", "Choose a UTF-8 file up to 2 MiB. Its name before the extension must match the task ID. Keep the original header between --- lines, one title, then Context, Acceptance Criteria, Progress, Validation with Runs and Bugs, Questions / Decisions and Activity in order.")
                    }
                    Text("Import keeps the original file, task fields, runs and bug history. It won’t start work.")
                    if project.isNull {
                        Text("Select a destination project above.")
                        if model.state["projects"].items.isEmpty {
                            Button("Add project") { model.addProject() }.desktopAction(.navigation)
                        }
                    } else {
                        Text(verbatim: "Destination · \(project["display_name"].text)\n\(project["repository_path"].text)")
                            .textSelection(.enabled)
                    }
                    VStack(alignment: .leading, spacing: studio.gap) { sourceField }.studioCard()
                    if let preview {
                        if matches(preview) {
                            summary(preview)
                        } else {
                            Text("The file or project changed. Preview again.")
                        }
                    }
                    if !importedID.isEmpty { importedTicket }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
            HStack {
                if !project.isNull && !tripReady {
                    Text("Set up TRIP in this project before importing.")
                        .foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
                }
                Spacer()
                if let preview, matches(preview) {
                    Button("Preview again") { requestPreview() }.desktopAction(.secondary)
                    if tripReady {
                        Button("Import task…") { submit(preview) }
                            .desktopAction(.primary).disabled(model.pending != nil)
                    }
                } else {
                    Button("Preview import") { requestPreview() }
                        .desktopAction(tripReady ? .primary : .secondary).disabled(pathProblem != nil || project.isNull || reading)
                }
                if !project.isNull && !tripReady {
                    Button("Finish setup") { model.openProjectSetup() }.desktopAction(.primary)
                }
            }
        }
        .onChange(of: model.projectID) { _ in invalidate() }
        .onDisappear { invalidate() }
    }

    @ViewBuilder private var sourceField: some View {
        Text("Markdown file").font(.headline)
        HStack {
            TextField("Full path to the Markdown file", text: Binding(get: { path }, set: { setPath($0) }))
                .onSubmit { requestPreview() }
            Button("Choose file…") { chooseFile() }.desktopAction(.secondary)
        }
        if reading {
            ProgressView("Checking the selected file…")
        } else if let pathProblem, !project.isNull {
            Text(verbatim: pathProblem).font(.callout)
        } else if !error.isEmpty {
            Label(error, systemImage: "exclamationmark.triangle").fixedSize(horizontal: false, vertical: true)
        } else if preview == nil {
            Text("Preview reads one Markdown file up to 2 MiB. It won’t import anything.").foregroundColor(studio.muted)
        }
    }

    private func chooseFile() {
        let panel = NSOpenPanel()
        panel.title = "Choose a legacy task Markdown file"
        panel.prompt = "Choose file"
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        let identity = model.identity
        guard panel.runModal() == .OK, let url = panel.url, url.isFileURL,
              identity == model.identity, model.page == .diagnostics else { return }
        setPath(url.path)
    }

    private func setPath(_ value: String) {
        invalidate()
        path = value
    }

    private func invalidate() {
        sequence += 1
        preview = nil
        importedID = ""
        error = ""
        reading = false
    }

    private func requestPreview() {
        guard pathProblem == nil, !project.isNull, !reading, !model.readOnly, let identity = model.identity else { return }
        invalidate()
        reading = true
        let submitted = path, destination = project, origin = sequence
        Task {
            defer { if sequence == origin { reading = false } }
            guard sequence == origin, model.page == .diagnostics, model.identity == identity else { return }
            do {
                let source = try await ImportFileProblem.resolve(submitted)
                guard sequence == origin, model.page == .diagnostics, model.identity == identity,
                      destination.id == project.id, destination["version"] == version else { throw DesktopError.stale }
                let request: J = ["kind": "legacy_preview", "source": .string(submitted)]
                let response = try await model.read("/api/operation", body: request)
                let result = try await Self.verifiedPreview(response["result"])
                guard result["source"].text == source else { throw DesktopError.stale }
                let item = Preview(input: submitted, destination: destination, result: result)
                guard sequence == origin, model.identity == identity, model.page == .diagnostics, matches(item)
                else { throw DesktopError.stale }
                preview = item
            } catch {
                guard sequence == origin, model.identity == identity, model.page == .diagnostics else { return }
                switch error {
                case let problem as ImportFileProblem: self.error = problem.localizedDescription
                case DesktopError.refused:
                    self.error = "The service couldn’t read this legacy task. Check file access and the Markdown header. Match the filename to the task ID and preview again."
                case DesktopError.stale, is CancellationError:
                    self.error = "The file or destination changed. Check both and preview again."
                default: self.error = (error as? DesktopError ?? .unavailable).localizedDescription
                }
            }
        }
    }

    private nonisolated static func verifiedPreview(_ result: J) async throws -> J {
        let fields = result["frontmatter"], source = result["source_text"].text
        guard result["source"].text.hasPrefix("/"), fields["id"].recorded, fields["title"].recorded,
              ["todo", "in_progress", "implemented", "verified"].contains(fields["status"].text),
              ["low", "normal", "high"].contains(fields["priority"].text),
              case .string = result["sections"]["Context"], case .string = result["sections"]["Acceptance Criteria"],
              case .array = result["validation_runs"], case .array = result["validation_bugs"],
              !source.isEmpty, source.utf8.count <= 2 * 1024 * 1024,
              desktopDigest(source) == result["source_hash"].text else { throw DesktopError.invalid }
        var verified = result
        verified["source_text"] = .null
        return verified
    }

    private func matches(_ item: Preview) -> Bool {
        item.input == path && item.destination.id == project.id && item.destination["version"] == version
            && item.destination["repository_identity"] == project["repository_identity"]
            && item.destination["repository_path"] == project["repository_path"]
    }

    private func summary(_ item: Preview) -> some View {
        let result = item.result
        let fields = result["frontmatter"]
        return DiagnosticCard(title: "Review import", symbol: "doc.text") {
            VStack(alignment: .leading, spacing: 8) {
                Text(verbatim: fields["title"].text).font(.headline)
                Text(verbatim: "Resolved source · " + result["source"].text).textSelection(.enabled)
                Text("\(fields["priority"].words) priority · \(fields["status"].words) · \(result["validation_runs"].items.count) runs · \(result["validation_bugs"].items.count) bugs")
                Text(fields["status"] == "verified" ? "Imports as completed." : "Imports to Drafts.")
                if fields["attention"] == "waiting_for_input" || ["in_progress", "implemented"].contains(fields["status"].text) {
                    Text("The imported task will need your input.")
                }
                Text("If the file changes, choose Preview again. If the task ID already exists, check the original task before importing.")
                    .font(.callout).foregroundColor(studio.muted)
                StudioDisclosure("Context and acceptance criteria") {
                    Text(verbatim: result["sections"]["Context"].text + "\n\n" + result["sections"]["Acceptance Criteria"].text)
                        .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
                }
                DiagnosticDetails("Task " + fields.id, "Source SHA-256 " + result["source_hash"].text)
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func submit(_ item: Preview) {
        let result = item.result, destination = item.destination
        let fields = result["frontmatter"]
        guard matches(item), preview?.result == result else { return model.changedSelection() }
        guard model.state.workflowForProject(destination.id).tripReady else {
            model.showError("Finish TRIP setup for this project before importing a task.")
            return
        }
        let body: J = ["kind": "legacy_import", "operation_id": .string(UUID().uuidString),
                       "project_id": destination["id"], "expected_project_version": destination["version"],
                       "source": result["source"], "expected_source_hash": result["source_hash"]]
        let detail = """
        Import \(fields["title"].text) into \(destination["display_name"].text).
        \(destination["repository_path"].text)
        The service keeps the original file and imports its contents and history. No work will start.

        Source \(result["source"].text)
        Ticket \(fields.id) · Project \(destination.id) · Version \(destination["version"].metric)
        SHA-256 \(result["source_hash"].text)
        """
        model.submit("/api/operation", body: body, confirm: "Import task", detail: detail, validate: { reply in
            reply["result"]["task_id"] == fields["id"] && reply["result"]["source"] == result["source"]
        }, onSuccess: { _ in
            invalidate()
            importedID = fields.id
            model.showError("Import confirmed. Review the task in \(destination["display_name"].text).")
        })
    }

    @ViewBuilder private var importedTicket: some View {
        let ticket = model.state["tasks"].named(importedID)
        let revision = model.state["revision"].text
        if !ticket.isNull && ticket["project_id"] == project["id"] {
            Button("Open imported task") {
                model.openOverview(.inbox, revision: revision, project: ticket["project_id"].text, task: ticket.id)
            }.desktopAction(.navigation)
        } else {
            Text("Import confirmed. Refresh diagnostics to find the task in this project.")
        }
    }
}

@MainActor
private struct RecoveryPanel: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let target: J
    private var task: J { model.task }
    private var records: [J] {
        let attempt = task["active_attempt"]
        return model.state["recovery"].items.filter {
            $0["state"] == "attention_required" && !attempt.id.isEmpty && $0["attempt_id"] == attempt["id"]
                && (target.isNull || target["recovery_id"] == $0["id"])
        }
    }

    private var targetMatches: Bool {
        target == model.target && target["kind"] == "recovery_record"
            && target["project_id"].text == model.projectID && task["project_id"] == target["project_id"]
            && target["task_id"].text == task.id && target["attempt_id"] == task["active_attempt"]["id"]
            && target["recovery_id"].recorded && records.count == 1
            && model.state["attention"].items.contains { $0["target"] == target }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Label(target.isNull ? "Recovery steps" : "Selected recovery record", systemImage: "lifepreserver").font(.title2.bold())
                    .accessibilityAddTraits(.isHeader)
                DesktopHelp("Recovery", "A restore hold applies to the whole workspace. A provider hold affects a session or role. Restart checks whether a specific session can continue. Reviewing these steps won’t resume work.")
                Spacer()
                Button("Refresh recovery") { model.refresh() }.desktopAction(.secondary).disabled(model.refreshing)
            }
            if !target.isNull && !targetMatches {
                Text("The recovery item changed or was resolved. Open a current item in All projects.")
                Button("All projects") { model.filterWorkspace("") }.desktopAction(.navigation)
            } else {
                if target.isNull {
                    RestoreHold(model: model)
                } else if model.workspaceIndex.restoreHeld {
                    Text("A restore hold also applies. Checking this record won’t release it or resume paused work.")
                }
                if task.isNull {
                    DiagnosticCard(title: "Task recovery", symbol: "list.bullet") {
                        Text("Choose a task to review its recovery steps. For service issues, open Workspace recovery.")
                    }
                } else {
                    Text(verbatim: "\(model.project["display_name"].text) · \(task["title"].text)").font(.headline)
                    HStack {
                        Button("Open Decisions") {
                            if target.isNull { model.navigate(.decisions) }
                            else { model.navigate(.decisions, target: target) }
                        }
                        Button("Open History") { model.navigate(.history) }
                    }.desktopAction(.navigation)
                    if records.isEmpty {
                        StudioBadge("No open recovery records for this run")
                    }
                    ForEach(records, id: \.id) { record in
                        RecoveryRecord(model: model, task: task, record: record, target: target)
                            .id([record.id, record["updated_at"].text, task["version"].metric, record["attempt_id"].text])
                    }
                    if target.isNull {
                        ReplanPanel(model: model, task: task)
                            .id([task.id, task["version"].metric, task["active_attempt"].id,
                                 task["active_attempt"]["content_revision"].text])
                    }
                }
                if target.isNull { ProviderFailures(model: model) }
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }
}

@MainActor
private struct RecoveryRecord: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let task: J
    let record: J
    let target: J
    @State private var evidence = ""
    private var attempt: J { task["active_attempt"] }
    private var detail: J { record["detail"] }
    private var kind: String { detail["kind"].text }
    private var session: J { model.state["active_sessions"].named(record["session_id"].text) }
    private var title: String {
        switch kind {
        case "workspace_reservation": return "Workspace setup stopped"
        case "graceful_stop_deadline": return "Agent did not stop in time"
        case "coordinator_failure": return "Automatic step failed"
        case "rework_materialization": return "Preparing the requested changes stopped"
        case "database_restore_claim", "database_restore_freeze": return "A restore interrupted this task"
        default: return detail["check_id"].recorded ? "Check recovery" : "Session recovery"
        }
    }
    private var current: Bool {
        guard model.task == task, model.projectID == task["project_id"].text,
              !task["archived"].flag, !["done", "cancelled"].contains(task["lifecycle"].text),
              record["id"].recorded, record["updated_at"].recorded,
              record["state"] == "attention_required", record["actionable"].asserted,
              !attempt.id.isEmpty, record["attempt_id"] == attempt["id"],
              record["task_id"].isNull || record["task_id"] == task["id"],
              record.fields["session_id"] == J.null || record["session_id"].recorded,
              model.state["recovery"].items.filter({ $0.id == record.id }) == [record],
              session.isNull || (session["task_id"] == task["id"] && session["attempt_id"] == attempt["id"])
        else { return false }
        if target.isNull { return model.target["kind"] != "recovery_record" }
        return model.target == target && target["recovery_id"] == record["id"]
            && target["task_id"] == task["id"] && target["attempt_id"] == attempt["id"]
            && target["project_id"] == task["project_id"]
            && model.state["attention"].items.contains { $0["target"] == target }
    }

    private func offered(_ kind: String, _ operation: String) -> J {
        model.state["continuation_actions"].items.first { action in
            let binding = action["binding"]
            return action["kind"].text == kind && action["operation"].text == operation
                && action["enabled"].flag && action["owner"] == "human"
                && action["since"] == record["updated_at"]
                && binding["recovery_id"] == record["id"] && binding["attempt_id"] == record["attempt_id"]
                && binding.fields["session_id"] == record.fields["session_id"]
                && (binding["detail"] == detail || self.kind == "graceful_stop_deadline")
        } ?? .null
    }

    var body: some View {
        DiagnosticCard(title: title, symbol: "exclamationmark.triangle") {
            VStack(alignment: .leading, spacing: 7) {
                if record["session_id"].recorded {
                    Text(verbatim: [session["provider"].text, session["role"].words, session["status"].words]
                        .filter { !$0.isEmpty }.joined(separator: " · "))
                }
                DiagnosticDetails(reviewDetail, detail["reason"].text, detail["observation"].text, detail["cause"].text,
                                  detail["operation"].words, detail["failure_key"].text, record["updated_at"].localTime)
                if !current {
                    unavailable
                } else {
                    switch kind {
                    case "workspace_reservation": workspace
                    case "graceful_stop_deadline": exactStop
                    case "coordinator_failure": failedStep
                    default: ownership
                    }
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }.accessibilityElement(children: .contain)
            .accessibilityLabel("\(title), record \(record.id)")
    }

    private var unavailable: some View {
        Text("This record has no matching action. Refresh recovery and check the task in Decisions.")
    }

    private var reviewDetail: String {
        """
        \(model.project["display_name"].text) · \(task["title"].text)
        Ticket \(task.id) · Version \(task["version"].metric) · Run \(attempt.id)
        Record \(record.id)
        """ + (record["session_id"].recorded ? "\nSession " + record["session_id"].text : "")
            + (detail["check_id"].recorded ? "\nCheck " + detail["check_id"].text : "")
    }

    private var annotation: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("What did you check?").font(.headline)
            Text("Leave out passwords, keys and private logs. The service also checks the record.").foregroundColor(studio.muted)
            TextEditor(text: $evidence).frame(height: 65).border(studio.border)
                .accessibilityLabel("Recovery evidence for \(record.id)")
                .protectEdits(model, name: "recovery note", when: !evidence.isEmpty)
            if evidence.utf8.count > 65536 { Text("Shorten your note to 64 KiB or less.") }
        }
    }

    private var invalidEvidence: Bool {
        evidence.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || evidence.utf8.count > 65536
    }

    private func retryBlock(_ binding: J) -> String? {
        if model.state.retiredExecution(for: task) { return "This older workflow can’t run again." }
        if !record["retry_prerequisite"].isNull || !binding["retry_prerequisite"].isNull {
            return "Review changed instruction files in Decisions. Keep approved edits and check the required approvals before retrying."
        }
        let settled = detail["effect_certainty"] == "none"
            || (detail["effect_certainty"] == "possible" && record["retry_blocked_by"] == J.array([]))
        if !settled || binding["retry_blocked_by"] != J.array([]) {
            return "Wait for the service to record the earlier outcome. Check History before retrying."
        }
        if !binding["retry_enabled"].flag || !binding["decisions"].items.contains("retry_failed_step") {
            return "The service has not offered a retry for this step."
        }
        return nil
    }

    @ViewBuilder private var failedStep: some View {
        let action = offered("recover_failed_step", "resolve_recovery")
        let block = retryBlock(action["binding"])
        if action.isNull || detail["task_id"] != task["id"] || !record["session_id"].isNull
            || !detail["operation"].recorded || !detail["failure_key"].recorded || !detail["cause"].recorded {
            unavailable
        } else {
            Text(verbatim: action["reason"].text)
            Text("To cancel the task, review its controls in Decisions.")
            if let block {
                Text(verbatim: block)
                DiagnosticDetails(record["retry_prerequisite"].text, record["retry_blocked_by"].items.map(\.text).joined(separator: "\n"))
            }
            annotation
            Button("Retry failed step…") {
                resolve("retry_failed_step", title: "Retry failed step", action: action,
                        effect: "Let the service evaluate this task again. Other holds stay in place. Eligible work may use provider quota.")
            }.desktopAction(.primary).disabled(invalidEvidence || block != nil || model.pending != nil)
        }
    }

    private var canReconcile: Bool {
        guard ["needs_recovery", "running"].contains(attempt["status"].text) else { return false }
        switch kind {
        case "database_restore_claim": return record["session_id"].isNull && detail["claim_id"].recorded
        case "database_restore_freeze": return record["session_id"].isNull && detail["freeze_id"].recorded
        case "rework_materialization":
            return record["session_id"].isNull && detail["rework_intent_id"] == record["id"]
                && detail["parent_attempt_id"].recorded && detail["parent_attempt_id"] == attempt["parent_attempt_id"]
        default:
            if record["session_id"].recorded {
                return session.isNull || ["recovery_required", "exited"].contains(session["status"].text)
            }
            let check = model.state["checks"].named(detail["check_id"].text)
            return detail["check_id"].recorded && (check.isNull || (check["attempt_id"] == attempt["id"] && check["status"] == "recovery_required"))
        }
    }

    @ViewBuilder private var ownership: some View {
        let action = offered("recover_ownership", "resolve_recovery")
        let retry = kind == "rework_materialization"
        let restore = kind == "database_restore_claim" || kind == "database_restore_freeze"
        if action.isNull || !canReconcile {
            unavailable
        } else {
            if retry {
                Text("Prepare the workspace again or cancel both the requested changes and the original task.")
            } else if restore {
                Text("Check the interrupted work. The restore hold still needs to be released offline.")
                DiagnosticDetails(detail["claim_id"].text, detail["freeze_id"].text)
            } else {
                Text(verbatim: action["reason"].text)
            }
            annotation
            VStack(alignment: .leading, spacing: 8) {
                let label = retry ? "Retry workspace preparation" : restore ? "Verify record" : "Check recovery and continue"
                Button(label + "…") {
                    resolve(retry ? "retry_materialization" : "confirm_quiescent", title: label, action: action,
                            effect: retry ? "Reserve another attempt to prepare the rework files." :
                                restore ? "Verify this record. The restore hold stays in place and paused tasks stay paused." :
                                "Verify the record. Eligible work can continue and use provider quota once all holds clear.")
                }.desktopAction(.primary)
                if !restore {
                    Divider()
                    Button("Verify and cancel task…", role: .destructive) {
                        resolve("cancel", title: "Verify and cancel task", action: action,
                                effect: "Cancel the task and any related rework after the service checks all affected processes.")
                    }.desktopAction(.destructive)
                }
            }.disabled(invalidEvidence || model.pending != nil)
        }
    }

    private func resolve(_ decision: String, title: String, action: J, effect: String) {
        guard current, !invalidEvidence, !action.isNull,
              decision == "retry_failed_step" ? retryBlock(action["binding"]) == nil : canReconcile,
              action == offered(action["kind"].text, "resolve_recovery") else { return model.changedSelection() }
        let command: J = ["kind": "resolve_recovery", "operation_id": .string(UUID().uuidString),
                          "task_id": task["id"], "attempt_id": attempt["id"], "recovery_id": record["id"],
                          "session_id": record["session_id"], "expected_version": task["version"],
                          "decision": .string(decision), "evidence": .string(evidence)]
        model.submit("/api/command", body: command, confirm: title,
                     detail: "\(effect)\n\n\(reviewDetail)\n\nYour evidence\n\(evidence)", onSuccess: { reply in
            let outcome: String
            switch reply["result"]["state"].text {
            case "failed_step_released": outcome = "Ready for another check. Other pauses still apply."
            case "recovery_cancelled": outcome = "The service cancelled the task."
            case "materialization_retry_reserved": outcome = "The service reserved a retry. Check the workspace for the outcome."
            case "recovery_identity_confirmed_more_pending": outcome = "Record verified. Other recovery items remain."
            default: outcome = "Record verified. Check Decisions for the next available action."
            }
            evidence = ""
            finish(outcome)
        })
    }

    private func finish(_ outcome: String) {
        model.showError(outcome)
        guard !target.isNull else { return }
        let identity = model.identity
        // Navigation is blocked until the shared model finishes delivering the receipt.
        Task { @MainActor in
            guard model.identity == identity, model.page == .diagnostics, model.target == target else { return }
            model.navigate(.decisions)
        }
    }

    @ViewBuilder private var workspace: some View {
        let action = offered("recover_workspace_reservation", "recover_workspace_reservation")
        if action.isNull || !detail["workspace_id"].recorded || !detail["worktree_path"].recorded
            || action["binding"]["workspace_id"] != detail["workspace_id"]
            || detail["task_id"] != task["id"] || detail["attempt_id"] != attempt["id"] {
            unavailable
        } else {
            Text(verbatim: action["reason"].text)
            Text(verbatim: detail["worktree_path"].text).textSelection(.enabled)
            VStack(alignment: .leading, spacing: 8) {
                Button("Check and retry workspace setup…") { reserve(action, cancel: false) }.desktopAction(.primary)
                Divider()
                Text("Cancelling ends the task. Existing files stay in place.")
                Button("Cancel task and workspace setup…", role: .destructive) { reserve(action, cancel: true) }
                    .desktopAction(.destructive)
            }.disabled(model.pending != nil)
        }
    }

    private func reserve(_ action: J, cancel: Bool) {
        guard current, !action.isNull, action == offered("recover_workspace_reservation", "recover_workspace_reservation"),
              let version = task["version"].number, version < Int64.max
        else { return model.changedSelection() }
        let command: J = ["kind": cancel ? "cancel_workspace_reservation" : "retry_workspace_reservation",
                          "operation_id": .string(UUID().uuidString), "task_id": task["id"], "attempt_id": attempt["id"],
                          "expected_version": task["version"], "workspace_id": detail["workspace_id"]]
        let effect = cancel ? "Cancel the task and its reservation. Any remaining files stay in place." :
            "Inspect this workspace and retry preparation. Eligible work can continue after recovery."
        model.submit("/api/command", body: command, confirm: cancel ? "Cancel task and workspace setup" : "Check and retry workspace setup",
                     detail: "\(effect)\n\n\(reviewDetail)\nWorkspace \(detail["workspace_id"].text)\n\(detail["worktree_path"].text)",
                     validate: { reply in
            let result = reply["result"], info = result["detail"]
            guard result["entity_id"] == detail["workspace_id"], info["attempt_id"] == attempt["id"] else { return false }
            let samePath = info["workspace_path"] == detail["worktree_path"]
            switch result["state"].text {
            case "workspace_reservation_cancelled":
                return cancel && samePath && info["task_id"] == task["id"] && info["worktree_deleted"] == false
            case "workspace_reservation_recovered":
                guard !cancel, samePath, info["fresh_provider_call"] == false,
                      result["version"].number == version || result["version"].number == version + 1 else { return false }
                return info["task_id"] == task["id"] || (info["task_id"].isNull && info["borrowed_checkout_unchanged"] == true)
            case "workspace_recovery_stale", "workspace_recovery_required":
                return info["task_id"] == task["id"] && info["reason"].recorded
                    && (result["version"].isNull || result["version"].number == version)
                    && (samePath || (info["workspace_path"].isNull && info["worktree_deleted"] == false))
            default: return false
            }
        }, onSuccess: { reply in
            switch reply["result"]["state"].text {
            case "workspace_recovery_stale": finish("The reservation changed. Review the latest workspace state.")
            case "workspace_recovery_required": model.showError("Workspace recovery is still required. Review the updated record.")
            default: finish(cancel ? "Reservation cancelled. Existing files were kept." : "Workspace reservation recovered.")
            }
        })
    }

    @ViewBuilder private var exactStop: some View {
        let retry = offered("retry_graceful_stop", "retry_graceful_stop")
        let force = offered("force_stop_exact_process", "force_stop_exact_process")
        if validStop(retry) || validStop(force) {
            Text("The agent didn’t stop in time. Forcing it to stop may lose unsaved work. The service will check whether it stopped.")
            Text("Process \(session["process_identity"]["pid"].metric) · \(session["role"].words)")
            HStack {
                if validStop(retry) {
                    Button("Ask it to stop again…") { stop(retry) }.desktopAction(.primary)
                }
                Spacer()
                if validStop(force) {
                    Button("Force stop this process…", role: .destructive) { stop(force) }.desktopAction(.destructive)
                }
            }.disabled(model.pending != nil)
        } else { unavailable }
    }

    private func validStop(_ action: J) -> Bool {
        let binding = action["binding"]
        return binding.agrees(with: session, on: "task_id", "attempt_id", "role_generation_id", "transcript_epoch", "interrupt_requested_at")
            && binding.agrees(with: detail, on: "role_generation_id", "transcript_epoch", "interrupt_requested_at")
            && binding["process_identity"].validProcess && binding["process_identity"] == session["process_identity"]
            && ["interrupt_requested", "recovery_required"].contains(session["status"].text)
    }

    private func stop(_ action: J) {
        let binding = action["binding"], operation = action["operation"].text
        guard current, validStop(action), offered(operation, operation) == action else { return model.changedSelection() }
        let force = operation == "force_stop_exact_process"
        let command: J = ["kind": .string(operation), "operation_id": .string(UUID().uuidString),
                          "task_id": task["id"], "expected_version": task["version"], "session_id": binding["session_id"],
                          "role_generation_id": binding["role_generation_id"], "transcript_epoch": binding["transcript_epoch"],
                          "process_identity": binding["process_identity"]]
        let effect = force ? "Force this exact process to stop. Unsaved work may be lost." : "Ask this process to stop again."
        let details = "\(reviewDetail)\nGeneration \(binding["role_generation_id"].text) · Epoch \(binding["transcript_epoch"].text)\nPID \(binding["process_identity"]["pid"].metric)"
        model.submit("/api/command", body: command, confirm: force ? "Force stop" : "Retry graceful stop",
                     detail: "\(effect)\n\n\(details)", validate: { reply in
            let result = reply["result"], info = result["detail"]
            let requested: J = force ? "force_stop_requested" : "graceful_stop_retried"
            return result["entity_kind"] == "session" && result["entity_id"] == binding["session_id"]
                && result["version"] == task["version"] && info["action"].text == operation && info["automatic"] == false
                && (result["state"] == "stop_recovery_required" ||
                    (result["state"] == requested && info["quiescence_required"] == true && info["replacement_or_resume"] == false))
        }, onSuccess: { reply in
            model.showError(reply["result"]["state"] == "stop_recovery_required"
                ? "Couldn’t confirm the stop. Refresh recovery before trying again."
                : "Stop requested. Refresh recovery to check for confirmed exit.")
        })
    }
}

@MainActor
private struct ProviderFailures: View {
    @ObservedObject var model: DesktopModel

    private var sessions: [J] {
        let affected = model.state["active_sessions"].items.filter { session in
            let selected = !model.task.isNull && session["task_id"].text == model.taskID
            let setup = !model.project.isNull && session["setup_operation_id"].recorded
                && model.state.matchesTripSetup(session["setup_operation_id"], for: model.project)
            return (selected || setup) && (!session["provider_failure_holds"].items.isEmpty
                || !session["failed_session_stop"].isNull || !session["failure_stop_pause"].isNull
                || (session["status"] == "running" && !session["native_turn"]["failure"].isNull))
        }
        return affected.filter { $0.id == model.sessionID } + affected.filter { $0.id != model.sessionID }
    }

    var body: some View {
        ForEach(sessions, id: \.id) { session in
            DiagnosticCard(title: "Provider issue", symbol: "cpu") {
                VStack(alignment: .leading, spacing: 7) {
                    Text(verbatim: "\(session["provider"].text) · \(session["role"].words) · \(session["launch"]["model"].text) · \(session["status"].words)").font(.headline)
                    if session.id == model.sessionID { StudioBadge("Selected session") }
                    DiagnosticDetails("Session \(session.id)", "Run \(session["attempt_id"].text)")
                    if session["setup_operation_id"].recorded {
                        Text("Agent checks · \(model.project["display_name"].text)")
                        Button("Project setup") { model.navigate(.projects) }.desktopAction(.navigation)
                    } else {
                        Button("Open session") {
                            guard sessions.contains(session) else { return model.changedSelection() }
                            model.navigate(.sessions)
                            guard model.page == .sessions else { return }
                            model.sessionID = session.id
                        }.desktopAction(.navigation)
                    }
                    failedStop(session)
                    ForEach(session["provider_failure_holds"].items, id: \.id) { hold in
                        holdNotice(hold, session: session)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.accessibilityElement(children: .contain)
                .accessibilityLabel("Provider recovery for session \(session.id)")
        }
    }

    @ViewBuilder private func failedStop(_ session: J) -> some View {
        let pause = session["failure_stop_pause"]
        let failure = session["native_turn"]["failure"]
        if !failure.isNull {
            Text("Provider failure · \(failure["kind"].words). Check the session output before continuing.")
            DiagnosticDetails(failure["provider_error"].text, failure["observed_at"].localTime)
        }
        if !pause.isNull {
            switch pause["state"].text {
            case "finished": Text("The task is paused. Review Decisions before continuing.")
            case "recovery_required": Text("The stop still needs a recovery check. Automatic progress stays paused.")
            default: Text("Waiting for the failed session to exit. Other agents may finish their current work.")
            }
        } else if !session["failed_session_stop"].isNull {
            Text("Stopping this session pauses the task. Other agents may finish their current work.")
            Button("Stop failed session and pause task…", role: .destructive) { stop(session) }
                .desktopAction(.destructive)
                .disabled(model.pending != nil || !canStop(session))
            if !canStop(session) {
                Text("The service can’t verify this session for stopping. Refresh recovery and check its current status.")
            }
        }
    }

    private func canStop(_ session: J) -> Bool {
        let stop = session["failed_session_stop"], source = stop["failure_source"]
        guard session["status"] == "running", session["setup_operation_id"].isNull,
              session["task_id"] == model.task["id"], session["attempt_id"] == model.task["active_attempt"]["id"],
              stop["expected_task_version"] == model.task["version"], stop["session_id"] == session["id"],
              stop.agrees(with: session, on: "task_id", "attempt_id", "role_generation_id", "transcript_epoch"),
              stop["process_identity"].validProcess, stop["process_identity"] == session["process_identity"]
        else { return false }
        switch source["source"].text {
        case "failure_hook":
            return source["failure_hook_event_id"].recorded
                && source["failure_hook_event_id"] == session["native_turn"]["failure"]["hook_event_id"]
                && stop["accepted_hook_event_id"] == session["native_turn"]["accepted_hook_event_id"]
        case "codex_history":
            return source["history_observation_id"].recorded && stop["accepted_hook_event_id"].recorded
        default: return false
        }
    }

    private func stop(_ session: J) {
        guard sessions.contains(session), canStop(session), let version = model.task["version"].number, version < Int64.max
        else { return model.changedSelection() }
        var command = session["failed_session_stop"]
        command["kind"] = "stop_failed_session"
        command["operation_id"] = .string(UUID().uuidString)
        let detail = """
        Stop only this failed session. Other agents may finish their current work. The ticket stays paused until you continue. Any provider hold remains.
        \(model.project["display_name"].text) · \(model.task["title"].text)
        Ticket \(session["task_id"].text) · Version \(version) · Run \(session["attempt_id"].text)
        \(session["role"].words) · Session \(session.id) · Generation \(session["role_generation_id"].text)
        Epoch \(session["transcript_epoch"].text) · PID \(session["process_identity"]["pid"].metric)
        """
        model.submit("/api/command", body: command, confirm: "Stop failed session and pause task", detail: detail,
                     validate: { reply in
            let result = reply["result"]
            return result["entity_kind"] == "session" && result["entity_id"] == session["id"]
                && result["version"].number == version + 1 && result["detail"]["control_id"].recorded
                && ["stop_requested", "stop_already_requested", "stop_recovery_required"].contains(result["state"].text)
        }, onSuccess: { reply in
            model.showError(reply["result"]["state"] == "stop_recovery_required"
                ? "Pause reserved. Stop delivery is unconfirmed. Refresh recovery to check the exit."
                : "Stop requested. The task stays paused. Refresh recovery to check the exit.")
        })
    }

    private func holdNotice(_ hold: J, session: J) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Divider()
            Text(verbatim: hold["cause"].text).font(.headline)
            Text(verbatim: hold["remedy"].text)
            if hold["expires_at"].recorded {
                Text("AgentPane will wait until \(hold["expires_at"].localTime). Your provider may reset at a different time.")
            }
            Text("Check the provider’s limit first. Lifting this app hold won’t reset your quota. Approved work may continue later and use credits.")
            DiagnosticDetails("Hold " + hold.id, hold["created_at"].localTime, hold["attribution"].words, hold["source"].words,
                              hold["failure_hook_event_id"].text, hold["history_observation_id"].text,
                              hold["role_generation_id"].text, hold["transcript_epoch"].text)
            Button("Lift AgentPane hold…") { release(hold, session: session) }
                .desktopAction(.primary)
                .disabled(model.pending != nil || !canRelease(hold, session: session))
                .accessibilityLabel("Lift AgentPane hold \(hold.id)")
            if !canRelease(hold, session: session) {
                Text("Refresh after the service confirms that this session and its process group have stopped.")
            }
        }
    }

    private func canRelease(_ hold: J, session: J) -> Bool {
        guard session["status"] == "exited", session["process_group_quiescent"].asserted,
              hold["id"].recorded, hold["session_id"] == session["id"], hold["task_version"].number != nil,
              hold.agrees(with: session, on: "task_id", "attempt_id", "role_generation_id", "transcript_epoch"),
              session["provider_failure_holds"].items.contains(hold) else { return false }
        if session["setup_operation_id"].recorded {
            return model.state.matchesTripSetup(session["setup_operation_id"], for: model.project)
        }
        let attempt = model.task["active_attempt"]
        return hold["task_id"] == model.task["id"] && hold["task_version"] == model.task["version"]
            && (hold["attempt_id"] == attempt["id"] || hold["attempt_id"] == attempt["parent_attempt_id"])
    }

    private func release(_ hold: J, session: J) {
        guard sessions.contains(session), canRelease(hold, session: session) else { return model.changedSelection() }
        let command: J = ["kind": "release_provider_failure_hold", "operation_id": .string(UUID().uuidString),
                          "task_id": hold["task_id"], "attempt_id": hold["attempt_id"], "session_id": hold["session_id"],
                          "hold_id": hold["id"], "expected_task_version": hold["task_version"]]
        let detail = """
        Remove this provider restriction. Approved work can continue later and use provider quota. This won’t restart the agent, send it anything or discard existing changes.
        \(model.project["display_name"].text) · \(session["provider"].text) · \(session["role"].words)
        Ticket \(hold["task_id"].text) · Version \(hold["task_version"].metric) · Run \(hold["attempt_id"].text)
        Session \(session.id) · Hold \(hold.id)
        """
        model.submit("/api/command", body: command, confirm: "Lift AgentPane hold", detail: detail, onSuccess: { reply in
            switch reply["result"]["state"].text {
            case "released": model.showError("Hold released. Check Decisions for available actions.")
            case "expired": model.showError("The cooldown had already ended. Nothing changed.")
            case "already_released": model.showError("The hold was already released. Nothing changed.")
            default: model.showError("This hold was superseded. Nothing changed.")
            }
        })
    }
}

@MainActor
private struct ReplanPanel: View {
    @ObservedObject var model: DesktopModel
    let task: J
    @State private var reason = ""
    private var attempt: J { task["active_attempt"] }
    private var review: J { task["reviews"].items.last ?? .null }
    private var session: J { model.state["active_sessions"].named(review["session_id"].text) }
    private var report: J { session["latest_invocation_report"] }
    private var snapshot: J {
        task["snapshots"].items.last {
            $0["attempt_id"] == attempt["id"] && $0["kind"] == "candidate"
                && $0["manifest_hash"] == review["candidate_hash"] && $0["complete"].asserted
        } ?? .null
    }
    private var missingChecks: Bool {
        attempt["phase"] == "checks" && attempt["status"] == "needs_input" && task["attention"] == "needs_input"
            && attempt["candidate_hash"].recorded && !model.state["trip_task_verification"].items.contains {
                $0["attempt_id"] == attempt["id"] && $0["required"].asserted
            }
    }
    private var terminal: Bool {
        attempt["phase"] == "needs_input" && attempt["candidate_hash"].isNull
            && ["code", "final"].contains(review["kind"].text)
            && (review["verdict"] == "needs_rework" || (review["kind"] == "code"
                && review["verdict"] == "request_changes" && attempt["final_repair_round"] == 1))
    }
    private var matches: Bool {
        guard review["id"].recorded, review["candidate_hash"].recorded, snapshot["id"].recorded,
              review["delivery_state"] == "finished" else { return false }
        if missingChecks {
            return review["kind"] == "code" && review["verdict"] == "approved"
                && review["candidate_hash"] == attempt["candidate_hash"]
        }
        return terminal && session["task_id"] == task["id"] && session["attempt_id"] == attempt["id"]
            && session.agrees(with: review, on: "role_generation_id")
            && report["consumed_at"].recorded && report["id"].recorded && report["outcome"] == review["verdict"]
    }

    private var held: Bool {
        let state = model.state
        let pendingControl = state["controls"].items.contains { control in
            guard control["attempt_id"] == attempt["id"] else { return false }
            switch control["kind"].text {
            case "transition_proposal": return false
            case "manager_stop", "manager_change":
                return !["finished", "cancelled", "superseded", "rejected"].contains(control["state"].text)
            default: return ["requested", "draining", "held", "recovery_required"].contains(control["state"].text)
            }
        }
        if pendingControl || state["switches"].items.contains(where: {
            $0["attempt_id"] == attempt["id"] && !["dispatched", "completed", "cancelled", "rejected", "superseded"].contains($0["state"].text)
        }) { return true }
        return state["recovery"].items.contains { $0["attempt_id"] == attempt["id"] && $0["state"] == "attention_required" }
            || state["restart_candidates"].items.contains {
                $0["attempt_id"] == attempt["id"] && !["resumed", "released_fresh_dispatch", "cancelled"].contains($0["state"].text)
            } || state["active_sessions"].items.contains {
                $0["attempt_id"] == attempt["id"] && (!$0["provider_failure_holds"].items.isEmpty ||
                    ($0["role"] == "implementer" && ["launch_reserved", "running", "stopping"].contains($0["generation_status"].text)))
            }
    }

    var body: some View {
        if !task["archived"].flag, !model.state.retiredExecution(for: task),
           task["workflow"].isNull || task["workflow"]["family"] == "trip",
           ["in_progress", "validation"].contains(task["lifecycle"].text), ["needs_input", "none"].contains(task["attention"].text),
           ["needs_input", "running", "held"].contains(attempt["status"].text), !attempt.id.isEmpty,
           attempt["accepted_snapshot_id"].isNull, !attempt["legacy_migration_required"].asserted, missingChecks || terminal {
            DiagnosticCard(title: "Request a new plan", symbol: "list.bullet") {
                VStack(alignment: .leading, spacing: 7) {
                    Text(missingChecks ? "The reviewed candidate has no required check. Configure a check in Projects if necessary." :
                            "The latest review ended this attempt without approval.")
                    Text(verbatim: review["feedback"].text).textSelection(.enabled)
                    Text("A new run starts from the reviewed changes once the previous agents stop. It needs a new plan, checks and approvals and may use provider quota.")
                    DiagnosticDetails("Review " + review.id, "Candidate " + review["candidate_hash"].text,
                                      "Snapshot " + snapshot.id, missingChecks ? "" : "Result " + report.id)
                    if !matches {
                        Text("The exact review evidence is unavailable. Refresh recovery and check History.")
                    } else if held {
                        Text("Resolve recovery, restart and provider holds. Wait for pending controls, role changes and implementation work to finish.")
                    } else {
                        let reviewedReport = report
                        Text("Why do you need a new plan?").font(.headline)
                        TextField("Reason for a new plan", text: $reason)
                            .protectEdits(model, name: "planning note", when: !reason.isEmpty)
                        if reason.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                            Text("Enter a reason before requesting a new plan.").font(.callout)
                        }
                        if reason.utf8.count > 4096 { Text("Shorten the reason to 4 KiB or less.") }
                        Button("Request a new plan…") { submit(review: review, snapshot: snapshot, report: reviewedReport) }
                            .desktopAction(.primary)
                            .disabled(reason.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                      || reason.utf8.count > 4096 || model.pending != nil)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    private func submit(review: J, snapshot: J, report: J) {
        let reason = self.reason.trimmingCharacters(in: .whitespacesAndNewlines)
        guard task == model.task, !model.state.retiredExecution(for: task), matches, !held,
              review == self.review, snapshot == self.snapshot, report == self.report,
              !reason.isEmpty, reason.utf8.count <= 4096, let version = task["version"].number, version < Int64.max
        else { return model.changedSelection() }
        let missing = missingChecks
        var command: J = ["kind": missing ? "replan_missing_checks" : "replan_after_terminal_review",
                          "operation_id": .string(UUID().uuidString), "expected_version": task["version"],
                          "task_id": task["id"], "attempt_id": attempt["id"], "candidate_hash": review["candidate_hash"],
                          "reason": .string(reason)]
        if !missing {
            command["review_request_id"] = review["id"]
            command["role_result_id"] = report["id"]
            command["snapshot_id"] = snapshot["id"]
        }
        let detail = """
        Request a new plan and stop the previous agents. The changes stay unaccepted. No approval carries over. Planning may use provider quota.
        \(model.project["display_name"].text) · \(task["title"].text) · Ticket \(task.id) · Version \(version)
        Run \(attempt.id) · Review \(review.id)
        Candidate \(review["candidate_hash"].text)
        Snapshot \(snapshot.id)\(missing ? "" : " · Result " + report.id)

        \(reason)
        """
        model.submit("/api/command", body: command, confirm: "Request a new plan", detail: detail, validate: { reply in
            let result = reply["result"], info = result["detail"]
            guard result["entity_kind"] == "attempt" else { return false }
            if result["state"] == "knowledge_hold" {
                return result["entity_id"] == attempt["id"] && result["version"] == task["version"] && info["state"] == "knowledge_hold"
            }
            let verdict = info["terminal_review"]
            guard result["state"] == "replan_created_pending_quiescence", result["version"].number == version + 1,
                  info["intent_id"].recorded, info["reason"].text == reason,
                  result["entity_id"] != attempt["id"], info["child_attempt_id"] == result["entity_id"],
                  info["parent_attempt_id"] == attempt["id"], info["candidate_hash"] == review["candidate_hash"],
                  info["source_snapshot_id"] == snapshot["id"], info["missing_required_checks"] == .bool(missing),
                  info["plan_approval_carried"] == false, info["accepted_authority_inherited"] == false else { return false }
            return verdict["review_request_id"] == review["id"] && verdict["review_kind"] == review["kind"]
                && verdict["verdict"] == review["verdict"] && verdict["role_result_id"].recorded
                && (missing || verdict["role_result_id"] == report["id"])
        }, onSuccess: { reply in
            if reply["result"]["state"] != "knowledge_hold" { self.reason = "" }
            model.showError(reply["result"]["state"] == "knowledge_hold"
                ? "The new run is paused. Review the selected project knowledge in Automation."
                : "Planning requested. Check Sessions to see when the previous agents stop.")
        })
    }
}
