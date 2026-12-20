import Foundation
import SwiftUI

@MainActor
struct ProvidersView: View {
    @ObservedObject var model: DesktopModel
    @StateObject private var inspections = ProviderInspections()

    var body: some View {
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Picker("Providers", selection: Binding(get: { model.providerTab }, set: { model.openProviders($0) })) {
                        ForEach(DesktopProviderTab.allCases, id: \.self) { tab in
                            Text(tab.rawValue).tag(tab)
                        }
                    }.labelsHidden().pickerStyle(.segmented)
                    Button(model.refreshing ? "Refreshing…" : "Refresh") { model.refresh() }
                        .disabled(model.refreshing)
                        .help("Refresh saved projects and verification records. Use Check again for CLI status.")
                }
                if !model.project.isNull {
                    Text(verbatim: model.project["display_name"].text + " · " + model.project["repository_path"].text)
                        .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                }
                if model.readOnly {
                    Text("Service unavailable. These are saved observations. Reconnect and refresh before continuing.")
                } else if model.pending != nil {
                    Text("Review the saved request above before making another change.")
                } else if !model.storageAvailable {
                    Text("Request storage is unavailable. Refresh before saving or starting work.")
                }
            }.padding(12)
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    switch model.providerTab {
                    case .overview:
                        ProviderInspection(model: model)
                    case .usage:
                        ProviderCapacity(model: model)
                    case .verification:
                        ProjectVerification(model: model)
                        UnresolvedChecks(model: model)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(16)
            }.id(model.providerTab)
        }
        .textFieldStyle(.roundedBorder)
        .environmentObject(inspections)
        .onChange(of: model.identity) { _ in inspections.reset() }
        .onDisappear { inspections.cancel() }
    }
}

private extension String {
    var trimmed: String { trimmingCharacters(in: .whitespacesAndNewlines) }
    var readable: String { isEmpty ? "Unknown" : desktopWords(self).capitalized }
    var providerWord: Bool {
        !isEmpty && utf8.count <= 128 && !hasPrefix("-") &&
            utf8.allSatisfy { (48...57).contains($0) || (65...90).contains($0) ||
                (97...122).contains($0) || "._-:/[]".utf8.contains($0) }
    }
}

private func countText(_ value: J) -> String {
    guard let number = value.number, number >= 0 else { return "unknown" }
    return String(number)
}

func providerName(_ name: String) -> String {
    name == "agy" ? "Antigravity (AGY)" : name.readable
}

func providerEfforts(_ provider: String) -> [String] {
    ["low", "medium", "high", "xhigh", "max"] + (provider == "codex" ? ["ultra"] : [])
}

private func modelSummary(_ item: J) -> String {
    "\(providerName(item["provider"].text)) · \(item["model"].text) · \(item["effort"].text)"
}

private func facts(_ text: String) -> some View {
    Text(verbatim: text).font(.callout).foregroundColor(.secondary).textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
}

enum WriterScope {
    static func validatedExecution(_ state: J, projectID: String) -> J? {
        guard !projectID.isEmpty else { return nil }
        let rows = state["workflow_execution"].items.filter { $0["project_id"].text == projectID }
        guard rows.count == 1, let row = rows.first else { return nil }
        for key in ["configurations", "profiles", "admissions"] {
            guard case .array(let records) = row[key], records.allSatisfy({ !$0.id.isEmpty }),
                  Set(records.map(\.id)).count == records.count else { return nil }
        }
        let revisions = row["profiles"].items.map { $0["current_revision"].id }.filter { !$0.isEmpty }
        guard Set(revisions).count == revisions.count, row["configurations"].items.allSatisfy(Self.usable),
              row["admissions"].items.allSatisfy({
                  !$0["profile_revision_id"].text.isEmpty && !$0["execution_config_revision_id"].text.isEmpty &&
                      !$0["updated_at"].text.isEmpty && $0.fields["probe_task_id"] != nil
              }) else { return nil }
        return row
    }

    private static func usable(_ config: J) -> Bool {
        let content = config["configuration"]
        guard (config["revision"].number ?? 0) > 0, !config["content_hash"].text.isEmpty,
              content["schema"] == 1, case .array(let files) = content["guidance"],
              files.allSatisfy({ !$0["path"].text.isEmpty && !$0["sha256"].text.isEmpty }),
              case .array(let checks) = config["checks"] else { return false }
        return checks.allSatisfy { check in
            guard !check.id.isEmpty, check["command_kind"] == "exact_shell" || check["command_kind"] == "exact_argv"
            else { return false }
            return ["arguments", "acceptance_rows", "relevant_inputs"].allSatisfy { key in
                guard case .array(let lines) = check[key] else { return false }
                return lines.allSatisfy { line in
                    if case .string = line { return true }
                    return false
                }
            }
        }
    }
}

let writerDefaultDocumentationPolicy = "Update the relevant documentation when behavior changes. Otherwise, explain why no update is needed."

func recommendedAgentModel(_ provider: String) -> String? {
    switch provider {
    case "codex": return "gpt-6.3-astra"
    case "claude": return "claude-opus-5-5"
    case "agy": return "gemini-4-neon-high"
    default: return nil
    }
}

private struct ModelChoice {
    var provider, model, effort: String

    init(_ source: J) {
        provider = source["provider"].text
        model = source["model"].text
        effort = source["effort"].text
    }

    init(provider: String) {
        self.provider = provider
        model = recommendedAgentModel(provider) ?? ""
        effort = "high"
    }

    var valid: Bool { model.trimmed.providerWord && effort.trimmed.providerWord }
    var payload: J {
        ["provider": .string(provider), "model": .string(model.trimmed), "effort": .string(effort.trimmed)]
    }
}

@MainActor
private final class ProviderLookup: ObservableObject {
    @Published private(set) var result: J = .null
    @Published private(set) var loading = false
    @Published private(set) var failure = ""
    private var request: Task<Void, Never>?

    func reset() {
        request?.cancel()
        request = nil
        result = .null
        failure = ""
        loading = false
    }

    func load(_ model: DesktopModel, _ path: String, body: J? = nil, validate: @escaping (J) -> Bool) {
        request?.cancel()
        if body?["kind"] != "provider_validation_inspect" { result = .null }
        failure = ""
        loading = true
        request = Task {
            defer {
                if !Task.isCancelled {
                    loading = false
                    request = nil
                }
            }
            do {
                let reply = try await model.read(path, body: body)
                try Task.checkCancellation()
                let value = path == "/api/operation" ? reply["result"] : reply
                guard validate(value) else { throw DesktopError.invalid }
                result = value
            } catch {
                guard !Task.isCancelled else { return }
                failure = (error as? DesktopError ?? .stale).localizedDescription
            }
        }
    }
}

@MainActor
struct AgyModelMenu: View {
    @ObservedObject var model: DesktopModel
    @Binding var selection: String
    @Binding var effort: String
    @StateObject private var lookup = ProviderLookup()

    var body: some View {
        let ids = lookup.result["models"].items.map { $0["slug"].text }
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Button(lookup.loading ? "Loading…" : ids.isEmpty ? "Load AGY models" : "Refresh AGY models") {
                    lookup.load(model, "/api/providers/agy/models") { value in
                        guard value["provider"] == "agy", value["advisory_only"].flag,
                              case .array(let entries) = value["models"], entries.count <= 100 else { return false }
                        if value["state"] == "unavailable" { return entries.isEmpty }
                        let models = entries.map { $0["slug"].text }
                        return value["state"] == "available" && !models.isEmpty &&
                            models.allSatisfy(\.providerWord) && Set(models).count == models.count
                    }
                }.disabled(lookup.loading || model.readOnly)
                if !ids.isEmpty {
                    Menu("Choose model") {
                        ForEach(ids, id: \.self) { id in
                            Button(id.replacingOccurrences(of: "-", with: " ").capitalized) { selection = id }
                        }
                    }.fixedSize()
                }
                DesktopHelp("AGY models", "Runs agy models with the service’s CLI account. AGY may contact Google. No prompt is sent. Choosing a model keeps the current effort. AgentPane checks access when you prepare a task.")
            }
            if !lookup.failure.isEmpty {
                facts("Couldn’t load AGY models. Check the service and try again, or enter an exact model ID.")
            } else if lookup.result["state"] == "unavailable" {
                let reason = lookup.result["reason"].text
                facts(reason.isEmpty ? "AGY models are unavailable. Enter an exact model ID." : reason)
            } else if !ids.isEmpty {
                facts("AGY listed \(ids.count) models. Check access before using a model.")
            }
            if ids.contains(selection), let suffix = selection.split(separator: "-").last.map(String.init),
               providerEfforts("agy").contains(suffix), effort != suffix {
                HStack {
                    Text("The model name says \(suffix.readable). Effort is \(effort.readable).")
                    Button("Use \(suffix.readable) effort") { effort = suffix }
                }
            }
        }
        .onChange(of: model.identity) { _ in lookup.reset() }
        .onDisappear { lookup.reset() }
    }
}

func writerProbeTask(_ state: J, project: J, admission: J, writer: J, config: J) -> J {
    let id = admission["probe_task_id"].text
    guard !id.isEmpty else { return .null }
    let matches = state["tasks"].items.filter { $0.id == id }
    guard matches.count == 1, let task = matches.first,
          task["project_id"].text == project.id else { return .null }
    let selection = task["workflow"], run = selection["run"]
    guard selection["family"] == "single_agent", selection["preset"] == "single_agent",
          selection["workspace_mode"] == "isolated_worktree",
          selection["profile_revision_id"].text == writer.id, selection["execution_config_revision_id"].text == config.id,
          run.isNull || (run["probe_admission_id"].text == admission.id &&
              run["profile_revision_id"].text == writer.id && run["execution_config_revision_id"].text == config.id)
    else { return .null }
    return task
}

func writerEvidence(_ state: J, admission: J, task: J, writer: J) -> J? {
    let run = task["workflow"]["run"]
    return state["capabilities"].items.first {
        let proof = $0["proof"]
        return $0["provider"] == writer["provider"] && $0["role"] == "single_agent" &&
            $0["mode"] == "single_agent_writer" && proof["admission_id"].text == admission.id &&
            proof["probe_task_id"].text == task.id && !run["attempt_id"].text.isEmpty &&
            proof["attempt_id"] == run["attempt_id"]
    }
}

func writerTestStatus(_ task: J, project: J, decisions: [J]) -> String {
    let run = task["workflow"]["run"]
    switch task["lifecycle"].text {
    case "ready":
        if task["attention"] == "run_next_requested" { return "Preparing the agent check…" }
        let queue = TicketQueueState(task: task, project: project, decisions: decisions)
        if queue.canPrepare {
            return "Check queued. AgentPane can run this check while automatic start is off. If preparation stopped, choose Prepare and queue on the original draft."
        }
        if queue.decision["reason_code"] == "scheduler.queue_paused" {
            return "Test queued. Automatic start is off. Refresh to check whether this test can be prepared."
        }
        let start = project["queue_paused"].flag ? "Automatic start is off." : "Automatic start is on."
        return "Test queued. \(start) \(queue.progress.message)."
    case "done":
        return run["stage"] == "probe_evidence_recorded" && !run["attempt_id"].text.isEmpty
            ? "Check passed. Return to the original draft to review access."
            : "The check ended without a verified result. Choose Prepare and queue on the original draft to review a new check."
    case "cancelled": return "Check cancelled. Choose Prepare and queue on the original draft to review a new check."
    default:
        if run["stage_reason"].text.hasPrefix("The probe did not prove the profile:") || task["active_attempt"]["status"] == "failed" {
            return "Check failed. Review the failure and choose Cancel task before starting another check."
        }
        if ["blocked", "needs_action", "review_blocked"].contains(run["stage"].text) {
            return "Review the request on this check before continuing."
        }
        if run["stage"] == "waiting_to_start" && task["active_attempt"]["status"] == "held" {
            return "Check ready. If preparation stopped, choose Prepare and queue on the original draft. Starting can use provider credits."
        }
        return task["lifecycle"] == "in_progress" ? "Test in progress." : "Test · " + task["lifecycle"].text.readable
    }
}

private struct ProviderObservation {
    let installation: J
    let checks: [J]
    let hash: String
    let checked = Date()
    var agy: J = .null

    func check(_ choice: ModelChoice) -> J? {
        checks.first { ModelChoice($0).payload == choice.payload }
    }
}

let providerIDs = ["codex", "claude", "agy"]

// These observations survive tab and snapshot changes. Launches always inspect afresh.
@MainActor
private final class ProviderInspections: ObservableObject {
    @Published private(set) var results: [String: ProviderObservation] = [:]
    @Published private(set) var previous: [String: ProviderObservation] = [:]
    @Published private(set) var checking = Set<String>()
    @Published private(set) var failures: [String: String] = [:]
    @Published var compatibility: J = .null

    var conversationVersions: [String]? {
        guard !compatibility.isNull else { return nil }
        return compatibility["conversation_versions"].items.map(\.text)
    }
    private var request: Task<Void, Never>?

    func cancel() {
        request?.cancel()
        request = nil
        checking = []
    }

    func invalidateChecks() {
        cancel()
        previous.merge(results) { _, fresh in fresh }
        results = [:]
        failures = [:]
    }

    func reset() {
        invalidateChecks()
        previous = [:]
        compatibility = .null
    }

    func check(_ choices: [ModelChoice], model: DesktopModel) {
        guard checking.isEmpty, !choices.isEmpty, choices.allSatisfy(\.valid) else { return }
        checking = Set(choices.map(\.provider))
        request = Task {
            defer {
                if !Task.isCancelled {
                    checking = []
                    request = nil
                }
            }
            do {
                try await refresh(choices, model: model)
            } catch {
                guard !Task.isCancelled else { return }
                recordFailedRefresh(error)
            }
        }
    }

    private func recordFailedRefresh(_ error: Error) {
        for provider in checking {
            if let last = results.removeValue(forKey: provider) { previous[provider] = last }
            failures[provider] = "Couldn’t refresh the local check. Check again. " +
                (error as? DesktopError ?? .stale).localizedDescription
        }
    }

    private func refresh(_ choices: [ModelChoice], model: DesktopModel) async throws {
        let identity = model.identity
        let providers = Set(choices.map(\.provider))
        var values = choices.map(\.payload)
        for provider in providers.sorted() where values.count < 8 {
            let suggested = ModelChoice(provider: provider).payload
            if !values.contains(suggested) { values.append(suggested) }
        }
        let preview = try await inspectSelections(values, model: model)
        var fresh: [String: ProviderObservation] = [:]
        for installation in preview["installations"].items {
            let id = installation["provider"].text
            let checks = preview["checks"].items.filter { $0["provider"].text == id }
            fresh[id] = ProviderObservation(installation: installation, checks: checks,
                                            hash: preview["preview_hash"].text)
        }
        var agyFailure: String?
        if let item = fresh["agy"], !item.version.isEmpty {
            do {
                let status = try await model.read("/api/providers/agy/installation")
                try Task.checkCancellation()
                guard validAgyInspection(status), status["state"] == "installed",
                      status["version"].text == item.version else { throw DesktopError.stale }
                fresh["agy"]?.agy = status
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                try Task.checkCancellation()
                agyFailure = "Couldn’t match AGY sign-in and quota to this installation. Check again."
            }
        }
        guard identity == model.identity, !model.readOnly else { throw DesktopError.stale }
        for (id, observation) in fresh {
            results[id] = observation
            previous[id] = nil
            failures[id] = nil
        }
        if let agyFailure { failures["agy"] = agyFailure }
    }
}

@MainActor
private struct ProviderInspection: View {
    @ObservedObject var model: DesktopModel
    @EnvironmentObject private var inspections: ProviderInspections

    var body: some View {
        CompatibilityUpdates(model: model, status: $inspections.compatibility) {
            inspections.invalidateChecks()
            model.refresh()
        }.id(model.identity?.incarnation)
        let stale = providerIDs.filter { inspections.previous[$0] != nil }
        HStack {
            Text("Installed providers").font(.title2.bold()).accessibilityAddTraits(.isHeader)
            DesktopHelp("Local checks", "The service checks its own CLI environment. Sign in through your usual CLI as the user running AgentPane. Model access, folder trust and project permissions are checked separately.")
            Spacer()
            Button(inspections.checking.isEmpty ? (stale.isEmpty ? "Check all locally" : "Recheck all locally") : "Checking…") {
                inspections.check(providerIDs.map { ModelChoice(provider: $0) }, model: model)
            }.desktopAction(.primary).disabled(!inspections.checking.isEmpty)
        }
        if !stale.isEmpty {
            Text(verbatim: "Previous checks need refreshing · " + stale.map(providerName).joined(separator: ", "))
        }
        facts("Free · No model requests, installations or project changes. Sign-in stays in your usual provider CLI.")
        facts("Choose the agent or team on your task. AgentPane checks access before the task starts.")
        ForEach(providerIDs, id: \.self) { provider in
            ProviderRow(model: model, provider: provider)
        }
        let installations = providerIDs.compactMap { inspections.results[$0]?.installation }
        ProviderUpgrade(installations: installations, state: model.state,
                        conversationVersions: inspections.conversationVersions)
    }
}

private func matchesLocalPreview(_ result: J, _ values: [J]) -> Bool {
    let checks = result["checks"].items, installations = result["installations"].items
    let providers = Set(values.map { $0["provider"].text })
    guard result["model_calls_required"] == 0, checks.count == values.count,
          installations.count == providers.count, Set(installations.map { $0["provider"].text }) == providers,
          installations.allSatisfy({ $0["ready"] == true || $0["ready"] == false }) else { return false }
    return checks.enumerated().allSatisfy { index, check in
        check["ordinal"].number == Int64(index) && check["plan"] == "unavailable" &&
            values[index].fields.allSatisfy { check[$0.key] == $0.value }
    }
}

@MainActor
func inspectSelections(_ selections: [J], model: DesktopModel) async throws -> J {
    let request: J = ["kind": "provider_validation_preview", "selections": .array(selections)]
    let result = try await model.read("/api/operation", body: request)["result"]
    try Task.checkCancellation()
    guard !selections.isEmpty, matchesLocalPreview(result, selections) else { throw DesktopError.invalid }
    return result
}

@MainActor
func inspectSelection(_ selection: J, model: DesktopModel) async throws -> (J, J) {
    let result = try await inspectSelections([ModelChoice(selection).payload], model: model)
    guard let installation = result["installations"].items.first,
          let check = result["checks"].items.first else { throw DesktopError.invalid }
    return (installation, check)
}

@MainActor
func inspectWriterProbe(_ profile: J, model: DesktopModel, fullAccess: Bool) async throws -> (version: String, issue: String?) {
    let (installation, check) = try await inspectSelection(profile, model: model)
    let version = installation["executable_version"].text
    if let issue = try writerProbeIssue(installation, check: check) { return (version, issue) }
    if fullAccess, let issue = taskAccessProfileIssue(installation, single: true) { return (version, issue) }
    return (version, try await checkAgySignIn(installation, model: model))
}

func taskAccessProfileIssue(_ installation: J, single: Bool) -> String? {
    guard installation[single ? "writer_task_access" : "trip_task_access"] != true else { return nil }
    let version = installation["executable_version"].text
    let name = version.isEmpty ? "This agent" : version
    return "\(name) needs the usual prompts. Use those or choose another agent."
}

@MainActor
private func checkAgySignIn(_ installation: J, model: DesktopModel) async throws -> String? {
    guard installation["provider"] == "agy" else { return nil }
    let status = try await model.read("/api/providers/agy/installation")
    try Task.checkCancellation()
    return agyProbeIssue(installation, status: status)
}

@MainActor
func preflightTripProbe(_ profile: J, model: DesktopModel, expectedVersion: String = "",
                        submit: @escaping () -> Void) {
    checkTripCLI(profile, model: model, expectedVersion: expectedVersion, resume: false) { _ in submit() }
}

@MainActor
func preflightTripResume(_ profile: J, model: DesktopModel, expectedVersion: String, submit: @escaping (String) -> Void) {
    checkTripCLI(profile, model: model, expectedVersion: expectedVersion, resume: true, submit: submit)
}

@MainActor
private func checkTripCLI(_ profile: J, model: DesktopModel, expectedVersion: String, resume: Bool,
                          submit: @escaping (String) -> Void) {
    let project = model.projectID, revision = model.state["revision"], identity = model.identity, page = model.page
    Task {
        do {
            let (installation, check) = try await inspectSelection(profile, model: model)
            let version = installation["executable_version"].text
            let changed = resume && !expectedVersion.isEmpty && !version.isEmpty && version != expectedVersion
            // Only the service can record a permanent rejection and decide if a fresh retry is available.
            if !changed {
                if let reason = try tripProbeIssue(installation, check: check, expectedVersion: expectedVersion) {
                    model.showError(reason)
                    return
                }
                if let reason = try await checkAgySignIn(installation, model: model) {
                    model.showError(reason)
                    return
                }
            }
            guard project == model.projectID, revision == model.state["revision"],
                  identity == model.identity, page == model.page else { throw DesktopError.stale }
            if changed {
                submit("This conversation used \(expectedVersion). The service now sees \(version). Request an exact resume only to check the original identity. The service may refuse and record the reason. Review recovery options in Sessions if that happens.")
            } else {
                submit("")
            }
        } catch is CancellationError {
            return
        } catch {
            model.showError("Could not check the role’s CLI. " + error.localizedDescription)
        }
    }
}

// The service resolves the installed build against the current Manager profile.
func managerTerminalIssue(_ installation: J) -> String? {
    guard installation["trip_unavailable_reason"].isNull, installation["executable_version"].present else { return nil }
    return managerTerminalIssue(provider: installation["provider"], supported: installation["manager_terminal_supported"])
}

func managerTerminalIssue(provider: J, supported: J) -> String? {
    guard provider == "codex", supported != true else { return nil }
    return "This Codex version can’t open an interactive Manager here. Check for compatibility updates or choose another Manager."
}

func tripProbeIssue(_ installation: J, check: J, expectedVersion: String = "") throws -> String? {
    if let reason = try versionIssue(installation, mode: "trip") { return reason }
    let version = installation["executable_version"].text
    if !expectedVersion.isEmpty && version != expectedVersion {
        return "Prepared with \(expectedVersion). The service now sees \(version). Return to your task and check the team again."
    }
    return try profileIssue(installation, check: check, mode: "trip")
}

func mainCheckoutIssue(_ installation: J, check: J, single: Bool) throws -> String? {
    let mode = single ? "writer" : "trip"
    if let issue = try versionIssue(installation, mode: mode) { return issue }
    if installation[mode + "_requires_worktree"].flag {
        return "\(installation["executable_version"].text) requires a separate copy. Choose Separate workspace for this task."
    }
    return try profileIssue(installation, check: check, mode: mode)
}

private func versionIssue(_ installation: J, mode: String) throws -> String? {
    let version = installation["executable_version"].text
    if version.trimmed.isEmpty { return "Check the CLI installation in Providers, then try again." }
    guard let reason = installation.fields[mode + "_unavailable_reason"] else { throw DesktopError.invalid }
    if !reason.text.trimmed.isEmpty { return reason.text }
    let isolated = installation[mode + "_requires_worktree"]
    guard reason.isNull, isolated == true || isolated == false,
          installation[mode + "_supported_versions"].items.contains(.string(version)) else {
        return "Check for compatibility updates in Providers, then choose Check again to confirm support for \(version)."
    }
    return nil
}

// Only shorten a mismatch when the service names the same settings as this app.
func settingsIssue(_ check: J, mode: String) -> String {
    let issue = check[mode + "_profile_issue"].text
    guard !issue.isEmpty, let model = recommendedAgentModel(check["provider"].text),
          issue.contains(model), issue.contains("high effort") else { return issue }
    let effort = check["effort"].text
    if check["model"].text == model && !effort.isEmpty && effort != "high" {
        return "\(providerName(check["provider"].text)) needs High effort for \(model). You chose \(effort.readable)."
    }
    if check["model"].text != model { return "Choose \(model) at High effort." }
    return issue
}

private func profileIssue(_ installation: J, check: J, mode: String) throws -> String? {
    guard installation["provider"] == check["provider"], ["codex", "claude", "agy"].contains(check["provider"].text),
          let issue = check.fields[mode + "_profile_issue"] else { throw DesktopError.invalid }
    if !issue.isNull {
        guard !issue.text.trimmed.isEmpty else { throw DesktopError.invalid }
        return settingsIssue(check, mode: mode)
    }
    if installation["provider"] == "agy" { return nil } // Separate CLI status check.
    if !installation["ready"].flag {
        let guidance = installation["guidance"].text.trimmed
        return guidance.isEmpty ? "Check CLI sign-in, then choose Check again in Providers." : guidance
    }
    if installation["provider"] == "claude", installation["authentication"] != "cli_available" {
        guard installation["requires_cli_sign_in"] == false, installation["authentication"] == "not_inspected" else {
            return "The service couldn’t confirm Claude Code sign-in for this version. Check claude auth status in Terminal and use the service bundled with this app."
        }
    }
    return nil
}

func writerProbeIssue(_ installation: J, check: J) throws -> String? {
    if let reason = try versionIssue(installation, mode: "writer") { return reason }
    return try profileIssue(installation, check: check, mode: "writer")
}

func agyProbeIssue(_ installation: J, status: J) -> String? {
    guard installation["provider"] == "agy", status["state"] == "installed",
          validAgyInspection(status), status["version"] == installation["executable_version"] else {
        return "The service couldn’t match the installed AGY version to this profile. Inspect the installation in Providers."
    }
    guard status["runtime"] == "interactive_role_tools_observed" else {
        return "AGY \(status["version"].text) is unavailable for this check. Review supported versions in Providers → Overview."
    }
    switch status["sign_in"].text {
    case "cli_available", "unchecked": return nil
    case "authentication_required": return "Open agy in Terminal as the user running AgentPane and sign in."
    default: return "The service could not confirm AGY sign-in. Open agy in Terminal as the user running AgentPane to check the account."
    }
}

func validAgyInspection(_ item: J) -> Bool {
    if item["state"] == "unavailable" || item["state"] == "inspection_failed" { return true }
    let runtime = item["runtime"].text
    guard item["state"] == "installed",
          item["version"].text.range(of: #"^[0-9][A-Za-z0-9.+-]{0,95}\z"#, options: .regularExpression) != nil,
          ["unqualified", "managed_sign_in_blocked_in_qualification", "interactive_role_tools_observed", "interactive_candidate"]
            .contains(runtime) else { return false }
    // A signed release may independently qualify diagnostics and managed roles.
    return ["unchecked", "cli_available", "authentication_required", "undetermined"].contains(item["sign_in"].text)
}

private extension ProviderObservation {
    var version: String { installation["executable_version"].text }
    var provider: String { installation["provider"].text }

    var installationIssue: String {
        if installation["executable_path"].text.isEmpty {
            return "AgentPane can’t find \(providerName(provider)). Check that the tool is installed for this Mac account, then check again. Sign-in hasn’t been checked."
        }
        return "AgentPane found \(providerName(provider)) but couldn’t read its version. Check the installation, then check again."
    }

    var signIn: String {
        if version.isEmpty { return "Sign-in unchecked. Check the CLI installation first." }
        if provider == "agy" {
            switch agy["sign_in"].text {
            case "cli_available": return "Signed in for this service."
            case "authentication_required": return "Sign-in required for this service. Open agy in Terminal and sign in."
            case "unchecked": return "Sign-in unchecked for this version. Check your account in agy in Terminal."
            default: return "Sign-in unknown. Check the account in agy in Terminal."
            }
        }
        switch installation["authentication"].text {
        case "cli_available":
            return "Signed in for this service."
        case "chatgpt_free", "chatgpt_plus", "chatgpt_pro":
            guard provider == "codex" else { return "Sign-in unknown. Check the account in the CLI." }
            let plan = String(installation["authentication"].text.dropFirst("chatgpt_".count)).capitalized
            return "Signed in for this service · ChatGPT \(plan)"
        case "not_inspected":
            return "Sign-in unchecked for this version. Check the account in the CLI."
        default:
            // The service distinguishes a negative Claude login result from an inconclusive check in guidance.
            if provider == "claude" && installation["guidance"].text.hasPrefix("Claude Code sign-in is unavailable to this service.") {
                return "Signed out for this service. Sign in through Claude Code, then check again."
            }
            let command = provider == "claude" ? "claude auth status" : "codex login status"
            return "Sign-in unknown. Run \(command) in Terminal, then check again."
        }
    }

    var quota: [String] {
        let lines = provider == "agy" ? GeminiQuota.details(agy) : []
        return lines.isEmpty ? ["Quota unknown. Check usage in the provider CLI."] : lines
    }

    func modeStatus(_ mode: String, choice: ModelChoice) -> String {
        guard !version.isEmpty else { return "Unavailable · Check the CLI installation." }
        let versions = installation[mode + "_supported_versions"].items
        if !versions.isEmpty && versions.allSatisfy({ !$0.text.isEmpty }) && !versions.contains(.string(version)) {
            return "Version not reviewed · Check for compatibility updates or use a listed version."
        }
        do {
            if let reason = try versionIssue(installation, mode: mode) { return "Unavailable · " + reason }
        } catch {
            return "Compatibility unknown · Check for a service update."
        }
        guard let check = check(choice), let issue = check.fields[mode + "_profile_issue"] else {
            return "Version reviewed · Check these settings locally."
        }
        if !issue.isNull {
            return issue.text.isEmpty ? "Settings unknown · Check again." :
                "Incompatible settings · " + settingsIssue(check, mode: mode)
        }
        if provider == "agy" {
            switch agy["runtime"].text {
            case "interactive_role_tools_observed": break
            case "interactive_candidate": return "Unverified runtime · Check for a compatible service release."
            case "": return "Sign-in and runtime check unavailable. Check again."
            case "managed_sign_in_blocked_in_qualification":
                return "Unavailable · Managed sessions couldn’t use the saved sign-in with Keychain files protected."
            default: return "Unavailable · This AGY version has no reviewed runtime for this mode."
            }
        }
        let workspace = installation[mode + "_requires_worktree"].flag ? " · Separate copy required" : ""
        return "Compatible local settings" + workspace + " · Project verification separate"
    }
}

@MainActor
private struct ProviderRow: View {
    @ObservedObject var model: DesktopModel
    @EnvironmentObject private var inspections: ProviderInspections
    let provider: String

    var body: some View {
        let choice = ModelChoice(provider: provider)
        let name = providerName(provider)
        GroupBox {
            VStack(alignment: .leading, spacing: 7) {
                HStack {
                    Text(verbatim: name).font(.headline).accessibilityAddTraits(.isHeader)
                    Spacer()
                    Button(inspections.checking.contains(provider) ? "Checking…" : "Check again") {
                        inspections.check([choice], model: model)
                    }.disabled(!inspections.checking.isEmpty)
                        .accessibilityLabel("Check again · \(name)")
                        .help("Check the local installation and sign-in without starting a model session.")
                }
                if let error = inspections.failures[provider] { Text(verbatim: error).foregroundColor(.orange) }
                if let item = inspections.results[provider] {
                    InstallationFacts(item: item, choice: choice)
                } else if let previous = inspections.previous[provider] {
                    let version = previous.version.isEmpty ? "Version unavailable" : previous.version
                    facts("Previous check · \(version) · \(previous.checked.formatted(date: .abbreviated, time: .standard)). Recheck to confirm support.")
                } else {
                    facts("Version, sign-in and quota unchecked. Check again to see which modes this installation supports.")
                    if provider != "codex" { facts("Conversations require Codex.") }
                }
            }.frame(maxWidth: .infinity, alignment: .leading).padding(6)
        }
    }
}

private struct InstallationFacts: View {
    @EnvironmentObject private var inspections: ProviderInspections
    let item: ProviderObservation
    let choice: ModelChoice

    var body: some View {
        let installation = item.installation
        VStack(alignment: .leading, spacing: 5) {
            if item.version.isEmpty {
                Text(verbatim: item.installationIssue).foregroundColor(.orange)
                facts("Last checked " + item.checked.formatted(date: .abbreviated, time: .standard))
            } else {
                Text(verbatim: "Installed · " + item.version + " · Last checked " + item.checked.formatted(date: .abbreviated, time: .standard))
                Text(verbatim: item.signIn)
                facts("Local settings · \(choice.model.trimmed) · \(choice.effort.trimmed.readable) effort")
                Text(verbatim: "Single agent · " + item.modeStatus("writer", choice: choice))
                Text(verbatim: "TRIP · " + item.modeStatus("trip", choice: choice))
                if let issue = managerTerminalIssue(installation), installation["trip_unavailable_reason"].isNull {
                    Text(verbatim: issue).foregroundColor(.orange)
                }
                Text(verbatim: "Conversations · " + ConversationSupport.status(
                    provider: item.provider, version: item.version, versions: inspections.conversationVersions,
                    reason: installation["conversation_unavailable_reason"].text))
                if let checked = item.agy.fields["gemini_quota_checked_at"], checked.timestampDate != nil {
                    facts("Quota checked " + checked.localTime)
                }
                ForEach(item.quota, id: \.self) { line in facts(line) }
            }
            if item.agy["runtime"] == "interactive_role_tools_observed" {
                facts("If AGY needs its tools, open the session and enter /mcp. Close the panel when the tools appear, then choose Return control.")
            }
            DisclosureGroup("Supported versions and details") {
                VStack(alignment: .leading, spacing: 5) {
                    facts("Single agent · " + versions("writer"))
                    facts("TRIP · " + versions("trip"))
                    if item.provider == "codex" {
                        let versions = inspections.conversationVersions ?? []
                        facts("Conversations · " + (versions.isEmpty ? "No supported versions reported." : versions.joined(separator: ", ")))
                    }
                    if item.provider != "agy" && !installation["guidance"].text.isEmpty { facts(installation["guidance"].text) }
                    let path = installation["executable_path"].text
                    facts(path.isEmpty ? "Executable path unknown" : path)
                    facts("Inspection " + item.hash)
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }.fixedSize(horizontal: false, vertical: true)
    }

    private func versions(_ mode: String) -> String {
        let list = item.installation[mode + "_supported_versions"].items.map(\.text).filter { !$0.isEmpty }
        return list.isEmpty ? "No supported versions reported." : list.joined(separator: ", ")
    }
}

@MainActor
struct ConversationInspection: View {
    @ObservedObject var model: DesktopModel
    @Binding var support: ConversationSupport.Check
    @StateObject private var inspections = ProviderInspections()

    var body: some View {
        HStack {
            Button(inspections.checking.isEmpty ? "Check Codex locally" : "Checking…") {
                support = .unchecked
                inspections.invalidateChecks()
                inspections.check([ModelChoice(ConversationSupport.selection)], model: model)
            }.disabled(!inspections.checking.isEmpty).onDisappear { inspections.cancel() }
            facts("Free · No model requests")
        }
        if let error = inspections.failures["codex"] { Text(verbatim: error).foregroundColor(.orange) }
        if let item = inspections.results["codex"] {
            let version = item.version.isEmpty ? "Codex version unavailable" : "Installed · " + item.version
            Text(verbatim: version + " · Last checked " + item.checked.formatted(date: .abbreviated, time: .standard))
            Text(verbatim: item.signIn)
            Text(verbatim: ConversationSupport.status(provider: "codex", version: item.version,
                                                      versions: inspections.conversationVersions,
                                                      reason: item.installation["conversation_unavailable_reason"].text))
                .task(id: item.checked) {
                    do {
                        let status = try await model.compatibility(CompatibilityUpdates.statusRequest)
                        guard !Task.isCancelled, inspections.results["codex"]?.checked == item.checked else { return }
                        inspections.compatibility = status
                        support = !item.version.isEmpty && item.installation["conversation_unavailable_reason"].text.isEmpty
                            && inspections.conversationVersions?.contains(item.version) == true ? .supported : .unavailable
                    } catch {
                        guard !Task.isCancelled else { return }
                        inspections.compatibility = .null
                        support = item.installation["conversation_unavailable_reason"].text.isEmpty ? .unknown : .unavailable
                    }
                }
        }
        if support == .unknown {
            Text("AgentPane checks access before starting a conversation.")
                .font(.callout).foregroundColor(.secondary)
        }
    }
}

enum GeminiQuota {
    static func details(_ item: J) -> [String] {
        if item["gemini_quota_status"] == "unsupported" {
            return ["This version does not support quota checks in AgentPane. Check usage in the AGY CLI."]
        }
        if item["gemini_quota_status"] == "unchecked" {
            return ["Gemini quota was not checked. Check usage in the AGY CLI."]
        }
        guard item["sign_in"] == "cli_available" else { return [] }
        switch item["gemini_quota_status"].text {
        case "failed": return ["Gemini quota check failed. Check usage in the AGY CLI or choose Check again in Providers."]
        case "available": break
        case "" where item.fields["gemini_quota_status"] == nil: break // Older service.
        default: return ["Gemini quota unknown. Check usage in the AGY CLI."]
        }
        let windows = item["gemini_quota"].items
        let lines = windows.compactMap(Self.quotaLine)
        if lines.isEmpty || lines.count != windows.count || lines.count > 2 ||
            Set(windows.map { $0["window"].text }).count != lines.count {
            return ["Gemini quota unknown. Check usage in the AGY CLI."]
        }
        return lines
    }

    private static func quotaLine(_ item: J) -> String? {
        let fraction: Double
        switch item["remaining_fraction"] {
        case .int(let n): fraction = Double(n)
        case .double(let n): fraction = n
        default: return nil
        }
        let window = item["window"].text
        guard ["weekly", "5h"].contains(window), (0...1).contains(fraction) else { return nil }
        let percent = fraction > 0 && fraction < 0.01 ? "less than 1%" : "\(Int(fraction * 100))%"
        let name = window == "5h" ? "5-hour" : "weekly"
        var line = fraction == 0 ? "Gemini \(name) quota exhausted" : "Gemini \(name) quota remaining · \(percent)"
        if let reset = item.fields["reset_time"] {
            guard reset.timestampDate != nil else { return nil }
            line += " · resets " + reset.localTime
        } else {
            line += " · reset time unknown"
        }
        return line
    }
}

@MainActor
private struct ProviderCapacity: View {
    @ObservedObject var model: DesktopModel
    @EnvironmentObject private var inspections: ProviderInspections

    var body: some View {
        let capacity = model.state["resources"]["capacity"]
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("Account quota").font(.title2.bold()).accessibilityAddTraits(.isHeader)
                Spacer()
                Button("Check providers in Overview") { model.openProviders(.overview) }.desktopAction(.navigation)
            }
            facts("Starting or resuming a session can use quota. Each session may make multiple paid requests. Reusing saved evidence starts no session.")
            ForEach(providerIDs, id: \.self) { provider in
                Text(verbatim: providerName(provider)).font(.headline)
                if let item = inspections.results[provider] {
                    if let failure = inspections.failures[provider] { Text(verbatim: failure) }
                    facts("Last local check · " + item.checked.formatted(date: .abbreviated, time: .standard))
                    ForEach(item.quota, id: \.self) { line in facts(line) }
                } else {
                    facts(provider == "agy" ? "Quota unchecked. Check AGY in Overview." : "Quota unknown. Check usage in the provider CLI.")
                }
            }
            Group {
                Divider()
                ticketUsage
                Divider()
            }
            Text("Service capacity · All projects").font(.headline)
            facts("These limits control simultaneous work. They do not limit spending.")
            if capacity.isNull {
                Text("Capacity unavailable. Choose Refresh to check again.")
            } else {
                Text(verbatim: "Occupied globally · \(countText(capacity["occupied_global"])) of \(countText(capacity["global_processes"]))   ·   Reservations \(countText(capacity["issued_reservations"]))")
                ForEach(providerIDs, id: \.self) { name in
                    HStack {
                        Text(verbatim: providerName(name)).frame(width: 160, alignment: .leading)
                        Text(verbatim: "Invocations \(countText(capacity["occupied_by_provider"][name])) of \(countText(capacity["active_invocations_per_provider"]))")
                        Spacer()
                        Text(verbatim: "Managers \(countText(capacity["occupied_managers_by_provider"][name])) of \(countText(capacity["managers_per_provider"]))")
                    }
                }
                facts("The service sets these limits. " + capacity["policy"].text)
            }
            Group {
                let resume = model.state["instance_settings"]["auto_resume_eligible"]
                let setting = resume == true ? "On" : resume == false ? "Off" : "Unknown"
                facts("Automatic resume of eligible sessions · " + setting)
                if !model.ticketHasEdits {
                    Button("Review settings in Diagnostics") { model.navigate(.diagnostics) }.desktopAction(.navigation)
                }
            }
        }
    }

    @ViewBuilder private var ticketUsage: some View {
        Text("Recorded task usage").font(.headline)
        if model.project.isNull {
            Text("Choose a project above to see recorded tokens by task.")
        } else {
            let tickets = model.state["tasks"].items.filter { $0["project_id"].text == model.projectID }
            let measured = tickets.filter {
                let usage = $0["observed_usage"]
                return usage["status"] == "observed" && (usage["counters"]["total_tokens"].number ?? -1) >= 0
            }
            if tickets.isEmpty {
                Text("No tasks in this project yet. Usage appears after a provider reports it.")
            } else {
                facts("Usage reported for \(measured.count) of \(tickets.count) tasks. Missing or partial counts can’t show the full cost.")
                if !measured.isEmpty {
                    DisclosureGroup("Tokens by task") {
                        ForEach(measured, id: \.id) { ticket in
                            let usage = ticket["observed_usage"]
                            let total = countText(usage["counters"]["total_tokens"])
                            let qualifier = usage["partial"] == false ? "" : " · Partial"
                            facts("\(ticket["title"].text) · \(total) tokens\(qualifier) · \(usage["source"].text)")
                        }
                    }
                }
            }
            if !model.ticketHasEdits {
                Button("Compare usage in History") { model.navigate(.history) }.desktopAction(.navigation)
            }
        }
    }
}

@MainActor
private struct ProjectVerification: View {
    @ObservedObject var model: DesktopModel
    @EnvironmentObject private var inspections: ProviderInspections

    private var runtimeChecks: [J]? {
        let setupID = model.project["trip"]["setup_operation_id"].text
        guard !setupID.isEmpty else { return [] }
        let setups = model.state["trip_setups"].items.filter {
            $0["project_id"].text == model.projectID && $0["setup_operation_id"].text == setupID
        }
        guard setups.count == 1, case .array(let rows) = setups[0]["runtime_admissions"],
              rows.allSatisfy({ $0["project_id"].text == model.projectID && !$0.id.isEmpty && $0.fields["task_id"] != nil }),
              Set(rows.map(\.id)).count == rows.count else { return nil }
        return rows
    }

    var body: some View {
        Text("Project verification").font(.title2.bold()).accessibilityAddTraits(.isHeader)
        if model.project.isNull {
            Text("Choose a project to see the checks for its tasks.")
        } else {
            facts("Past results apply to the settings shown. The service checks access again before work starts.")
            Text("Single agent").font(.headline)
            if let execution = WriterScope.validatedExecution(model.state, projectID: model.projectID) {
                let admissions = execution["admissions"].items
                if admissions.isEmpty {
                    Text("No agent checks yet. AgentPane checks your selection when you add a Single agent task to To do.")
                }
                ForEach(admissions, id: \.id) { admission in
                    writerCheck(admission, execution: execution)
                }
                if admissions.count == 50 { facts("Showing the latest 50 agent checks.") }
            } else {
                Text("Agent checks unavailable. Choose Refresh to try again.")
            }
            Divider()
            tripChecks
        }
        Divider()
    }

    private func writerCheck(_ admission: J, execution: J) -> some View {
        let revision = admission["profile_revision_id"].text
        let writer = execution["profiles"].items.first { $0["current_revision"].id == revision }
        let config = execution["configurations"].items.first { $0.id == admission["execution_config_revision_id"].text }
        let title = writer.map { $0["display_name"].text + " · " + modelSummary($0["current_revision"]) }
            ?? "Earlier agent settings"
        let settings = config.map { "Configuration \(countText($0["revision"]))" } ?? "Earlier configuration"
        return VStack(alignment: .leading, spacing: 3) {
            Text(verbatim: title + " · " + admission["state"].text.readable)
            facts(settings + " · " + admission["updated_at"].localTime)
            DisclosureGroup("Details") {
                facts("Agent \(revision)\nConfiguration \(admission["execution_config_revision_id"].text)\nVerification \(admission.id)")
                if admission["state"] == "pending", let writer, let config {
                    let task = writerProbeTask(model.state, project: model.project, admission: admission,
                                               writer: writer["current_revision"], config: config)
                    if !task.isNull {
                        facts(writerTestStatus(task, project: model.project, decisions: model.state["decisions"].items))
                    } else {
                        facts("Open the original draft and choose Prepare and queue to check this agent.")
                    }
                }
            }
        }
    }

    @ViewBuilder private var tripChecks: some View {
        let checks = runtimeChecks
        Text("TRIP").font(.headline)
        if checks == nil {
            Text("Team checks are unavailable. Choose Refresh to try again.")
        } else if checks?.isEmpty == true {
            Text("No team checks yet. AgentPane checks your team when you add a TRIP task to To do.")
        }
        ForEach(checks ?? [], id: \.id) { check in
            let task = model.state["tasks"].items.first {
                $0["project_id"].text == model.projectID && $0["id"] == check["task_id"]
            }
            let context = check["task_id"].isNull ? "Project team" : task?["title"].text ?? "Task team"
            DisclosureGroup {
                teamDetails(check["probes"].items)
            } label: {
                Text(verbatim: context + " · " + check["updated_at"].localTime + " · " + check["state"].text.readable)
            }
        }
    }

    private func teamDetails(_ probes: [J]) -> some View {
        ForEach(probes.indices, id: \.self) { index in
            let probe = probes[index]
            let profile = probe["profile"]
            let version = probe["executable_version"].text
            let status = probe["state"] == "current" ? "Reused evidence" : probe["state"].text.readable
            Text(verbatim: probe["role"].text.readable + " · " + modelSummary(profile) + " · " + status)
            if !version.isEmpty {
                facts("Version for this check · " + version)
                if let observed = inspections.results[profile["provider"].text],
                   !observed.version.isEmpty && observed.version != version {
                    Text("The installed version changed. Open your task to check access again.")
                }
            }
            if !probe["failure_reason"].text.isEmpty {
                DisclosureGroup("Check details") { facts(probe["failure_reason"].text) }
            }
        }
    }
}

@MainActor
private struct UnresolvedChecks: View {
    @ObservedObject var model: DesktopModel

    var body: some View {
        let batches = model.state["provider_validation"]["batches"].items.filter { batch in
            batch["state"].oneOf("running", "cancel_requested") || batch["checks"].items.contains {
                $0["state"].oneOf("failed", "delivery_unknown")
            }
        }
        if !batches.isEmpty {
            DisclosureGroup("Earlier checks that need attention") {
                ForEach(batches, id: \.id) { batch in
                    ValidationBatch(model: model, snapshot: batch)
                }
            }
        }
    }
}

@MainActor
private struct ValidationBatch: View {
    @ObservedObject var model: DesktopModel
    let snapshot: J
    @StateObject private var lookup = ProviderLookup()
    @State private var cancelled: J = .null

    private var batch: J {
        [lookup.result, cancelled].reduce(snapshot) { current, other in
            guard other.id == snapshot.id, other["operation_id"] == snapshot["operation_id"],
                  other["updated_at"].text > current["updated_at"].text else { return current }
            return other
        }
    }

    var body: some View {
        let item = batch
        GroupBox {
            VStack(alignment: .leading, spacing: 8) {
                Text(verbatim: "\(item["state"].text.readable) · \(item["created_at"].localTime)").font(.headline)
                facts(item["model_calls_authorized"].flag ?
                    "Originally authorized · \(countText(item["max_model_calls"])) new sessions. Each could use multiple paid requests." : "No new sessions authorized")
                ForEach(item["checks"].items, id: \.id) { check in
                    checkRow(check)
                }
                if item["state"] == "cancel_requested" {
                    facts("Stop requested. Running sessions remain uncertain until the service confirms exit.")
                }
                HStack {
                    Button(lookup.loading ? "Checking…" : "Refresh this check") {
                        let body: J = ["kind": "provider_validation_inspect", "batch_id": item["id"]]
                        lookup.load(model, "/api/operation", body: body) { value in
                            value.id == item.id && value["operation_id"] == item["operation_id"] &&
                                value["updated_at"].text >= item["updated_at"].text
                        }
                    }.disabled(lookup.loading)
                    if item["state"] == "running" {
                        Button("Cancel remaining checks…") { cancel(item) }
                            .disabled(lookup.loading || model.pending != nil)
                    }
                }
                if !lookup.failure.isEmpty { Text(verbatim: lookup.failure) }
                DisclosureGroup("Batch details") {
                    facts("Batch \(item.id)\nRequest \(item["operation_id"].text)\nUpdated \(item["updated_at"].localTime)")
                }
            }.frame(maxWidth: .infinity, alignment: .leading).padding(6)
        }.onDisappear { lookup.reset() }
    }

    @ViewBuilder private func checkRow(_ check: J) -> some View {
        let state = check["state"].text
        let status = state == "succeeded" && check["reused_proof"].flag ? "Reused earlier confirmation" : state.readable
        Text(verbatim: "\(modelSummary(check)) · \(status)")
        switch state {
        case "delivery_unknown", "cancel_requested":
            facts("The outcome is uncertain until exit is confirmed. Refresh this check to inspect the recorded state. The service will not repeat it automatically.")
        case "running":
            facts("After five minutes the service requests a stop. A session cannot succeed after its deadline.")
        case "skipped":
            facts("This check did not start. Open your task to check access.")
        default: EmptyView()
        }
        if !check["proof_expires_at"].text.isEmpty {
            facts("Observed \(check["proof_observed_at"].localTime) · recorded expiry \(check["proof_expires_at"].localTime)")
        }
        if !check["reason"].text.isEmpty {
            DisclosureGroup("Check details") { facts(check["reason"].text) }
        }
    }

    private func cancel(_ item: J) {
        guard item == batch, item["state"] == "running",
              model.state["provider_validation"]["batches"].items.contains(snapshot) else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let body: J = ["kind": "provider_validation_cancel", "batch_id": item["id"]]
        let detail = "Request a stop for unfinished checks from \(item["created_at"].localTime). A running session may continue until exit is confirmed.\n\nBatch \(item.id)\nOriginal request \(item["operation_id"].text)"
        model.submit("/api/operation", body: body, confirm: "Cancel remaining checks", detail: detail) { response in
            let result = response["result"]
            guard result.id == item.id, result["operation_id"] == item["operation_id"] else {
                model.showError("Cancellation could not be matched to this batch. Refresh this check before continuing.")
                return
            }
            cancelled = result
        }
    }
}
