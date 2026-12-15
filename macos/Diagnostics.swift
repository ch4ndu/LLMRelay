import AppKit
import Combine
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
                || ["llmrelay-repository-research-v1", "llmrelay-build-and-review-v1"].contains(source["definition_id"].text) {
                return true
            }
        }
        let schedule = self["recipe_schedules"].named(recipe["schedule_id"].text)
        return schedule["occurrences"].items.contains { $0["task_id"] == task["id"] && $0["authorization_id"].recorded }
    }
}

private extension DesktopModel {
    var diagnosticSelection: [String] {
        [identity?.instanceKey ?? "", identity?.incarnation ?? "", projectID, taskID, sessionID]
    }

    func changedSelection() { showError(DesktopError.stale.localizedDescription) }
}

private struct DiagnosticDetails: View {
    let lines: [String]

    init(_ lines: String...) { self.lines = lines.filter { !$0.isEmpty } }

    var body: some View {
        if !lines.isEmpty {
            DisclosureGroup("Technical details") {
                Text(verbatim: lines.joined(separator: "\n"))
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .font(.callout.monospaced()).textSelection(.enabled)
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
                Text(verbatim: error)
                Button("Try again") { refresh += 1 }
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

@MainActor
struct DiagnosticsView: View {
    @ObservedObject var model: DesktopModel
    private enum Section: String, CaseIterable {
        case service = "Service", agents = "Agent checks", recovery = "Recovery"
        case restart = "Restart", legacy = "Import"
    }

    @State private var section = Section.service
    @State private var refresh = 0

    var body: some View {
        VStack(spacing: 12) {
            if model.state.isNull {
                Text("Refresh the workspace to read diagnostics.")
            } else if model.target["kind"] == "recovery_record" {
                ScrollView {
                    RecoveryPanel(model: model, target: model.target)
                        .id(model.target["recovery_id"].text)
                }
            } else {
                HStack {
                    Picker("Diagnostics section", selection: $section) {
                        ForEach(Section.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                    }.pickerStyle(.segmented).labelsHidden()
                    Button("Refresh diagnostics") {
                        refresh += 1
                        model.refresh()
                    }.disabled(model.refreshing)
                }
                ScrollView {
                    VStack(alignment: .leading, spacing: 14) {
                        switch section {
                        case .service:
                            ServiceDiagnostics(model: model, refresh: refresh) { section = .recovery }
                        case .agents:
                            AgentDiagnostics(model: model, refresh: refresh)
                        case .recovery:
                            RecoveryPanel(model: model, target: .null)
                        case .restart:
                            RestartPanel(model: model, refresh: refresh)
                        case .legacy:
                            LegacyImport(model: model)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .id(model.diagnosticSelection)
                }.id(section)
            }
        }
        .padding(16)
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            refresh += 1
        }
        .onChange(of: model.target) { target in
            if target["kind"] == "diagnostics" { section = .service }
        }
    }
}

@MainActor
private struct ServiceDiagnostics: View {
    @ObservedObject var model: DesktopModel
    let refresh: Int
    let recover: () -> Void
    @State private var search = ""

    private var notices: [J] {
        model.state["attention"].items.filter { item in
            item["target"]["kind"] == "project_setup" || item["target"]["kind"] == "diagnostics"
                || ["coordinator_deferred:", "native_turn_failure:", "codex_capacity:",
                    "provider_failure_hold:", "recovery_record:"].contains(where: { item.id.hasPrefix($0) })
        }
    }

    var body: some View {
        Text("Local service").font(.title2.bold())
        RestoreHold(model: model)
        if notices.isEmpty {
            Text("No current setup, provider or recovery notices.").foregroundColor(.secondary)
        }
        ForEach(notices, id: \.id) { item in
            let target = item["target"]
            GroupBox {
                VStack(alignment: .leading, spacing: 6) {
                    Text(verbatim: item["title"].text).font(.headline)
                    if item["task_title"].recorded { Text(verbatim: item["task_title"].text) }
                    Text(verbatim: item["reason"].text)
                    DiagnosticDetails(item["details"].text)
                    switch target["kind"].text {
                    case "project_setup":
                        Button("Open project setup") { model.navigate(.projects, target: target) }
                    case "session":
                        HStack {
                            Button("Open session") { model.navigate(.sessions, target: target) }
                            Button("Review task recovery") {
                                let session = model.state["active_sessions"].named(target["session_id"].text)
                                guard model.state["attention"].items.contains(item),
                                      session.agrees(with: target, on: "role_generation_id", "task_id", "attempt_id"),
                                      model.state["tasks"].named(target["task_id"].text)["active_attempt"]["id"] == target["attempt_id"]
                                else { return model.changedSelection() }
                                model.taskID = target["task_id"].text
                                recover()
                            }
                        }
                    case "task": Button("Open ticket") { model.navigate(.tickets, target: target) }
                    case "recovery_record": Button("Open recovery record") { model.navigate(.decisions, target: target) }
                    default: EmptyView()
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        ResourceSummary(resources: model.state["resources"])
        Text("Recent service events").font(.headline)
        TextField("Search events by component, outcome or code", text: $search)
        DiagnosticRead(model: model, path: "/api/diagnostics") { reply in
            let events = reply["events"].items.filter { event in
                search.isEmpty || ["event_code", "component", "outcome", "severity", "operation_id"].contains {
                    event[$0].text.localizedCaseInsensitiveContains(search)
                }
            }
            if events.isEmpty {
                Text(search.isEmpty ? "No service events recorded." : "No matching events.")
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
                Text("A workflow step failed. The service will retry it.").font(.headline)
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
    let resources: J

    var body: some View {
        let capacity = resources["capacity"]
        let processes = resources["processes"].items
        GroupBox("Resources") {
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: resources["observed_at"].recorded ? resources["observed_at"].localTime : "Sample time unavailable")
                    .foregroundColor(.secondary)
                Text("Sessions \(resources["active_sessions"].metric) · Checks \(resources["running_checks"].metric) · Queued guidance \(resources["queued_guidance"].metric) · Active controls \(resources["active_controls"].metric)")
                Text("Occupied \(capacity["occupied_global"].metric) of \(capacity["global_processes"].metric) · Reservations \(capacity["issued_reservations"].metric)")
                ForEach(["codex", "claude", "agy"], id: \.self) { provider in
                    let occupied = capacity["occupied_by_provider"][provider].metric
                    let managers = capacity["occupied_managers_by_provider"][provider].metric
                    Text("\(provider == "agy" ? "AGY" : provider.capitalized) · Invocations \(occupied)/\(capacity["active_invocations_per_provider"].metric) · Managers \(managers)/\(capacity["managers_per_provider"].metric)")
                }
                Text(verbatim: capacity["policy"].text).foregroundColor(.secondary)
                if processes.isEmpty {
                    Text("No process samples available.")
                } else {
                    DisclosureGroup("Processes (\(processes.count))") {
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
}

@MainActor
private struct RestoreHold: View {
    @ObservedObject var model: DesktopModel

    var body: some View {
        if let hold = model.state.restoreHold {
            let prerequisites = hold["prerequisites"].items
            GroupBox("Work is on hold after a database restore") {
                VStack(alignment: .leading, spacing: 6) {
                    Text("Resolve each affected record first. Only the offline database tools can release the instance hold. Releasing it leaves paused work paused.")
                    ForEach(prerequisites.indices, id: \.self) { index in
                        let item = prerequisites[index]
                        let task = model.state["tasks"].named(item["evidence"]["task_id"].text)
                        let revision = model.state["revision"].text
                        Text(verbatim: [task["title"].text, item["state"].words,
                                        item["message"].recorded ? item["message"].text : item["code"].words]
                            .filter { !$0.isEmpty }.joined(separator: " · "))
                        if !task.isNull && item["state"] != "satisfied" && model.target["kind"] != "recovery_record" {
                            Button("Review task controls") {
                                model.openOverview(.decisions, revision: revision, project: task["project_id"].text, task: task.id)
                            }.accessibilityLabel("Review restore hold for \(task["title"].text)")
                        }
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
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
        Text("Agent verification").font(.title2.bold())
        Text("Runtime checks inspect local installations. Use Projects to verify a profile or recover setup. A setup receipt alone cannot authorize task work.")
        if loaded != stamp {
            ProgressView("Checking runtime evidence…")
        } else if !error.isEmpty {
            Text(verbatim: error)
        }
        ForEach(setups.indices, id: \.self) { index in
            setupFailures(setups[index])
        }
        providerChecks
        if rows.isEmpty { Text("No selected setup profiles.") }
        ForEach(rows.indices, id: \.self) { index in
            let row = rows[index]
            let verified = current[index]
            GroupBox {
                VStack(alignment: .leading, spacing: 5) {
                    Text(verbatim: "\(row.project["display_name"].text) · \(row.role.words.capitalized)").font(.headline)
                    Text(verbatim: [row.profile["provider"].text, row.profile["model"].text, row.profile["effort"].text].joined(separator: " · "))
                    Text(verified.isNull ? "Current runtime verification unavailable" : "Runtime verified")
                    if row.setupProven { Text("Setup proof recorded") }
                    compatibility(row.selection["compatibility"])
                    if !verified.isNull {
                        DiagnosticDetails(verified["version"].text, verified["checked_at"].localTime, verified["config_hash"].text)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        DisclosureGroup("Historical evidence (\(previous.count))") {
            ForEach(previous.indices, id: \.self) { index in
                let item = previous[index]
                VStack(alignment: .leading, spacing: 4) {
                    Text(verbatim: "\(item["provider"].text) · \(item["role"].words) · \(item["mode"].words) · \(item["status"].words)")
                    Text(verbatim: item["checked_at"].localTime).foregroundColor(.secondary)
                    compatibility(item["compatibility"])
                    DiagnosticDetails(item["version"].text, item["config_hash"].text,
                                      item["gaps"].items.map(\.words).joined(separator: "\n"))
                    Divider()
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        Button("Open Projects") { model.navigate(.projects) }
            .task(id: stamp) { await readBindings(stamp) }
    }

    @ViewBuilder private var providerChecks: some View {
        let checks = model.state["provider_validation"]["batches"].items.flatMap { $0["checks"].items }
        let failures = checks.filter { $0["state"] == "failed" || $0["state"] == "delivery_unknown" }
        if !failures.isEmpty {
            DisclosureGroup("Failed or unconfirmed provider checks (\(failures.count))") {
                ForEach(failures, id: \.id) { check in
                    VStack(alignment: .leading, spacing: 4) {
                        Text(verbatim: "\(check["provider"].text) · \(check["model"].text) · \(check["effort"].text) · \(check["state"].words)")
                        Text(verbatim: check["updated_at"].localTime).foregroundColor(.secondary)
                        DiagnosticDetails(check["reason"].text, check.id)
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
                Button("Review checks in Providers") { model.navigate(.providers) }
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
            self.error = "Runtime verification unavailable. " + (error as? DesktopError ?? .stale).localizedDescription
        }
        loaded = origin
    }

    @ViewBuilder private func compatibility(_ value: J) -> some View {
        if value["message"].recorded {
            Text(verbatim: value["message"].text)
            DiagnosticDetails(value["status"].words, value["observed_version"].text, value["action"].words,
                              value["pack_id"].text, value["contract_id"].text,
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
            Text(verbatim: "\(project["display_name"].text) · Setup or verification problems recorded").font(.headline)
            DiagnosticDetails(setup["setup_operation_id"].text, failures.filter(\.recorded).map(\.text).joined(separator: "\n"))
            Button("Review setup in Projects") {
                model.openOverview(.projects, revision: model.state["revision"].text, project: project.id)
            }
        }
    }
}

private struct RestartRow: Identifiable {
    let candidate: J
    let task: J
    let session: J
    let action: J
    var id: String { candidate["session_id"].text }
    var current: Bool { !action.isNull }
    var resumable: Bool { action["kind"] == "exact_resume" && action["operation"] == "restart_resume" }
    var selectionKey: J {
        ["binding": action["binding"], "transcript_epoch": session["transcript_epoch"],
         "resume_count": session["resume_count"], "updated_at": candidate["updated_at"]]
    }
    var label: String {
        let title = task["title"].recorded ? task["title"].text : candidate["task_id"].text
        return [title, session["role"].words, session["provider"].text, session["launch"]["executable_version"].text].filter { !$0.isEmpty }.joined(separator: " · ")
    }

    init(_ candidate: J, state: J) {
        self.candidate = candidate
        let task = state["tasks"].named(candidate["task_id"].text)
        let session = state["active_sessions"].named(candidate["session_id"].text)
        self.task = task
        self.session = session
        let attempt = task["active_attempt"]
        let project = state["projects"].named(task["project_id"].text)
        guard !task.isNull, !project.isNull, !task["archived"].flag, !["done", "cancelled"].contains(task["lifecycle"].text),
              !["resumed", "released_fresh_dispatch", "cancelled"].contains(candidate["state"].text),
              attempt["id"].recorded, attempt["id"] == candidate["attempt_id"],
              session.agrees(with: candidate, on: "task_id", "attempt_id")
        else { action = .null; return }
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

@MainActor
private struct RestartPanel: View {
    @ObservedObject var model: DesktopModel
    let refresh: Int
    @State private var previewStamp: [String]?
    @State private var previewNumber = 0
    @State private var selection: [String: J] = [:]
    @State private var receipt: J = .null
    @State private var filter = ""
    private var revision: String { model.state["revision"].text }
    private var stamp: [String] { [revision, String(refresh)] }
    private var rows: [RestartRow] { model.state["restart_candidates"].items.map { RestartRow($0, state: model.state) } }

    var body: some View {
        Text("Restart and recovery").font(.title2.bold())
        RestoreHold(model: model)
        autoResume
        HStack {
            Button("Preview restart") {
                previewStamp = stamp
                previewNumber += 1
            }
            Text("Preview does not stop or resume any work.").foregroundColor(.secondary)
        }
        if let previewStamp {
            if previewStamp == stamp {
                DiagnosticRead(model: model, path: "/api/restart-preview") { reply in
                    preview(reply)
                }.id(previewNumber)
            } else {
                Text("The workspace changed. Preview restart again to see current conditions.")
            }
        }
        if !receipt.isNull { outcomes }
        restartList
    }

    @ViewBuilder private var restartList: some View {
        let all = rows
        let visible = all.filter { filter.isEmpty || $0.label.localizedCaseInsensitiveContains(filter) || $0.id.contains(filter) }
        let active = visible.filter(\.current)
        let earlier = visible.filter { !$0.current }
        let eligible = active.filter(\.resumable)
        let chosen = all.filter { selection[$0.id] != nil }
        let stale = chosen.count != selection.count || chosen.contains { !$0.resumable || selection[$0.id] != $0.selectionKey }
        Text("Waiting after restart · All projects").font(.headline)
        TextField("Filter by task, role or session", text: $filter)
        Text("Each session keeps its original CLI identity. After an upgrade, check compatibility in Providers and review blocked sessions in Decisions.")
        Text("Choose sessions to resume. One selection requests an immediate check. Multiple selections queue up to four for separate checks. The service lists any it omits.")
        HStack {
            Button("Select eligible matches") {
                selection = [:]
                for row in eligible { selection[row.id] = row.selectionKey }
            }.disabled(eligible.isEmpty || eligible.count > 200)
            Button("Clear selection") { selection = [:] }.disabled(selection.isEmpty)
            Button("Resume selected (\(selection.count))…") { resume(chosen) }
                .disabled(stale || chosen.isEmpty || chosen.count > 200 || model.pending != nil)
        }
        if stale { Text("The selected sessions changed. Clear the selection and review the current list.") }
        if eligible.count > 200 { Text("Filter this list or select up to 200 sessions.") }
        if active.isEmpty { Text("No matching sessions have a restart action.") }
        ForEach(active) { row in restartRow(row) }
        DisclosureGroup("Other restart records (\(earlier.count))") {
            ForEach(earlier) { row in restartRow(row) }
        }
    }

    @ViewBuilder private var autoResume: some View {
        let settings = model.state["instance_settings"]
        if case .bool(let enabled) = settings["auto_resume_eligible"],
           let version = settings["version"].number, version >= 0, version < Int64.max {
            let title = enabled ? "Turn off automatic resume" : "Turn on automatic resume"
            let effect = enabled
                ? "Stop automatic resume after restart. This does not cancel an existing batch or stop a running agent."
                : "Allow this instance to resume eligible sessions across all projects after a restart. The service rechecks each session and may start provider work without another prompt."
            HStack {
                Text(enabled ? "Automatic resume is on for this instance." : "Automatic resume is off for this instance.")
                Button(title + "…") {
                    guard model.state["instance_settings"] == settings else { return model.changedSelection() }
                    let command: J = ["kind": "set_auto_resume", "operation_id": .string(UUID().uuidString),
                                      "expected_version": .int(version), "enabled": .bool(!enabled)]
                    model.submit("/api/command", body: command, confirm: title,
                                 detail: "\(effect)\n\nInstance settings version \(version)", validate: { reply in
                        let result = reply["result"]
                        let expected: J = enabled ? "auto_resume_disabled" : "auto_resume_enabled"
                        return result["entity_kind"] == "instance_settings" && result["entity_id"] == "local"
                            && result["state"] == expected && result["version"].number == version + 1
                    }, onSuccess: { _ in
                        model.showError(enabled ? "Automatic resume is now off." : "Automatic resume is now on.")
                    })
                }.disabled(model.pending != nil)
            }
        } else {
            Text("Automatic resume settings are unavailable. Refresh diagnostics.")
        }
    }

    private func preview(_ reply: J) -> some View {
        let snapshot = reply["snapshot"]
        let sessions = reply["sessions"].items
        return GroupBox("Restart preview") {
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: snapshot["notice"].text)
                Text("Observed \(snapshot["captured_at"].localTime) · Process inventory \(snapshot["process_inventory"].words) · Boot identity \(snapshot["boot_identity"].words)")
                if snapshot["draining"].flag || snapshot["dispatch_enabled"] == false {
                    Text("The service is not accepting new work.")
                }
                if sessions.isEmpty { Text("No recorded sessions.") }
                ForEach(sessions.indices, id: \.self) { index in
                    let entry = sessions[index]
                    let decision = entry["decision"]
                    let subject = decision["subject"]
                    let task = model.state["tasks"].named(subject["task_id"].text)
                    let session = model.state["active_sessions"].named(subject["session_id"].text)
                    Divider()
                    Text(verbatim: [task["title"].text, session["role"].words, entry["classification"].words]
                        .filter { !$0.isEmpty }.joined(separator: " · ")).font(.headline)
                    Text(verbatim: subject["session_id"].text).font(.caption.monospaced()).textSelection(.enabled)
                    Text(entry["can_resume_now"].flag ? "Eligible for another check now." :
                            entry["could_resume_after_confirmed_shutdown"].flag
                            ? "May resume after confirmed shutdown." : "Cannot resume now.")
                    Text(verbatim: decision["primary_blocker"]["message"].text)
                    DiagnosticDetails(subject["attempt_id"].text, decision["reason_code"].words)
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func restartRow(_ row: RestartRow) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack {
                if row.resumable {
                    Toggle(row.label, isOn: Binding(get: { selection[row.id] != nil }, set: { check in
                        selection[row.id] = check ? row.selectionKey : nil
                    })).toggleStyle(.checkbox).accessibilityLabel("Resume \(row.label), session \(row.id)")
                } else { Text(verbatim: row.label).font(.headline) }
                Spacer()
                if row.task["active_attempt"]["id"].recorded && row.task["active_attempt"]["id"] == row.candidate["attempt_id"] {
                    Button("Open Decisions") { openDecisions(row) }
                        .accessibilityLabel("Open Decisions for \(row.label)")
                }
            }
            Text(verbatim: row.id).font(.caption.monospaced()).textSelection(.enabled)
            Text(verbatim: row.current ? row.action["reason"].text : "No current restart action for this session.")
            if row.candidate["state"] == "skipped" {
                Text("Skipped sessions cannot resume. If this record still blocks work, review the stale candidate procedure in Operations.")
            }
            DiagnosticDetails(row.candidate["state"].words, row.candidate["reason"].text, row.candidate["updated_at"].localTime,
                              row.candidate["attempt_id"].text, row.session["role_generation_id"].text, row.session["transcript_epoch"].text)
            Divider()
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private func openDecisions(_ row: RestartRow) {
        guard model.state["tasks"].named(row.task.id) == row.task,
              model.state["restart_candidates"].items.contains(row.candidate),
              RestartRow(row.candidate, state: model.state).action == row.action else { return model.changedSelection() }
        let recoveryID = row.action["binding"]["recovery_id"]
        if recoveryID.recorded {
            guard let target = model.state["attention"].items.map({ $0["target"] }).first(where: {
                $0["kind"] == "recovery_record" && $0["recovery_id"] == recoveryID
                    && $0.agrees(with: row.candidate, on: "task_id", "attempt_id")
            }) else { return model.changedSelection() }
            model.navigate(.decisions, target: target)
        } else {
            model.openOverview(.decisions, revision: revision, project: row.task["project_id"].text, task: row.task.id)
        }
    }

    private func resume(_ chosen: [RestartRow]) {
        let ids = chosen.map(\.id)
        guard (1...200).contains(ids.count), Set(ids) == Set(selection.keys), Set(ids).count == ids.count,
              chosen.allSatisfy({ row in
                  let current = RestartRow(row.candidate, state: model.state)
                  return model.state["restart_candidates"].items.contains(row.candidate)
                      && current.resumable && current.session == row.session && selection[row.id] == current.selectionKey
              }) else { return model.changedSelection() }
        let body: J = ["kind": "restart_resume", "operation_id": .string(UUID().uuidString),
                       "session_ids": .array(ids.map(J.string))]
        let targets = chosen.map {
            "\($0.label)\nTask \($0.task.id) · Attempt \($0.candidate["attempt_id"].text)\nSession \($0.id) · Epoch \($0.session["transcript_epoch"].text)"
        }
        let effect = ids.count == 1 ? "Request exact resume now." : "Queue up to four selected sessions for exact resume."
        model.submit("/api/operation", body: body, confirm: "Resume selected sessions",
                     detail: effect + " Eligible agents can start provider work.\n\n" + targets.joined(separator: "\n\n"),
                     validate: { reply in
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
            receipt = reply["result"]
            selection = [:]
            previewStamp = nil
        })
    }

    private var outcomes: some View {
        let results = receipt["outcomes"].items
        return GroupBox("Last restart request") {
            VStack(alignment: .leading, spacing: 5) {
                Text("Queued \(receipt["queued_ids"].items.count) · Omitted \(receipt["omitted_count"].metric). Queued sessions still need admission.")
                ForEach(results.indices, id: \.self) { index in
                    let outcome = results[index]
                    Text(verbatim: "\(outcome["session_id"].text) · \(outcome["state"].words)").font(.headline)
                    if outcome["delivery"] == "uncertain_or_delivered" {
                        Text("Delivery is uncertain. Refresh and inspect the session before taking further action.")
                    }
                    Text(verbatim: outcome["reason"].text)
                    if outcome["next_due_at"].recorded { Text("Next check \(outcome["next_due_at"].localTime)") }
                }
                DiagnosticDetails(receipt["operation_id"].text)
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

@MainActor
private struct LegacyImport: View {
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
    private var project: J { model.project }
    private var version: J { project["version"] }

    var body: some View {
        Text("Import a legacy task").font(.title2.bold())
        if project.isNull {
            Text("Select a destination project above.")
        } else {
            Text(verbatim: "\(project["display_name"].text) · \(project["repository_path"].text)").textSelection(.enabled)
            Text("Preview a supported task Markdown file up to 2 MiB. Import keeps the original fields, runs and bug history. It does not register a repository or start a workflow.")
            HStack {
                TextField("Absolute path to the task Markdown file", text: Binding(get: { path }, set: { value in
                    invalidate()
                    path = value
                }))
                    .onSubmit { requestPreview() }
                Button("Preview import") { requestPreview() }
                    .disabled(!path.hasPrefix("/") || reading)
            }.onDisappear { invalidate() }
            if reading { ProgressView("Reading the selected source…") }
            if !error.isEmpty { Text(verbatim: error) }
            if let preview {
                if matches(preview) {
                    summary(preview)
                } else {
                    Text("The source or destination project changed. Preview the import again.")
                }
            }
        }
    }

    private func invalidate() {
        sequence += 1
        preview = nil
        error = ""
        reading = false
    }

    private func requestPreview() {
        guard path.hasPrefix("/"), !project.isNull, version.number != nil, !reading else { return }
        invalidate()
        reading = true
        let submitted = path, destination = project, origin = sequence, identity = model.identity
        Task {
            defer { if sequence == origin { reading = false } }
            guard sequence == origin, model.page == .diagnostics, model.identity == identity else { return }
            do {
                let request: J = ["kind": "legacy_preview", "source": .string(submitted)]
                let response = try await model.read("/api/operation", body: request)
                let result = try await Self.verifiedPreview(response["result"])
                let item = Preview(input: submitted, destination: destination, result: result)
                guard sequence == origin, model.identity == identity, model.page == .diagnostics, matches(item)
                else { throw DesktopError.stale }
                preview = item
            } catch {
                guard sequence == origin else { return }
                self.error = "Check the file path and task format, then preview again. " + (error as? DesktopError ?? .stale).localizedDescription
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
    }

    private func summary(_ item: Preview) -> some View {
        let result = item.result, destination = item.destination
        let fields = result["frontmatter"]
        return GroupBox("Import preview") {
            VStack(alignment: .leading, spacing: 8) {
                Text(verbatim: fields["title"].text).font(.headline)
                Text(verbatim: "Resolved source · " + result["source"].text).textSelection(.enabled)
                Text("Task \(fields.id) · \(fields["priority"].words) priority · \(fields["status"].words) · \(result["validation_runs"].items.count) runs · \(result["validation_bugs"].items.count) bugs")
                Text(fields["status"] == "verified" ? "Imports as completed." : "Imports to the backlog.")
                if fields["attention"] == "waiting_for_input" || ["in_progress", "implemented"].contains(fields["status"].text) {
                    Text("The imported task will need your input.")
                }
                DisclosureGroup("Context and acceptance criteria") {
                    Text(verbatim: result["sections"]["Context"].text + "\n\n" + result["sections"]["Acceptance Criteria"].text)
                        .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
                }
                DiagnosticDetails("Source SHA-256 " + result["source_hash"].text)
                Button("Import unchanged source…") {
                    guard matches(item), preview?.result == result
                    else { return model.changedSelection() }
                    let body: J = ["kind": "legacy_import", "operation_id": .string(UUID().uuidString),
                                   "project_id": destination["id"], "expected_project_version": destination["version"],
                                   "source": result["source"], "expected_source_hash": result["source_hash"]]
                    let detail = """
                    Import \(fields["title"].text) (\(fields.id)) into \(destination["display_name"].text).
                    Project \(destination.id) · Version \(destination["version"].metric)
                    Source \(result["source"].text)
                    SHA-256 \(result["source_hash"].text)
                    """
                    model.submit("/api/operation", body: body, confirm: "Import unchanged source", detail: detail,
                                 validate: { reply in
                        reply["result"]["task_id"] == fields["id"] && reply["result"]["source"] == result["source"]
                    }, onSuccess: { _ in
                        invalidate()
                        model.showError("Import confirmed for \(fields.id). Open Tickets to review it.")
                    })
                }.disabled(model.pending != nil)
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

@MainActor
private struct RecoveryPanel: View {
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
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(target.isNull ? "Task recovery" : "Selected recovery record").font(.title2.bold())
                Spacer()
                Button("Refresh recovery") { model.refresh() }
            }
            if !target.isNull && !targetMatches {
                Text("The recovery item changed or was resolved. Open a current item from the overview.")
            } else {
                RestoreHold(model: model)
                if task.isNull {
                    Text("Select a task above to review its records and holds.")
                } else {
                    Text(verbatim: task["title"].text).font(.headline)
                    HStack {
                        Button("Open Decisions") {
                            if target.isNull { model.navigate(.decisions) }
                            else { model.navigate(.decisions, target: target) }
                        }
                        Button("Open History") { model.navigate(.history) }
                    }
                    if records.isEmpty { Text("No open recovery records for this attempt.") }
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
        case "workspace_reservation": return "Workspace reservation interrupted"
        case "graceful_stop_deadline": return "Agent did not stop in time"
        case "coordinator_failure": return "Automatic step failed"
        case "rework_materialization": return "Rework preparation interrupted"
        case "database_restore_claim", "database_restore_freeze": return "Database restore interrupted this task"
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
        GroupBox(title) {
            VStack(alignment: .leading, spacing: 7) {
                Text(verbatim: "Record \(record.id) · Attempt \(attempt.id) · Task version \(task["version"].metric)")
                    .font(.caption.monospaced()).textSelection(.enabled)
                if record["session_id"].recorded {
                    Text(verbatim: "\(session["role"].words) · Session \(record["session_id"].text)")
                }
                if detail["check_id"].recorded { Text(verbatim: "Check " + detail["check_id"].text) }
                DiagnosticDetails(detail["reason"].text, detail["observation"].text, detail["cause"].text,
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
        Text("This record has no matching recovery action. Refresh recovery and check the current task controls.")
    }

    private var reviewDetail: String {
        """
        \(task["title"].text) · Task \(task.id) · Version \(task["version"].metric)
        Attempt \(attempt.id)
        Record \(record.id)
        """ + (record["session_id"].recorded ? "\nSession " + record["session_id"].text : "")
            + (detail["check_id"].recorded ? "\nCheck " + detail["check_id"].text : "")
    }

    private var annotation: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("Describe what you checked. Leave out credentials and private logs. The service verifies the recorded state independently.")
            TextEditor(text: $evidence).frame(height: 65).border(Color.secondary.opacity(0.4))
                .accessibilityLabel("Recovery evidence for \(record.id)")
            if evidence.utf8.count > 65536 { Text("Shorten your note to 64 KiB or less.") }
        }
    }

    private var invalidEvidence: Bool {
        evidence.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || evidence.utf8.count > 65536
    }

    private func retryBlock(_ binding: J) -> String? {
        if model.state.retiredExecution(for: task) { return "This retired workflow cannot run again." }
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
                        effect: "Let the service evaluate this task again. Independent holds remain in effect.")
            }.disabled(invalidEvidence || block != nil || model.pending != nil)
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
                Text("Retry preparation of the new workspace or cancel the rework and its parent.")
            } else if restore {
                Text("Check the interrupted reservation. The instance hold still requires offline release.")
                DiagnosticDetails(detail["claim_id"].text, detail["freeze_id"].text)
            } else {
                Text(verbatim: action["reason"].text)
            }
            annotation
            HStack {
                let label = retry ? "Retry materialization" : "Check recovery and continue"
                Button(label + "…") {
                    resolve(retry ? "retry_materialization" : "confirm_quiescent", title: label, action: action,
                            effect: retry ? "Reserve another attempt to prepare the rework files." :
                                "Verify the recorded state. Eligible work can continue once all holds clear.")
                }
                if !restore {
                    Button("Verify and cancel…", role: .destructive) {
                        resolve("cancel", title: "Verify and cancel task", action: action,
                                effect: "Cancel the task and any related rework after the service checks all affected processes.")
                    }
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
            case "failed_step_released": outcome = "Step released for evaluation. Other holds remain in effect."
            case "recovery_cancelled": outcome = "The service cancelled the task."
            case "materialization_retry_reserved": outcome = "The service reserved a retry. Check the workspace for the outcome."
            case "recovery_identity_confirmed_more_pending": outcome = "Record verified. Other recovery items remain."
            default: outcome = "Record verified. Check task controls for the next available action."
            }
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
            HStack {
                Button("Inspect and retry reservation…") { reserve(action, cancel: false) }
                Button("Verify and cancel reservation…", role: .destructive) { reserve(action, cancel: true) }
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
        model.submit("/api/command", body: command, confirm: cancel ? "Cancel reservation" : "Retry reservation",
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
            Text("The agent did not stop in time. Force stop may lose unsaved work. The service still checks for exit.")
            Text("Process \(session["process_identity"]["pid"].metric) · \(session["role"].words)")
            HStack {
                Button("Ask it to stop again…") { stop(retry) }.disabled(!validStop(retry))
                Button("Force stop this process…", role: .destructive) { stop(force) }.disabled(!validStop(force))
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
                ? "Stop delivery is unconfirmed. Refresh recovery to check whether the process exited."
                : "Stop requested. Refresh recovery to check for confirmed exit.")
        })
    }
}

@MainActor
private struct ProviderFailures: View {
    @ObservedObject var model: DesktopModel

    private var sessions: [J] {
        model.state["active_sessions"].items.filter { session in
            let selected = !model.task.isNull && session["task_id"].text == model.taskID
            let setup = !model.project.isNull && session["setup_operation_id"].recorded
                && session["setup_operation_id"] == model.project["trip"]["setup_operation_id"]
            return (selected || setup) && (!session["provider_failure_holds"].items.isEmpty
                || !session["failed_session_stop"].isNull || !session["failure_stop_pause"].isNull
                || (session["status"] == "running" && !session["native_turn"]["failure"].isNull))
        }
    }

    var body: some View {
        ForEach(sessions, id: \.id) { session in
            GroupBox("Provider recovery") {
                VStack(alignment: .leading, spacing: 7) {
                    Text(verbatim: "\(session["provider"].text) · \(session["role"].words) · \(session["launch"]["model"].text) · \(session["status"].words)").font(.headline)
                    Text(verbatim: "Session \(session.id) · Attempt \(session["attempt_id"].text)").textSelection(.enabled)
                    if session["setup_operation_id"].recorded {
                        Text("Project setup · \(model.project["display_name"].text)")
                        Button("Open project setup") { model.navigate(.projects) }
                    } else {
                        Button("Open session") {
                            guard sessions.contains(session) else { return model.changedSelection() }
                            model.sessionID = session.id
                            model.navigate(.sessions)
                        }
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
            Button("Stop failed session and pause task…", role: .destructive) { stop(session) }
                .disabled(model.pending != nil || !canStop(session))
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
        Stop only this failed session. Other agents may finish their current work. Task advancement stays paused until you continue. Any provider hold remains.
        Task \(session["task_id"].text) · Version \(version) · Attempt \(session["attempt_id"].text)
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
                Text("LLMRelay cooldown until \(hold["expires_at"].localTime). The provider's reset time may differ.")
            } else {
                Text("This role needs your attention. Releasing the hold does not send input or restart the agent.")
            }
            Text(verbatim: "Hold " + hold.id).font(.caption.monospaced()).textSelection(.enabled)
            DiagnosticDetails(hold["created_at"].localTime, hold["attribution"].words, hold["source"].words,
                              hold["failure_hook_event_id"].text, hold["history_observation_id"].text,
                              hold["role_generation_id"].text, hold["transcript_epoch"].text)
            Button("Release provider hold…") { release(hold, session: session) }
                .disabled(model.pending != nil || !canRelease(hold, session: session))
                .accessibilityLabel("Release provider hold \(hold.id)")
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
            return session["setup_operation_id"] == model.project["trip"]["setup_operation_id"]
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
        Remove this provider restriction. Already authorized work can continue later. This does not restart the agent, send it anything or discard existing changes.
        \(session["provider"].text) · \(session["role"].words)
        Task \(hold["task_id"].text) · Version \(hold["task_version"].metric) · Attempt \(hold["attempt_id"].text)
        Session \(session.id) · Hold \(hold.id)
        """
        model.submit("/api/command", body: command, confirm: "Release provider hold", detail: detail, onSuccess: { reply in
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
            GroupBox("Return to planning") {
                VStack(alignment: .leading, spacing: 7) {
                    Text(missingChecks ? "The reviewed candidate has no required check. Configure a check in Projects if necessary." :
                            "The latest review ended this attempt without approval.")
                    Text(verbatim: review["feedback"].text).textSelection(.enabled)
                    Text("A new attempt starts from this candidate once the previous agents have stopped. It needs a new plan, checks and approvals.")
                    DiagnosticDetails("Review " + review.id, "Candidate " + review["candidate_hash"].text,
                                      "Snapshot " + snapshot.id, missingChecks ? "" : "Result " + report.id)
                    if !matches {
                        Text("The exact review evidence is unavailable. Refresh recovery and check History.")
                    } else if held {
                        Text("Resolve recovery, restart and provider holds. Wait for pending controls, role changes and implementation work to finish.")
                    } else {
                        let reviewedReport = report
                        TextField("Reason for a new plan", text: $reason)
                        if reason.utf8.count > 4096 { Text("Shorten the reason to 4 KiB or less.") }
                        Button("Request a new plan…") { submit(review: review, snapshot: snapshot, report: reviewedReport) }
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
        Stage a linked planning attempt and stop the previous roles. The source candidate stays unaccepted. No approval carries over.
        \(task["title"].text) · Task \(task.id) · Version \(version)
        Attempt \(attempt.id) · Review \(review.id)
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
            model.showError(reply["result"]["state"] == "knowledge_hold"
                ? "The new attempt is on hold. Review the knowledge selection in Automation."
                : "Planning attempt staged. Workspace preparation waits for the previous roles to stop.")
        })
    }
}
