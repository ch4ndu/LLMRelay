import Foundation
import SwiftUI

@MainActor
struct ProvidersView: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel

    var body: some View {
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: studio.gap) {
                HStack {
                    Picker("AI tools", selection: Binding(get: { model.providerTab }, set: { model.openProviders($0) })) {
                        ForEach(DesktopProviderTab.allCases, id: \.self) { tab in
                            Text(tab.rawValue).tag(tab)
                        }
                    }.labelsHidden().pickerStyle(.segmented)
                    Spacer()
                    if model.providerTab == .usage {
                        Button(model.refreshing ? "Refreshing…" : "Refresh") { model.refresh() }
                            .disabled(model.refreshing)
                            .help("Refresh service capacity. Use Overview to check each provider.")
                    }
                }
                if model.readOnly {
                    Text("Service unavailable. These are saved observations. Reconnect and refresh before continuing.")
                } else if model.pending != nil {
                    Text("Review the saved request above before making another change.")
                } else if !model.storageAvailable {
                    Text("Request storage is unavailable. Refresh before saving or starting work.")
                }
            }.padding(studio.gap).background(studio.colors.paper)
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: studio.gap) {
                    switch model.providerTab {
                    case .overview:
                        ProviderInspection(model: model)
                    case .usage:
                        ProviderCapacity(model: model)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(studio.inset)
            }.id(model.providerTab)
        }
        .textFieldStyle(.roundedBorder)
        .environmentObject(model.providerInspections)
        .onDisappear { model.providerInspections.cancel() }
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
    Text(verbatim: text).modifier(StudioSecondaryFont()).foregroundColor(.secondary).textSelection(.enabled)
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
                      !$0["updated_at"].text.isEmpty && $0.fields["probe_task_id"] != nil &&
                      ($0.fields["first_use_id"] == nil || ($0["first_use_id"].present && $0.fields["probe_task_id"] == .null))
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

    static let claudeOpus56 = ModelChoice(["provider": "claude", "model": "claude-opus-5-6", "effort": "high"])

    static let claudeOpus56Medium = ModelChoice(["provider": "claude", "model": "claude-opus-5-6", "effort": "medium"])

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
                DesktopHelp("AGY models", "Runs agy models with the service’s CLI account. AGY may contact Google. No prompt is sent. Choosing a model keeps the current effort. Argus Prime checks access when you prepare a task.")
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

func writerTestStatus(_ task: J, project: J, state: J) -> String {
    let run = task["workflow"]["run"]
    switch task["lifecycle"].text {
    case "ready":
        if let reason = state.taskWait(task) { return reason }
        if task["attention"] == "run_next_requested" { return "Preparing the agent check…" }
        let queue = TicketQueueState(task: task, project: project, decisions: state["decisions"].items)
        if queue.canPrepare {
            return "Check queued. Approved checks can run with manual starts. To resume, open Project setup."
        }
        if queue.decision["reason_code"] == "scheduler.queue_paused" {
            return "Test queued. Refresh to check whether it can start."
        }
        let start = project["queue_paused"].flag ? "Manual starts." : "Automatic starts."
        return "Test queued. \(start) \(queue.progress.message)."
    case "done":
        return run["stage"] == "probe_evidence_recorded" && !run["attempt_id"].text.isEmpty
            ? "Result recorded. In Project setup, choose this agent and select Review paid tests to review access."
            : "The check ended without a verified result. Review the check in Project setup."
    case "cancelled": return "Check cancelled. Review the check in Project setup."
    default:
        if run["stage_reason"].text.hasPrefix("The probe did not prove the profile:") || task["active_attempt"]["status"] == "failed" {
            return "Check failed. Review the failure and choose Cancel task before starting another check."
        }
        if ["blocked", "needs_action", "review_blocked"].contains(run["stage"].text) {
            return "Review the request on this check before continuing."
        }
        if task["progress"]["waiting_reason"].present { return task["progress"]["waiting_reason"].text }
        if run["stage"] == "waiting_to_start" && task["active_attempt"]["status"] == "held" {
            return "Check ready. To resume, open Project setup. Starting can use credits."
        }
        return task["lifecycle"] == "in_progress" ? "Test in progress." : "Test · " + task["lifecycle"].text.readable
    }
}

struct ProviderObservation {
    let installation: J
    let checks: [J]
    let hash: String
    let checked = Date()
    var agy: J = .null

    fileprivate func check(_ choice: ModelChoice) -> J? {
        checks.first { ModelChoice($0).payload == choice.payload }
    }

    func claudeSuggestions(for role: String) -> (choices: [TicketRole], issue: String?) {
        let trip = role == "single_agent" ? nil : RuntimeInspection(preview: [
            "installations": [installation], "checks": .array(checks)
        ])
        func issue(_ choice: ModelChoice) -> String? {
            if let trip { return trip.issue(choice.payload, role: role) }
            return modeIssue("writer", choice: choice)
        }
        let presets = [ModelChoice.claudeOpus56, .claudeOpus56Medium, ModelChoice(provider: "claude")]
        let choices = presets.compactMap { issue($0) == nil ? TicketRole($0.payload) : nil }
        return (choices, choices.isEmpty ? issue(.claudeOpus56) : nil)
    }
}

private struct SetupClaudeKey: EnvironmentKey {
    static let defaultValue: ProviderInspections? = nil
}

private extension EnvironmentValues {
    var setupClaude: ProviderInspections? {
        get { self[SetupClaudeKey.self] }
        set { self[SetupClaudeKey.self] = newValue }
    }
}

@MainActor
struct ClaudeModelLookup: DynamicProperty {
    @ObservedObject var inspections: ProviderInspections

    init(setup: ProviderInspections?, standalone: ProviderInspections) {
        inspections = setup ?? standalone
    }

    var checking: Bool { inspections.checking.contains("claude") }
    var failure: String? { inspections.failures["claude"] }

    func suggestions(for role: String) -> (choices: [TicketRole], issue: String?)? {
        inspections.current("claude")?.claudeSuggestions(for: role)
    }
}

@MainActor
struct ClaudeTaskModels: View {
    let model: DesktopModel
    let role: String
    @Binding var choice: TicketRole
    @Environment(\.setupClaude) private var setup
    @StateObject private var standalone = ProviderInspections()

    var body: some View {
        ClaudeModelChoices(model: model, role: role, choice: $choice,
                           lookup: ClaudeModelLookup(setup: setup, standalone: standalone))
            .onDisappear { standalone.reset() }
    }
}

@MainActor
private struct ClaudeModelChoices: View {
    @ObservedObject var model: DesktopModel
    let role: String
    @Binding var choice: TicketRole
    var lookup: ClaudeModelLookup

    var body: some View {
        let suggestions = lookup.suggestions(for: role)
        let choices = suggestions?.choices ?? []
        VStack(alignment: .leading, spacing: 5) {
            if choices.isEmpty {
                Button(lookup.checking ? "Checking…" : "Find model suggestions") {
                    lookup.inspections.recheck("claude", model: model)
                }.disabled(lookup.checking || model.readOnly)
                if let failure = lookup.failure {
                    Text(verbatim: failure)
                } else if let issue = suggestions?.issue {
                    Text(verbatim: issue)
                }
            } else {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 160), alignment: .leading)], alignment: .leading, spacing: 6) {
                    ForEach(choices.indices, id: \.self) { index in
                        let preset = choices[index]
                        let name = preset.model == ModelChoice.claudeOpus56.model ? "Opus 5.6" : "Opus 5.5"
                        Button(name + " · " + preset.effort.readable) {
                            choice = preset
                        }
                    }
                }
                if choice.model == ModelChoice.claudeOpus56.model && !["medium", "high"].contains(choice.effort) {
                    Text("Choose Medium or High effort for Opus 5.6.")
                }
            }
        }
    }
}

struct SetupMappingNotice: View {
    @EnvironmentObject private var inspections: ProviderInspections
    @Environment(\.studio) private var studio
    let roles: [String: TicketRole]

    var body: some View {
        let missing = providerIDs.filter { provider in
            guard let item = inspections.current(provider), item.signedIn,
                  item.localInstallationReady, case .array = item.installation["first_use_mapping_scopes"] else { return false }
            return roles.contains { role, choice in
                let scope = role == "single_agent" ? "writer" : "trip:" + role
                return choice.provider == provider && !item.installation.mapsFirstUse(scope)
            }
        }
        if !missing.isEmpty {
            Label("Free setup needs a compatibility update for \(missing.map(providerName).joined(separator: " and ")). Check AI tools or review paid tests below.",
                  systemImage: "info.circle")
                .foregroundColor(studio.colors.warning).fixedSize(horizontal: false, vertical: true)
        }
    }
}

let providerIDs = ["codex", "claude", "agy"]

fileprivate struct InspectionScope: Equatable {
    let owner: ObjectIdentifier
    let generation: UUID
    let identity: DesktopIdentity?
    let page: DesktopPage
    let project: String
    let visit: UUID?
    let offline: Bool

    @MainActor init(_ model: DesktopModel, visit: UUID?) {
        owner = ObjectIdentifier(model)
        generation = model.generation
        identity = model.identity
        page = model.page
        project = model.visibleProjectID
        self.visit = visit
        offline = model.readOnly
    }

    @MainActor func matches(_ model: DesktopModel) -> Bool {
        !model.readOnly && self == InspectionScope(model, visit: visit)
    }
}

// Older SwiftUI versions can invoke the previous view's closure with the new value.
private struct SetupToolsInput: Equatable {
    let model: DesktopModel
    let scope: InspectionScope
    let active: Bool

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.scope == rhs.scope && lhs.active == rhs.active
    }
}

// Mount around the wizard, outside its changing step. The tools step only starts a visit once.
@MainActor
struct SetupToolsVisit<Content: View>: View {
    @ObservedObject var model: DesktopModel
    let visit: UUID
    let active: Bool
    private let content: () -> Content
    @StateObject private var inspections = ProviderInspections()

    init(model: DesktopModel, visit: UUID, active: Bool, @ViewBuilder content: @escaping () -> Content) {
        self.model = model
        self.visit = visit
        self.active = active
        self.content = content
    }

    var body: some View {
        let input = SetupToolsInput(model: model, scope: InspectionScope(model, visit: visit), active: active)
        content().environmentObject(inspections)
            .environment(\.setupClaude, inspections)
            .onAppear { update(input) }
            .onChange(of: input) { update($0) }
            .onDisappear {
                inspections.reset()
                inspections.visitScope = nil
            }
    }

    private func update(_ input: SetupToolsInput) {
        let scope = input.scope
        let model = input.model
        if let previous = inspections.visitScope, previous != scope {
            inspections.reset()
            inspections.visitScope = nil
        }
        guard input.active, scope.page == .projects, !scope.project.isEmpty, scope.identity != nil,
              !model.project.isNull, scope.matches(model), inspections.visitScope == nil else { return }
        inspections.visitScope = scope
        inspections.checkLocalTools(model: model)
    }
}

@MainActor
struct InlineSetupTools: View {
    @ObservedObject var model: DesktopModel
    @EnvironmentObject private var inspections: ProviderInspections
    @Environment(\.studio) private var studio

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    Text("Installed versions").font(.title3.bold())
                    facts("Sign in through each tool’s CLI. You can skip tools you won’t use.")
                }
                Spacer()
                Button { inspections.checkLocalTools(model: model) } label: {
                    Label("Check again", systemImage: "arrow.clockwise")
                }.desktopAction(.secondary).disabled(model.readOnly || inspections.visitScope == nil || !inspections.checking.isEmpty)
            }
            ForEach(providerIDs, id: \.self) { provider in
                Divider()
                tool(provider)
            }
            facts("These local checks send no AI requests. Model access and project permissions are checked separately.")
        }.studioCard()
    }

    private func tool(_ provider: String) -> some View {
        let item = inspections.results[provider]
        let choice = ModelChoice(provider: provider)
        let checking = inspections.checking.contains(provider)
        let failure = inspections.failures[provider]
        return VStack(alignment: .leading, spacing: studio.rowGap) {
            HStack(spacing: studio.gap) {
                Image(systemName: "cpu").foregroundColor(studio.colors.accent)
                    .frame(width: studio.row, height: studio.row)
                    .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    Text(verbatim: providerName(provider)).font(.headline)
                    if let failure { facts(failure) }
                    else if let item {
                        facts(item.version.isEmpty ? item.installationIssue : item.version + " · " + item.signIn)
                    }
                }
                Spacer()
                if checking { StudioBadge("Checking", .pending) }
                else if failure != nil || item == nil { StudioBadge("Unknown", .pending) }
                else if let item, item.version.isEmpty { StudioBadge("Unavailable", .error) }
                else if let item, item.signedIn, item.localInstallationReady,
                        item.modeIssue("writer", choice: choice) == nil || item.modeIssue("trip", choice: choice) == nil {
                    StudioBadge("Tool found", .success)
                } else { StudioBadge("Review details", .pending) }
            }
            if let item, !item.version.isEmpty {
                StudioDisclosure("Version and compatibility") {
                    item.modeDetails(choice)
                    InstallationFacts(item: item, choice: choice)
                }
            }
        }
    }
}

// These observations survive tab and snapshot changes. Launches always inspect afresh.
@MainActor
final class ProviderInspections: ObservableObject {
    @Published fileprivate private(set) var results: [String: ProviderObservation] = [:]
    @Published fileprivate private(set) var previous: [String: ProviderObservation] = [:]
    @Published private(set) var checking = Set<String>()
    @Published private(set) var failures: [String: String] = [:]
    @Published var compatibility: J = .null

    fileprivate func current(_ provider: String) -> ProviderObservation? {
        guard !checking.contains(provider), failures[provider] == nil else { return nil }
        return results[provider]
    }

    var lastGeminiQuota: [String] {
        guard let observed = results["agy"], failures["agy"] == nil else {
            return ["AGY quota unknown. Check AGY in AI tools → Overview."]
        }
        let when = observed.agy["gemini_quota_checked_at"]
        let stamp = when.timestampDate == nil
            ? "Last local check · " + observed.checked.formatted(date: .abbreviated, time: .shortened)
            : "Quota checked · " + when.localTime
        return observed.quota + [stamp]
    }

    private var request: Task<Void, Never>?
    private var covered: [J] = []
    private var queued: [ModelChoice] = []
    private var runningScope: InspectionScope?
    fileprivate var visitScope: InspectionScope?

    func cancel() {
        request?.cancel()
        finish()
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

    func invalidateChangedTools(_ installations: [J]) {
        for current in installations {
            let id = current["provider"].text
            guard let observed = results[id] else { continue }
            let keys = ["executable_version", "executable_path", "writer_installation_key", "account_identity", "authentication"]
            if keys.contains(where: { current[$0] != observed.installation[$0] }) {
                previous[id] = results.removeValue(forKey: id)
                failures[id] = nil
            }
        }
    }

    func checkLocalTools(_ providers: [String] = providerIDs, model: DesktopModel) {
        check(providers.filter { providerIDs.contains($0) }.map { ModelChoice(provider: $0) }, model: model)
    }

    fileprivate func recheck(_ provider: String, model: DesktopModel) {
        guard !checking.contains(provider) else { return }
        // A different tool may still be finishing the batch that covered this provider.
        covered.removeAll { $0["provider"].text == provider }
        checkLocalTools([provider], model: model)
    }

    fileprivate func check(_ choices: [ModelChoice], model: DesktopModel) {
        guard !model.readOnly, !choices.isEmpty, choices.allSatisfy(\.valid) else { return }
        if let visitScope, !visitScope.matches(model) { return }
        let scope = InspectionScope(model, visit: visitScope?.visit)
        if let runningScope, runningScope != scope { reset() }
        let additional = choices.contains { $0.provider == "claude" } ? [ModelChoice.claudeOpus56, .claudeOpus56Medium] : []
        for choice in choices + additional where !covered.contains(choice.payload) {
            covered.append(choice.payload)
            queued.append(choice)
            checking.insert(choice.provider)
        }
        guard request == nil, !queued.isEmpty else { return }
        runningScope = scope
        request = Task {
            defer { if !Task.isCancelled { finish() } }
            while !queued.isEmpty && !Task.isCancelled {
                guard scope.matches(model) else { return }
                // Keep each provider's status independent. Reserve a desktop
                // connection for normal activity while two checks are running.
                let providers = providerIDs.filter { id in queued.contains { $0.provider == id } }.prefix(2)
                guard !providers.isEmpty else { return }
                await withTaskGroup(of: Void.self) { group in
                    for provider in providers {
                        let batch = Array(queued.filter { $0.provider == provider }.prefix(8))
                        let values = batch.map(\.payload)
                        queued.removeAll { values.contains($0.payload) }
                        let defaults = ModelChoice(provider: provider).payload
                        let extra = values.count < 8 && !covered.contains(defaults)
                        if extra { covered.append(defaults) }
                        let inputs = extra ? values + [defaults] : values
                        group.addTask { @MainActor in
                            await self.refreshProvider(provider, values: inputs, model: model, scope: scope)
                        }
                    }
                }
            }
        }
    }

    private func refreshProvider(_ provider: String, values: [J], model: DesktopModel, scope: InspectionScope) async {
        guard !Task.isCancelled, scope.matches(model) else { return }
        do {
            try await refresh(values, model: model, scope: scope)
        } catch {
            guard !Task.isCancelled, scope.matches(model) else { return }
            if let last = results.removeValue(forKey: provider) { previous[provider] = last }
            failures[provider] = "Couldn’t check this tool. Try again. " +
                (error as? DesktopError ?? .stale).localizedDescription
        }
        if !Task.isCancelled && !queued.contains(where: { $0.provider == provider }) {
            checking.remove(provider)
        }
    }

    private func finish() {
        request = nil
        runningScope = nil
        covered = []
        queued = []
        checking = []
    }

    private func refresh(_ values: [J], model: DesktopModel, scope: InspectionScope) async throws {
        // The role editor reuses these checks for Claude suggestions.
        let preview = try await inspectSelections(values, model: model, trip: true)
        guard scope.matches(model) else { throw DesktopError.stale }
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
        guard scope.matches(model) else { throw DesktopError.stale }
        let status = try? await model.compatibility(CompatibilityUpdates.statusRequest)
        try Task.checkCancellation()
        guard scope.matches(model) else { throw DesktopError.stale }
        compatibility = status ?? .null
        for observation in fresh.values { record(observation) }
        if let agyFailure { failures["agy"] = agyFailure }
    }

    func record(_ observation: ProviderObservation) {
        let id = observation.installation["provider"].text
        results[id] = observation
        previous[id] = nil
        failures[id] = nil
    }
}

@MainActor
private struct ProviderInspection: View {
    @ObservedObject var model: DesktopModel
    @Environment(\.studio) private var studio
    @EnvironmentObject private var inspections: ProviderInspections

    var body: some View {
        HStack(alignment: .center, spacing: studio.gap) {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Text("AI tools on this Mac").font(studio.title).accessibilityAddTraits(.isHeader)
                facts("Sign in through each tool’s CLI. Free local checks send no AI requests.")
            }
            Spacer()
            Button(inspections.checking.count == providerIDs.count ? "Checking…" : "Check all tools") {
                inspections.checkLocalTools(model: model)
            }.desktopAction(.primary).disabled(model.readOnly || inspections.checking.count == providerIDs.count)
        }
        facts("Single agent uses one writer. TRIP uses a Manager and a team. Project setup checks the exact model, effort and permissions for each role.")
        facts("Eligible roles can start in a separate workspace from a saved commit without a paid test. Original folder uses your working files and requires separate verification. Starting a task or approving a live test can use provider credits.")
        ForEach(providerIDs, id: \.self) { provider in
            ProviderRow(model: model, provider: provider)
        }
        Divider()
        if inspections.compatibility["expired"].flag || inspections.compatibility["problem"].present {
            Text("Compatibility information needs attention. Open Compatibility updates below.")
                .foregroundColor(studio.colors.warning)
        }
        StudioDisclosure("Compatibility updates") {
            CompatibilityUpdates(model: model, status: $inspections.compatibility) {
                inspections.invalidateChecks()
                model.refresh()
            }.id(model.identity?.incarnation)
        }
        StudioDisclosure("Compare CLI versions") {
            let installations = providerIDs.compactMap { inspections.results[$0]?.installation }
            ProviderUpgrade(installations: installations, state: model.state)
        }
    }
}

func matchesLocalPreview(_ result: J, _ values: [J], trip: Bool) -> Bool {
    let checks = result["checks"].items, installations = result["installations"].items
    let providers = Set(values.map { $0["provider"].text })
    guard !values.isEmpty, result["model_calls_required"] == 0, checks.count == values.count,
          installations.count == providers.count, Set(installations.map { $0["provider"].text }) == providers,
          installations.allSatisfy({ $0["ready"] == true || $0["ready"] == false }) else { return false }
    if trip && checks.contains(where: { $0.fields["trip_roles"] != nil }) {
        let selections = values.map(TicketRole.init)
        guard selections.allSatisfy(\.complete), Set(selections).count == selections.count else { return false }
        var seen = Set<Int>()
        return checks.allSatisfy { check in
            guard let ordinal = check["ordinal"].number, let index = Int(exactly: ordinal),
                  selections.indices.contains(index), seen.insert(index).inserted else { return false }
            return check["plan"] == "unavailable" && TicketRole(check) == selections[index]
        }
    }
    return checks.enumerated().allSatisfy { index, check in
        check["ordinal"].number == Int64(index) && check["plan"] == "unavailable" &&
            values[index].fields.allSatisfy { check[$0.key] == $0.value }
    }
}

@MainActor
func inspectSelections(_ selections: [J], model: DesktopModel, trip: Bool = false) async throws -> J {
    let request: J = ["kind": "provider_validation_preview", "selections": .array(selections)]
    let result = try await model.read("/api/operation", body: request)["result"]
    try Task.checkCancellation()
    guard matchesLocalPreview(result, selections, trip: trip) else { throw DesktopError.invalid }
    model.providerInspections.invalidateChangedTools(result["installations"].items)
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
func inspectWriterProbe(_ profile: J, model: DesktopModel, fullAccess: Bool, main: Bool = false) async throws -> WriterInspection {
    let (installation, check) = try await inspectSelection(profile, model: model)
    return try await writerInspection(installation, check: check, model: model, fullAccess: fullAccess, main: main)
}

@MainActor
func writerInspection(_ installation: J, check: J, model: DesktopModel, fullAccess: Bool, main: Bool) async throws -> WriterInspection {
    let version = installation["executable_version"].text
    let key = installation["writer_installation_key"].text
    let issue = try main ? mainCheckoutIssue(installation, check: check, single: true) : writerProbeIssue(installation, check: check)
    if let issue { return (version, key, issue) }
    if fullAccess, let issue = taskAccessProfileIssue(installation, single: true) { return (version, key, issue) }
    return (version, key, try await checkAgySignIn(installation, model: model))
}

func taskAccessProfileIssue(_ installation: J, single: Bool) -> String? {
    guard installation[single ? "writer_task_access" : "trip_task_access"] != true else { return nil }
    return taskAccessPromptIssue(installation)
}

func taskAccessPromptIssue(_ installation: J) -> String {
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
func preflightTripProbe(_ probe: TripSessionProbe?, model: DesktopModel, submit: @escaping () -> Void) {
    guard let probe else {
        model.showError("Couldn’t confirm the session’s role, folder or access. Refresh and review the task.")
        return
    }
    let project = model.projectID, revision = model.state["revision"], identity = model.identity, page = model.page
    Task {
        do {
            let local = try await RuntimeInspection.inspect([probe.profile], model: model)
            if let reason = probe.issue(in: local) {
                model.showError(probe.role.roleTitle + " · " + reason)
                return
            }
            guard project == model.projectID, revision == model.state["revision"],
                  identity == model.identity, page == model.page else { throw DesktopError.stale }
            submit()
        } catch is CancellationError {
            return
        } catch {
            model.showError("Could not check the role’s CLI. " + error.localizedDescription)
        }
    }
}

@MainActor
func preflightTripResume(_ profile: J, model: DesktopModel, expectedVersion: String, submit: @escaping (String) -> Void) {
    guard !expectedVersion.isEmpty else {
        preflightTripProbe(TripSessionProbe(unversionedLaunch: profile), model: model) { submit("") }
        return
    }
    submit("Argus Prime checks the original \(expectedVersion) installation before resuming. If its files changed, review recovery options in Watch.")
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
    if let issue = tripVersionIssue(installation, expectedVersion: expectedVersion) { return issue }
    return try profileIssue(installation, check: check, mode: "trip")
}

func tripVersionIssue(_ installation: J, expectedVersion: String) -> String? {
    let version = installation["executable_version"].text
    if !expectedVersion.isEmpty && version != expectedVersion {
        return "Prepared with \(expectedVersion). The service now sees \(version). Return to Project setup and check the team again."
    }
    return nil
}

func mainCheckoutIssue(_ installation: J, check: J, single: Bool) throws -> String? {
    let mode = single ? "writer" : "trip"
    if let issue = try versionIssue(installation, mode: mode) { return issue }
    if installation[mode + "_requires_worktree"].flag {
        return separateWorkspaceIssue(installation, single: single)
    }
    return try profileIssue(installation, check: check, mode: mode)
}

func separateWorkspaceIssue(_ installation: J, single: Bool) -> String {
    let provider = providerName(installation["provider"].text)
    let feature = single ? "Single agent" : "TRIP"
    return "Argus Prime can’t verify original folder access for \(provider) \(installation["executable_version"].text) in \(feature). Choose a different agent or Separate workspace."
}

private func versionIssue(_ installation: J, mode: String) throws -> String? {
    let version = installation["executable_version"].text
    if version.trimmed.isEmpty { return "Check the CLI installation in AI tools, then try again." }
    guard let reason = installation.fields[mode + "_unavailable_reason"] else { throw DesktopError.invalid }
    if !reason.text.trimmed.isEmpty { return reason.text }
    let isolated = installation[mode + "_requires_worktree"]
    guard reason.isNull, isolated == true || isolated == false,
          installation[mode + "_supported_versions"].items.contains(.string(version)) else {
        return "Check for compatibility updates in AI tools, then choose Check again. If \(version) is still unlisted, ask a maintainer to review it."
    }
    return nil
}

func settingsIssue(_ check: J, mode: String) -> String {
    settingsIssue(check, issue: check[mode + "_profile_issue"].text)
}

// Only shorten a mismatch when the service names the same settings as this app.
func settingsIssue(_ check: J, issue: String) -> String {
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
        return guidance.isEmpty ? "Check CLI sign-in, then choose Check again in AI tools." : guidance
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

func agyProbeIssue(_ installation: J, status: J, exactTripRole: Bool = false) -> String? {
    guard installation["provider"] == "agy", status["state"] == "installed",
          validAgyInspection(status), status["version"] == installation["executable_version"] else {
        return "The service couldn’t match the installed AGY version to this profile. Inspect the installation in AI tools."
    }
    let supported = exactTripRole
        ? status["version"] != "1.5.20" && status["runtime"] != "managed_sign_in_blocked_in_qualification"
        : status["runtime"] == "interactive_role_tools_observed"
    guard supported else {
        return "AGY \(status["version"].text) is unavailable for this check. Review supported versions in AI tools → Overview."
    }
    switch status["sign_in"].text {
    case "cli_available": return nil
    case "unchecked" where !exactTripRole: return nil
    case "authentication_required": return "Open agy in Terminal as the user running Argus Prime and sign in."
    default: return "Couldn’t confirm Antigravity sign-in. Open agy in Terminal with this Mac account."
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

    func checkedLocally(_ mode: String) -> Bool {
        installation["locally_checked_scopes"].items.contains {
            mode == "trip" ? $0.text.hasPrefix("trip:") : $0.text == mode
        }
    }

    var installationIssue: String {
        if installation["executable_path"].text.isEmpty {
            return "Argus Prime can’t find \(providerName(provider)). Check that the tool is installed for this Mac account, then check again. Sign-in hasn’t been checked."
        }
        return "Argus Prime found \(providerName(provider)) but couldn’t read its version. Check the installation, then check again."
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

    func modeIssue(_ mode: String, choice: ModelChoice) -> String? {
        guard !version.isEmpty else { return "Unavailable · Check the CLI installation." }
        do {
            if let reason = try versionIssue(installation, mode: mode) { return "Unavailable · " + reason }
        } catch {
            return "Compatibility unknown · Check for a service update."
        }
        guard let check = check(choice), let issue = check.fields[mode + "_profile_issue"] else {
            return "Check these settings locally."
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
        return nil
    }

    func modeStatus(_ mode: String, choice: ModelChoice) -> String {
        if let issue = modeIssue(mode, choice: choice) { return issue }
        let support = checkedLocally(mode) ? "Checked on this Mac" : "Listed version"
        return support + (installation[mode + "_requires_worktree"].flag ? " · Separate workspace only" : " · Original folder needs separate verification")
    }

    @ViewBuilder func modeDetails(_ choice: ModelChoice) -> some View {
        Text(verbatim: "Single agent · " + modeStatus("writer", choice: choice))
        Text(verbatim: "TRIP · " + modeStatus("trip", choice: choice))
        if let issue = managerTerminalIssue(installation) { Text(verbatim: issue) }
    }

    var firstUseSummary: String {
        var scopes = installation.mapsFirstUse("writer") ? ["Single agent"] : []
        let roles = setupRoles.filter { installation.mapsFirstUse("trip:" + $0) }
        scopes.append(contentsOf: roles.map { $0.roleTitle })
        if scopes.isEmpty {
            return "No first-use mapping reported. Check for compatibility updates. Unlisted versions need maintainer review."
        }
        return "First-use mappings for this installation · " + scopes.joined(separator: ", ")
    }

    func features(_ choice: ModelChoice) -> String {
        var supported = [String]()
        if modeIssue("writer", choice: choice) == nil { supported.append("Single agent") }
        if modeIssue("trip", choice: choice) == nil {
            supported.append(managerTerminalIssue(installation) == nil ? "TRIP" : "TRIP workers only")
        }
        if supported.isEmpty { return "No compatible features confirmed. See Details." }
        return supported.joined(separator: " · ")
    }

    var signedIn: Bool {
        if provider == "agy" { return agy["sign_in"] == "cli_available" }
        return installation["authentication"] == "cli_available" ||
            (provider == "codex" && installation["authentication"].oneOf("chatgpt_free", "chatgpt_plus", "chatgpt_pro"))
    }

    var localInstallationReady: Bool {
        // AGY reports sign-in and runtime separately from the general preview.
        if provider == "agy" { return agyProbeIssue(installation, status: agy) == nil }
        return installation["ready"].flag
    }
}

@MainActor
private struct ProviderRow: View {
    @ObservedObject var model: DesktopModel
    @Environment(\.studio) private var studio
    @EnvironmentObject private var inspections: ProviderInspections
    let provider: String

    private var cliHelp: String {
        switch provider {
        case "codex": return "Sign in through the codex CLI on this Mac. Check the current account with codex login status in Terminal."
        case "claude": return "Sign in through the claude CLI on this Mac. Claude Chat uses that sign-in separately from task checks. Sending a message may use credits or quota."
        case "agy": return "Open the agy CLI in Terminal to sign in on this Mac. Checking Gemini quota may contact Google. A quota reading alone doesn’t verify a task role."
        default: return "Use the tool’s normal CLI sign-in on this Mac."
        }
    }

    var body: some View {
        let choice = ModelChoice(provider: provider)
        let name = providerName(provider)
        let item = inspections.results[provider]
        let current = inspections.checking.contains(provider)
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack(spacing: studio.gap) {
                Image(systemName: "cpu").font(.title2).foregroundColor(.accentColor)
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    HStack {
                        Text(verbatim: name).font(.headline).accessibilityAddTraits(.isHeader)
                        if let item, item.signedIn && !item.version.isEmpty {
                            StudioBadge("Signed in", .success)
                        }
                    }
                    if let item {
                        if item.version.isEmpty {
                            Text(verbatim: item.installationIssue).foregroundColor(studio.colors.warning)
                        } else {
                            facts("Installed · " + item.version)
                            if !item.signedIn { Text(verbatim: item.signIn).foregroundColor(studio.colors.warning) }
                            Text(verbatim: item.features(choice))
                        }
                    } else if let previous = inspections.previous[provider] {
                        facts("Needs a new check. Last checked " + previous.checked.formatted(date: .abbreviated, time: .shortened))
                    } else if !current && inspections.failures[provider] == nil {
                        facts("Check installation, sign-in and supported features.")
                    }
                }.fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
                Button(current ? "Checking…" : item == nil && inspections.previous[provider] == nil ? "Check locally" : "Check again") {
                    inspections.check([choice], model: model)
                }.desktopAction(.secondary)
                    .disabled(model.readOnly || current)
                    .accessibilityLabel("Check " + name + " locally")
                    .help("Checks this Mac without starting a model session.")
            }
            facts(cliHelp)
            if let item, !item.version.isEmpty {
                item.modeDetails(choice)
                if model.state.providerRow(.string(provider))["manager_limit"] == 0 {
                    facts("Workers only under Task limits. New Managers must wait.")
                }
            }
            if let error = inspections.failures[provider] {
                Text(verbatim: error).foregroundColor(studio.colors.bad).fixedSize(horizontal: false, vertical: true)
            }
            if let item {
                StudioDisclosure("Details · Checked " + item.checked.formatted(date: .abbreviated, time: .shortened)) {
                    InstallationFacts(item: item, choice: choice)
                }
            }
        }.studioCard()
    }
}

private struct InstallationFacts: View {
    @Environment(\.studio) private var studio
    let item: ProviderObservation
    let choice: ModelChoice

    var body: some View {
        let installation = item.installation
        VStack(alignment: .leading, spacing: studio.rowGap) {
            if item.version.isEmpty {
                Text(verbatim: item.installationIssue).foregroundColor(studio.colors.warning)
                facts("Last checked " + item.checked.formatted(date: .abbreviated, time: .standard))
            } else {
                Text(verbatim: "Installed · " + item.version)
                Text(verbatim: item.signIn)
                facts("Local settings · \(choice.model.trimmed) · \(choice.effort.trimmed.readable) effort")
                facts(item.firstUseSummary)
                if installation["writer_requires_worktree"].flag || installation["trip_requires_worktree"].flag {
                    facts("Separate workspaces start from a saved commit. Only edits selected in Workspace setup are included. Original files stay unchanged.")
                }
            }
            if item.agy["runtime"] == "interactive_role_tools_observed" {
                facts("If AGY needs its tools, open the session and enter /mcp. Close the panel when the tools appear, then choose Finish typing.")
            }
            StudioDisclosure("Supported versions by feature") {
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    facts("Single agent · " + versions("writer"))
                    facts("TRIP · " + versions("trip"))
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

enum GeminiQuota {
    static func details(_ item: J) -> [String] {
        if item["gemini_quota_status"] == "unsupported" {
            return ["This version does not support quota checks in Argus Prime. Check usage in the AGY CLI."]
        }
        if item["gemini_quota_status"] == "unchecked" {
            return ["Gemini quota was not checked. Check usage in the AGY CLI."]
        }
        guard item["sign_in"] == "cli_available" else { return [] }
        switch item["gemini_quota_status"].text {
        case "failed": return ["Gemini quota check failed. Check usage in the AGY CLI or choose Check again in AI tools."]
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
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @EnvironmentObject private var inspections: ProviderInspections

    var body: some View {
        let capacity = model.state["resources"]["capacity"]
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Text("Account usage").font(studio.title).accessibilityAddTraits(.isHeader)
                Spacer()
                Button("Compare usage in History") {
                    model.navigate(.history)
                    if model.page == .history {
                        model.historySection = .comparisons
                        model.history.entireProject = true
                    }
                }.desktopAction(.navigation)
            }
            HStack {
                let resume = model.state["instance_settings"]["auto_resume_eligible"]
                let setting = resume == true ? "On" : resume == false ? "Off" : "Unknown"
                facts("Resume interrupted sessions automatically · " + setting)
                Spacer()
                Button("Review restart settings") {
                    model.navigate(.diagnostics)
                    if model.page == .diagnostics { model.diagnosticSection = .restart }
                }.desktopAction(.navigation)
            }
            facts("Starting or resuming a session can use credits. One session may make several requests.")
            ForEach(providerIDs, id: \.self) { provider in
                Text(verbatim: providerName(provider)).font(.headline)
                if let item = inspections.results[provider] {
                    if let failure = inspections.failures[provider] { Text(verbatim: failure) }
                    if let checked = item.agy.fields["gemini_quota_checked_at"], checked.timestampDate != nil {
                        facts("Quota checked " + checked.localTime)
                    } else {
                        facts("Last local check · " + item.checked.formatted(date: .abbreviated, time: .shortened))
                    }
                    ForEach(item.quota, id: \.self) { line in facts(line) }
                } else {
                    facts(provider == "agy" ? "Usage unchecked. Check Antigravity in Overview." : "Quota unknown. Check usage in the provider CLI.")
                }
            }
            Divider()
            Text("Active work across all projects").font(.headline)
            facts("These limits control simultaneous work. They do not limit spending.")
            if capacity.isNull {
                Text("Capacity unavailable. Choose Refresh to check again.")
            } else {
                Text(verbatim: "Occupied globally · \(countText(capacity["occupied_global"])) of \(countText(capacity["global_processes"]))   ·   Reservations \(countText(capacity["issued_reservations"]))")
                ProviderCapacityRows(state: model.state)
                facts("Change session and Manager limits for all projects in Settings → Task limits.")
            }
        }.studioCard()
    }
}

struct ProviderCapacityRows: View {
    let state: J

    var body: some View {
        ForEach(providerIDs, id: \.self) { name in
            let row = state.providerRow(.string(name))
            Text(verbatim: row.isNull ? providerName(name) + " · Limits unavailable" : row.sessionUsage)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}

@MainActor
struct ProjectVerificationHistory: View {
    @ObservedObject var model: DesktopModel
    @StateObject private var pages = EvidencePages()

    private var runtimeChecks: [J]? {
        let active = model.state.activeTripSetup(for: model.project)
        let setupID = (active.isNull ? model.project["trip"] : active)["setup_operation_id"].text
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
                    Text("No Single agent checks yet. Choose Single agent in Project setup to get started.")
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
        let snapshot = model.state["revision"].text
        let project = model.project
        let revision = admission["profile_revision_id"].text
        let writer = execution["profiles"].items.first { $0["current_revision"].id == revision }
        let config = execution["configurations"].items.first { $0.id == admission["execution_config_revision_id"].text }
        let title = writer.map { $0["display_name"].text + " · " + modelSummary($0["current_revision"]) }
            ?? "Earlier agent settings"
        let settings = config.map { "Configuration \(countText($0["revision"]))" } ?? "Earlier configuration"
        return VStack(alignment: .leading, spacing: 3) {
            Text(verbatim: title + " · " + admission["state"].text.readable)
            facts(settings + " · " + admission["updated_at"].localTime)
            if admission["first_use_id"].present {
                facts("Local check for first use in a separate workspace. Real tasks can use credits.")
            }
            if admission["state_reason"].present { facts(admission["state_reason"].text) }
            if admission["state"] == "pending", let writer, let config {
                let task = writerProbeTask(model.state, project: project, admission: admission,
                                           writer: writer["current_revision"], config: config)
                if !task.isNull {
                    facts(writerTestStatus(task, project: project, state: model.state))
                    Button("View agent check") {
                        guard model.projectID == project.id else { return model.showError(DesktopError.stale.localizedDescription) }
                        model.openOverview(.decisions, revision: snapshot, project: project.id, task: task.id)
                    }.desktopAction(.navigation).disabled(model.readOnly || model.busy)
                } else {
                    facts("Return to Setup to check this agent.")
                }
            }
            StudioDisclosure("Details") {
                facts("Agent \(revision)\nConfiguration \(admission["execution_config_revision_id"].text)\nVerification \(admission.id)")
                if admission["first_use_id"].present { facts("First use " + admission["first_use_id"].text) }
            }
        }
    }

    @ViewBuilder private var tripChecks: some View {
        let checks: [J]? = runtimeChecks.map { pages.merged(with: $0, model: model) }
        let setup = model.state.activeTripSetup(for: model.project)
        let local = setupRoles.filter { setup.locallyCheckedRole($0) }
        Text("TRIP").font(.headline)
        if !local.isEmpty {
            StudioDisclosure("Local checks for first use · \(local.count) roles") {
                ForEach(local, id: \.self) { role in
                    let selected = setup.selection(role)
                    let profile = selected["profile"]
                    let version = selected["compatibility"]["observed_version"].text
                    Text(verbatim: role.roleTitle + " · " + modelSummary(profile))
                    facts("Version at local check · " + version + "\nFirst use " + selected["first_use_id"].text)
                    if let observed = model.providerInspections.results[profile["provider"].text],
                       !observed.version.isEmpty && observed.version != version {
                        Text("The installed version changed. Recheck this role in Project setup.")
                    }
                }
            }
        }
        if checks == nil {
            Text("Team checks are unavailable. Choose Refresh to try again.")
        } else if checks?.isEmpty == true && local.isEmpty {
            Text("No team checks yet. Choose TRIP in Project setup to get started.")
        }
        ForEach(checks ?? [], id: \.id) { check in
            let task = model.state["tasks"].items.first {
                $0["project_id"].text == model.projectID && $0["id"] == check["task_id"]
            }
            let context = check["task_id"].isNull ? "Project team" : task?["title"].text ?? "Task team"
            StudioDisclosure(context + " · " + check["updated_at"].localTime + " · " + verificationSummary(check)) {
                teamDetails(check["probes"].items)
            }
        }
        if model.state.fields["runtime_admissions"] != nil {
            if pages.failed || pages.stale(model) { Text("Verification history changed or couldn’t load. Refresh to try again.") }
            if !pages.current(model) || pages.remaining != 0 {
                Button(pages.current(model) && pages.remaining != nil ? "Show older runs" : "Show all verification runs") {
                    pages.more("verification", model: model)
                }.disabled(pages.loading)
            }
        }
    }

    private func verificationSummary(_ check: J) -> String {
        let summary = check["summary"]
        guard !summary.isNull else { return check["state"].text.readable }
        var parts = [summary["state"].text.readable, "\(countText(summary["passed"])) passed",
                     "\(countText(summary["failed"])) failed", "\(countText(summary["unused"])) unused"]
        if summary["superseded"].flag { parts.append("Superseded") }
        if summary["reason"].present { parts.append(String(summary["reason"].text.prefix(160))) }
        return parts.joined(separator: " · ")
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
                if let observed = model.providerInspections.results[profile["provider"].text],
                   !observed.version.isEmpty && observed.version != version {
                    Text("The installed version changed. Recheck this tool in Project setup.")
                }
            }
            if !probe["failure_reason"].text.isEmpty {
                StudioDisclosure("Check details") { facts(probe["failure_reason"].text) }
            }
        }
    }
}

@MainActor
struct UnresolvedChecks: View {
    @ObservedObject var model: DesktopModel

    var body: some View {
        let batches = model.state["provider_validation"]["batches"].items.filter { batch in
            batch["state"].oneOf("running", "cancel_requested") || batch["checks"].items.contains {
                $0["state"].oneOf("failed", "delivery_unknown")
            }
        }
        if !batches.isEmpty {
            StudioDisclosure("Earlier checks that need attention") {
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
        VStack(alignment: .leading, spacing: 8) {
            Text(verbatim: "\(item["state"].text.readable) · \(item["created_at"].localTime)").font(.headline)
            facts(item["model_calls_authorized"].flag ?
                "Originally authorized · \(countText(item["max_model_calls"])) new sessions. Each could use multiple paid requests." : "No new sessions authorized")
            ForEach(item["checks"].items, id: \.id) { check in
                checkRow(check)
            }
            if item["state"] == "cancel_requested" {
                facts("Stop requested. Waiting for the service to confirm the agents have stopped.")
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
            StudioDisclosure("Check group details") {
                facts("Batch \(item.id)\nRequest \(item["operation_id"].text)\nUpdated \(item["updated_at"].localTime)")
            }
        }.studioCard().onDisappear { lookup.reset() }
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
            facts("This check did not start. Review access in Project setup.")
        default: EmptyView()
        }
        if !check["proof_expires_at"].text.isEmpty {
            facts("Observed \(check["proof_observed_at"].localTime) · recorded expiry \(check["proof_expires_at"].localTime)")
        }
        if !check["reason"].text.isEmpty {
            StudioDisclosure("Check details") { facts(check["reason"].text) }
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
                model.showError("Couldn’t confirm which checks stopped. Refresh this check before continuing.")
                return
            }
            cancelled = result
        }
    }
}
