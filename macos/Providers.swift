import Foundation
import SwiftUI

@MainActor
struct ProvidersView: View {
    @ObservedObject var model: DesktopModel
    @StateObject private var agyStatus = ProviderLookup()

    var body: some View {
        ScrollViewReader { scroll in
            VStack(spacing: 0) {
                HStack {
                    if !model.ticketHasEdits {
                        Button("Single agent") { scroll.scrollTo("writer", anchor: .top) }
                        Button("Local inspection") { scroll.scrollTo("local", anchor: .top) }
                        Button("Capacity and history") { scroll.scrollTo("history", anchor: .top) }
                    }
                    Spacer()
                    Button("Refresh state") { model.refresh() }.disabled(model.refreshing)
                }.padding(12)
                Divider()
                ScrollView {
                    VStack(alignment: .leading, spacing: 18) {
                        projectSetup.id("writer")
                        if !model.ticketHasEdits {
                            Divider()
                            ProviderInspection(model: model, agyStatus: agyStatus).id("local")
                            Divider()
                            ProviderCapacity(model: model).id("history")
                            ValidationHistory(model: model)
                        }
                    }
                    .textFieldStyle(.roundedBorder)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(16)
                }
            }
        }
        .onDisappear { agyStatus.reset() }
        .onChange(of: model.identity) { _ in agyStatus.invalidate() }
        .onChange(of: model.state["revision"].text) { _ in agyStatus.invalidate() }
    }

    @ViewBuilder private var projectSetup: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("Single agent setup").font(.title2.bold())
                Spacer()
                if !model.ticketHasEdits {
                    Button("Projects and TRIP setup") { model.navigate(.projects) }
                }
            }
            if model.project.isNull {
                Text("Choose a project above to configure a writer, or add a repository in Projects.")
            } else if let scope = WriterScope(model) {
                WriterSetup(model: model, scope: scope, agyStatus: agyStatus).id(scope.project.id)
            } else {
                Text("The service did not return a usable setup for this project. Refresh state before editing.")
            }
        }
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
    var repositoryPath: Bool {
        let parts = split(separator: "/", omittingEmptySubsequences: false)
        return !isEmpty && utf8.count <= 512 && !contains("\\") && parts.first != ".git" &&
            !unicodeScalars.contains { $0.value < 32 || (127...159).contains($0.value) } &&
            parts.allSatisfy { !$0.isEmpty && $0 != "." && $0 != ".." }
    }
}

private func countText(_ value: J) -> String {
    guard let number = value.number, number >= 0 else { return "unknown" }
    return String(number)
}

private func providerName(_ name: String) -> String {
    name == "agy" ? "Antigravity (AGY)" : name.readable
}

private func modelSummary(_ item: J) -> String {
    "\(providerName(item["provider"].text)) · \(item["model"].text) · \(item["effort"].text)"
}

private func facts(_ text: String) -> some View {
    Text(verbatim: text).font(.callout).foregroundColor(.secondary).textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
}

private func multiline(_ label: String, _ value: Binding<String>) -> some View {
    VStack(alignment: .leading, spacing: 4) {
        Text(verbatim: label)
        TextEditor(text: value).font(.body).frame(minHeight: 62, idealHeight: 76)
            .border(Color.secondary.opacity(0.4)).accessibilityLabel(Text(verbatim: label))
    }
}

private struct WriterScope {
    let project, execution: J
    let revision: String
    var configs: [J] { execution["configurations"].items }
    var profiles: [J] { execution["profiles"].items }
    var latest: J { configs.first ?? .null }

    @MainActor init?(_ model: DesktopModel) {
        let rows = model.state["workflow_execution"].items.filter { $0["project_id"].text == model.projectID }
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
        project = model.project
        execution = row
        revision = model.state["revision"].text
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

    @MainActor func submit(_ model: DesktopModel, _ fields: J, _ title: String, _ detail: String,
                           saved: @escaping (J) -> Void = { _ in }) {
        guard model.page == .providers, model.project == project, model.state["revision"].text == revision,
              WriterScope(model)?.execution == execution else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        var command = fields
        command["project_id"] = .string(project.id)
        command["operation_id"] = .string(UUID().uuidString)
        let request: J = ["kind": "workflow", "command": command]
        let destination = project["display_name"].text + "\n" + project["repository_path"].text
        model.submit("/api/operation", body: request, confirm: title, detail: destination + "\n\n" + detail) { reply in
            let receipt = reply["result"]
            guard Self.matches(request["command"], receipt) else {
                model.showError("The receipt did not identify the expected change. Refresh and inspect this project before trying again.")
                return
            }
            saved(receipt)
        }
    }

    private static func matches(_ command: J, _ result: J) -> Bool {
        let kind = result["entity_kind"], state = result["state"], detail = result["detail"]
        guard result["operation_id"] == command["operation_id"], !result["entity_id"].text.isEmpty else { return false }
        switch command["kind"].text {
        case "save_execution_configuration":
            guard let version = result["version"].number, version > 0 else { return false }
            return kind == "execution_configuration" && state == "saved" && !detail["content_hash"].text.isEmpty &&
                version - 1 == command["expected_revision"].number
        case "save_agent_profile":
            guard kind == "agent_profile", !detail["profile_revision_id"].text.isEmpty,
                  let version = result["version"].number, version > 0 else { return false }
            if command["profile_id"].isNull { return state == "created" && version == 1 }
            return result["entity_id"] == command["profile_id"] && (state == "renamed" || state == "revised") &&
                version - 1 == command["expected_version"].number
        case "prepare_profile_admission":
            return kind == "profile_admission" && result.fields["version"] == J.null &&
                (command["replace_admission_id"].isNull ? (state == "pending" || state == "activated") :
                    state == "pending" && result["entity_id"] != command["replace_admission_id"])
        case "probe_profile_admission", "activate_profile_admission":
            guard kind == "profile_admission", result["entity_id"] == command["admission_id"],
                  result.fields["version"] == J.null else { return false }
            if command["kind"] == "activate_profile_admission" { return state == "activated" }
            return state == "probe_queued" && !detail["probe_task_id"].text.isEmpty
        default: return false
        }
    }
}

@MainActor
private struct WriterSetup: View {
    @ObservedObject var model: DesktopModel
    let scope: WriterScope
    let agyStatus: ProviderLookup
    @State private var configID: String
    @State private var profileRevisionID = ""
    @State private var search = ""
    @State private var configuration: ConfigurationDraft?
    @State private var profileDraft: ProfileDraft?

    init(model: DesktopModel, scope: WriterScope, agyStatus: ProviderLookup) {
        self.model = model
        self.scope = scope
        self.agyStatus = agyStatus
        _configID = State(initialValue: scope.latest.id)
    }

    private var config: J { scope.configs.first { $0.id == configID } ?? .null }
    private var profile: J {
        scope.profiles.first { !profileRevisionID.isEmpty && $0["current_revision"].id == profileRevisionID } ?? .null
    }
    private var editing: Bool { configuration != nil || profileDraft != nil }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(verbatim: scope.project["display_name"].text).font(.headline)
            facts(scope.project["repository_path"].text)
            HStack {
                Text(verbatim: "Default for new tasks · " + defaultName)
                Text(scope.project["queue_paused"].flag ? "Automatic start off" : "Automatic start on")
                Spacer()
                if !model.ticketHasEdits {
                    Button("Defaults and automatic start in Tickets") { model.navigate(.tickets) }
                }
            }
            facts("A single agent uses one writer to work on a ticket. Choose a configuration and writer, then verify them together.")
            GroupBox("Execution configuration") {
                VStack(alignment: .leading, spacing: 8) {
                    configurationSelection.disabled(editing)
                    if let draft = configuration {
                        ConfigurationEditor(model: model, scope: scope, draft: draft) { id in
                            if let id { configID = id }
                            configuration = nil
                        }
                    }
                }.frame(maxWidth: .infinity, alignment: .leading).padding(6)
            }
            GroupBox("Writer profiles") {
                VStack(alignment: .leading, spacing: 10) {
                    profileSelection.disabled(editing)
                    if let draft = profileDraft {
                        ProfileEditor(model: model, scope: scope, draft: draft) { id in
                            if let id {
                                profileRevisionID = id
                                search = ""
                            }
                            profileDraft = nil
                        }
                    } else if !profile.isNull && configuration == nil {
                        selectedProfile
                    }
                }.frame(maxWidth: .infinity, alignment: .leading).padding(6)
            }
        }
    }

    private var defaultName: String {
        if scope.execution["default_family"] == "trip" { return "TRIP" }
        guard scope.execution["default_family"] == "single_agent" else { return "Unknown" }
        let preset = scope.execution["default_preset"].text
        return preset == "single_agent" ? "Single agent" : preset.readable + " (historical)"
    }

    @ViewBuilder private var configurationSelection: some View {
        if scope.configs.isEmpty {
            Text("No configuration saved.")
        } else {
            Picker("Use for verification", selection: $configID) {
                if config.isNull { Text("Choose a revision").tag(configID) }
                ForEach(scope.configs, id: \.id) { item in
                    Text(verbatim: "Revision \(countText(item["revision"])) · \(item["approved_at"].localTime)" +
                         (item.id == scope.latest.id ? " · latest" : "")).tag(item.id)
                }
            }
            if config.isNull {
                Text("The selected revision is unavailable. Choose a revision from the latest ten.")
            } else {
                let content = config["configuration"]
                facts("\(content["testing_coverage"].text.readable) testing · \(content["guidance"].items.count) guidance files · \(config["checks"].items.count) checks")
                DisclosureGroup("Review configuration") {
                    VStack(alignment: .leading, spacing: 6) {
                        facts("Registered commit \(content["base_revision"].text)\nConfiguration \(config.id)\nContent hash \(config["content_hash"].text)")
                        Text(verbatim: content["documentation_policy"].text).textSelection(.enabled)
                        ForEach(content["guidance"].items.indices, id: \.self) { index in
                            let file = content["guidance"].items[index]
                            facts(file["path"].text + " · " + file["sha256"].text)
                        }
                        ForEach(config["checks"].items, id: \.id) { check in
                            facts(checkSummary(check))
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }
        Button(scope.latest.isNull ? "Create configuration" : "New revision from latest") {
            configuration = ConfigurationDraft(scope)
        }
    }

    private var visibleProfiles: [J] {
        scope.profiles.filter {
            search.trimmed.isEmpty || $0["current_revision"].id == profileRevisionID ||
                ($0["display_name"].text + " " + modelSummary($0["current_revision"])).localizedCaseInsensitiveContains(search.trimmed)
        }
    }

    @ViewBuilder private var profileSelection: some View {
        if scope.profiles.isEmpty {
            Text("No writer profiles saved.")
        } else {
            if scope.profiles.count > 5 {
                TextField("Find a profile by name, provider or model", text: $search)
            }
            Picker("Profile", selection: $profileRevisionID) {
                Text("Choose a profile").tag("")
                if !profileRevisionID.isEmpty && profile.isNull {
                    Text("Revision unavailable · choose again").tag(profileRevisionID)
                }
                ForEach(visibleProfiles, id: \.id) { item in
                    let current = item["current_revision"]
                    if current.id.isEmpty {
                        Text(verbatim: item["display_name"].text + " · no current revision").disabled(true)
                    } else {
                        Text(verbatim: item["display_name"].text + " · " + modelSummary(current)).tag(current.id)
                    }
                }
            }
        }
        Button("Add writer profile") { profileDraft = ProfileDraft(profile: .null) }
    }

    @ViewBuilder private var selectedProfile: some View {
        let writer = profile["current_revision"]
        if writer["purpose"] != "workspace_writer" {
            Text(verbatim: writer["purpose"].text.readable + " · Historical or unsupported purpose. Editing and admission are unavailable.")
        } else if writer["authority"] != "workspace_write" || writer["session_contract"] != "retained" ||
                    !["codex", "claude", "agy"].contains(writer["provider"].text) ||
                    (profile["version"].number ?? 0) < 1 || writer["profile_hash"].text.isEmpty ||
                    !ModelChoice(writer).valid || writer["instructions_hash"].text.isEmpty {
            Text("The service did not confirm a retained writer for this profile. Refresh or check Diagnostics.")
        } else {
            HStack {
                Text(verbatim: "Revision \(countText(writer["revision"])) · " + modelSummary(writer)).font(.headline)
                Spacer()
                Button("Edit writer") { profileDraft = ProfileDraft(profile: profile) }
            }
            facts("A retained writer can edit files in its authorized workspace. Main checkout needs separate permission on the ticket.")
            facts(writerRequirements(writer["provider"].text))
            DisclosureGroup("Profile details") {
                facts("Profile \(profile.id) · version \(countText(profile["version"]))\nRevision \(writer.id)\nProfile hash \(writer["profile_hash"].text)\nPolicy \(writer["policy_id"].text) · \(writer["policy_hash"].text)\nAdapter \(writer["adapter_hash"].text)")
            }
            LocalPreview(model: model, selections: [ModelChoice(writer)], title: "Inspect this installation")
                .id(writer.id)
            if writer["provider"] == "agy" {
                AgyInspection(model: model, lookup: agyStatus)
            }
            if config.isNull {
                Text("Save or select a configuration to verify this writer.")
            } else {
                AdmissionPanel(model: model, scope: scope, writer: writer, config: config)
                    .id([writer.id, config.id])
            }
        }
    }
}

private struct CheckLine: Identifiable, Equatable {
    let id = UUID()
    var text: String
}

private struct CheckDraft: Identifiable, Equatable {
    let id = UUID()
    var name, description, command, program, shell, folder, timeout: String
    var arguments, acceptance, inputs: [CheckLine]

    init(_ check: J = .null) {
        name = check["check_key"].text
        description = check["original_text"].text
        command = check.isNull ? "exact_argv" : check["command_kind"].text
        program = check["executable"].text
        shell = check["shell_command"].text
        folder = check.isNull ? "." : check["cwd"].text
        timeout = check.isNull ? "600" : countText(check["timeout_seconds"])
        arguments = check["arguments"].items.map { CheckLine(text: $0.text) }
        acceptance = check["acceptance_rows"].items.map { CheckLine(text: $0.text) }
        inputs = check["relevant_inputs"].items.map { CheckLine(text: $0.text) }
    }

    var issue: String? {
        if name.trimmed.range(of: "^[a-z0-9_-]{1,64}$", options: .regularExpression) == nil {
            return "Use 1–64 lowercase letters, digits, hyphens or underscores for the check name."
        }
        if !(1...4096).contains(description.trimmed.utf8.count) { return "Describe the check in 1–4,096 bytes." }
        if command == "exact_shell" {
            if shell.trimmed.isEmpty { return "Enter the exact shell command." }
        } else if command != "exact_argv" || program.trimmed.isEmpty || arguments.count > 64 {
            return "Enter a program and up to 64 arguments."
        }
        if folder.trimmed != "." && !folder.trimmed.repositoryPath { return "Use a repository folder or . for the root." }
        if !(1...3600).contains(Int64(timeout.trimmed) ?? 0) { return "Set a time limit from 1 to 3,600 seconds." }
        for list in [acceptance, inputs] {
            if list.count > 64 || list.contains(where: { $0.text.trimmed.isEmpty || $0.text.utf8.count > 2048 }) {
                return "Use up to 64 nonempty entries of at most 2,048 bytes per list."
            }
        }
        return nil
    }

    var payload: J {
        let argv = command == "exact_argv"
        return [
            "check_key": .string(name.trimmed), "original_text": .string(description.trimmed),
            "command_kind": .string(command), "cwd": .string(folder.trimmed),
            "timeout_seconds": .int(Int64(timeout.trimmed) ?? 0),
            "executable": argv ? .string(program) : .null, "shell_command": argv ? .null : .string(shell),
            "arguments": .array(argv ? arguments.map { .string($0.text) } : []),
            "acceptance_rows": .array(acceptance.map { .string($0.text) }),
            "relevant_inputs": .array(inputs.map { .string($0.text) })
        ]
    }
}

private func checkSummary(_ check: J) -> String {
    var lines = ["\(check["check_key"].text) · \(check["original_text"].text)",
                 "Folder \(check["cwd"].text) · \(countText(check["timeout_seconds"])) seconds"]
    if check["command_kind"] == "exact_argv" {
        lines.append("Program ‹\(check["executable"].text)›")
    } else {
        lines.append("Shell command ‹\(check["shell_command"].text)›")
    }
    for (key, label) in [("arguments", "Argument"), ("acceptance_rows", "Criterion"), ("relevant_inputs", "Input")] {
        for (index, item) in check[key].items.enumerated() {
            lines.append("\(label) \(index + 1) ‹\(item.text)›")
        }
    }
    return lines.joined(separator: "\n")
}

private struct CheckEditor: View {
    @Binding var check: CheckDraft

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            TextField("Check name", text: $check.name)
            TextField("What this check verifies", text: $check.description)
            Picker("Command form", selection: $check.command) {
                Text("Program and arguments").tag("exact_argv")
                Text("One shell command").tag("exact_shell")
            }
            if check.command == "exact_shell" {
                multiline("Exact shell command", $check.shell)
            } else {
                TextField("Exact program", text: $check.program)
                entries("argument", $check.arguments)
            }
            HStack {
                Text("Folder")
                TextField("Repository-relative folder", text: $check.folder)
                Text("Time limit in seconds")
                TextField("Seconds", text: $check.timeout).frame(width: 80)
            }
            DisclosureGroup("Acceptance criteria (\(check.acceptance.count)) and inputs (\(check.inputs.count))") {
                entries("criterion", $check.acceptance)
                entries("input", $check.inputs)
            }
            if let issue = check.issue { Text(verbatim: issue).foregroundColor(.orange) }
        }
    }

    @ViewBuilder private func entries(_ label: String, _ list: Binding<[CheckLine]>) -> some View {
        ForEach(list) { $line in
            let id = line.id
            HStack {
                TextField(label.capitalized, text: $line.text)
                Button("Remove \(label)") { list.wrappedValue.removeAll { $0.id == id } }
            }
        }
        Button("Add \(label)") { list.wrappedValue.append(CheckLine(text: "")) }
            .disabled(list.wrappedValue.count >= 64)
    }
}

private struct ConfigurationDraft: Equatable {
    let base, project: J
    var guidance, coverage, policy: String
    var checks: [CheckDraft]

    init(_ scope: WriterScope) {
        base = scope.latest
        project = scope.project
        let content = scope.latest["configuration"]
        guidance = content["guidance"].items.map { $0["path"].text }.joined(separator: "\n")
        coverage = scope.latest.isNull ? "moderate" : content["testing_coverage"].text
        policy = content["documentation_policy"].text
        checks = scope.latest["checks"].items.map { CheckDraft($0) }
    }

    var paths: [String] { guidance.components(separatedBy: "\n").map(\.trimmed).filter { !$0.isEmpty } }
    var revision: J { base.isNull ? 0 : base["revision"] }
    var issue: String? {
        if !(1...4096).contains(policy.trimmed.utf8.count) { return "Enter a documentation policy of 1–4,096 bytes." }
        if paths.count > 32 || paths.contains(where: { !$0.repositoryPath }) || Set(paths).count != paths.count {
            return "Use up to 32 distinct repository-relative paths, each up to 512 bytes. Omit .git and parent directories."
        }
        if !["minimal", "moderate", "extensive"].contains(coverage) { return "Choose testing coverage." }
        if checks.count > 32 || checks.contains(where: { $0.issue != nil }) { return "Review the checks above." }
        if Set(checks.map { $0.name.trimmed }).count != checks.count { return "Give each check a different name." }
        return nil
    }
}

@MainActor
private struct ConfigurationEditor: View {
    @ObservedObject var model: DesktopModel
    let scope: WriterScope
    @State var draft: ConfigurationDraft
    @State private var original: ConfigurationDraft?
    let finish: (String?) -> Void

    private var stale: Bool {
        draft.base != scope.latest || draft.project["base_revision"] != scope.project["base_revision"] ||
            draft.project["repository_identity"] != scope.project["repository_identity"] ||
            draft.project["repository_path"] != scope.project["repository_path"]
    }

    var body: some View {
        Divider()
        Text(draft.base.isNull ? "First configuration" : "Editing from revision \(countText(draft.revision))").font(.headline)
        facts("Guidance comes from committed regular files at the registered commit, up to 256 KiB each. Saving creates a revision. Existing tickets and admissions keep their selection.")
        if stale {
            Text("The repository or latest configuration changed. Copy any edits you need before reloading.").foregroundColor(.orange)
            Button("Discard edits and load latest configuration") {
                guard model.canDiscardEdits() else { return }
                draft = ConfigurationDraft(scope)
                original = draft
            }
        }
        multiline("Guidance files · one repository-relative path per line", $draft.guidance)
        Picker("Testing coverage", selection: $draft.coverage) {
            Text("Minimal").tag("minimal")
            Text("Moderate").tag("moderate")
            Text("Extensive").tag("extensive")
        }
        multiline("Documentation policy", $draft.policy)
        checkEditors
        if let issue = draft.issue { facts(issue) }
        HStack {
            Button("Save configuration revision…") { save() }
                .disabled(stale || draft.issue != nil || model.pending != nil)
            Button("Discard configuration edits") { if model.canDiscardEdits() { finish(nil) } }
        }
        .onAppear { if original == nil { original = draft } }
        .protectEdits(model, name: "configuration", when: original != nil && draft != original)
    }

    @ViewBuilder private var checkEditors: some View {
        ForEach($draft.checks) { $check in
            let id = check.id
            GroupBox {
                VStack(alignment: .leading) {
                    CheckEditor(check: $check)
                    Button("Remove check") { draft.checks.removeAll { $0.id == id } }
                        .accessibilityLabel("Remove check \(check.name)")
                }.padding(4)
            }
        }
        Button("Add check") { draft.checks.append(CheckDraft()) }.disabled(draft.checks.count >= 32)
    }

    private func save() {
        guard !stale, draft.issue == nil else { return }
        let checks = draft.checks.map(\.payload)
        let content: J = [
            "guidance_paths": .array(draft.paths.map { .string($0) }), "testing_coverage": .string(draft.coverage),
            "documentation_policy": .string(draft.policy.trimmed), "checks": .array(checks)
        ]
        let details = [
            "Approve a new configuration based on revision \(countText(draft.revision)). This runs no checks.",
            "Registered commit \(scope.project["base_revision"].text)",
            "Guidance files\n" + (draft.paths.isEmpty ? "None" : draft.paths.joined(separator: "\n")),
            "Testing coverage · \(draft.coverage)\nDocumentation policy\n\(draft.policy.trimmed)",
            "Checks · \(checks.count)"
        ] + checks.map(checkSummary)
        scope.submit(model, ["kind": "save_execution_configuration", "expected_revision": draft.revision,
                             "configuration": content], "Save configuration revision", details.joined(separator: "\n\n")) {
            finish($0["entity_id"].text)
        }
    }
}

func recommendedAgentModel(_ provider: String) -> String? {
    switch provider {
    case "codex": return "gpt-6.3-astra"
    case "claude": return "claude-opus-5-5"
    case "agy": return "gemini-4-neon-high"
    default: return nil
    }
}

private struct ModelChoice: Hashable {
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

private func writerRequirements(_ provider: String) -> String {
    guard let model = recommendedAgentModel(provider) else { return "This writer isn’t supported." }
    return "For the latest tested \(providerName(provider)) version, use \(model) at High effort in an isolated worktree."
}

private struct ProfileDraft: Equatable {
    let original: J
    var name: String
    var choice: ModelChoice
    var instructions = ""
    var clearInstructions = false

    init(profile: J) {
        original = profile
        name = profile["display_name"].text
        choice = profile.isNull ? ModelChoice(provider: "codex") : ModelChoice(profile["current_revision"])
    }

    var clearing: Bool {
        !original.isNull && instructions.isEmpty &&
            original["current_revision"]["instructions_hash"].text != desktopDigest("")
    }

    var valid: Bool {
        (1...120).contains(name.trimmed.unicodeScalars.count) && choice.valid &&
            instructions.utf8.count <= 32 * 1024 && (!clearing || clearInstructions)
    }
}

@MainActor
private struct ProfileEditor: View {
    @ObservedObject var model: DesktopModel
    let scope: WriterScope
    @State var draft: ProfileDraft
    let finish: (String?) -> Void
    @State private var needsReview = false

    private var stale: Bool {
        !draft.original.isNull && !scope.profiles.contains(draft.original)
    }

    var body: some View {
        Divider()
        Text(draft.original.isNull ? "New writer" : "Edit writer").font(.headline)
        TextField("Profile name · up to 120 characters", text: $draft.name)
        ModelFields(model: model, choice: $draft.choice, writer: true)
        facts(writerRequirements(draft.choice.provider))
        instructions
        if stale { Text("This profile changed. Copy any edits, discard the draft and reopen the profile.").foregroundColor(.orange) }
        if needsReview {
            Text("Check the earlier profile creation before creating another. Use the saved request to resend the same operation if needed.")
            if model.pending == nil {
                Button("I checked the profiles and still want a new one") { needsReview = false }
            }
        }
        HStack {
            Button("Save writer profile…") { save() }
                .disabled(!draft.valid || stale || needsReview || model.pending != nil)
            Button("Discard profile edits") { if model.canDiscardEdits() { finish(nil) } }
        }
        .protectEdits(model, name: "writer profile", value: draft)
        .onAppear { checkPending() }
        .onChange(of: model.busy) { busy in if !busy { checkPending() } }
    }

    @ViewBuilder private var instructions: some View {
        facts("The writer keeps a conversation and may edit its authorized workspace. Use your provider CLI to sign in. Keep credentials out of instructions.")
        multiline("Writer instructions · \(draft.instructions.utf8.count) of 32,768 bytes", $draft.instructions)
            .onChange(of: draft.instructions) { _ in draft.clearInstructions = false }
        if !draft.original.isNull {
            facts("Saved instructions are hidden. Enter the complete instructions again. Changing them, the provider, model or effort creates a revision that needs its own admission.")
            if draft.clearing {
                Toggle("Clear the saved instructions on this revision", isOn: $draft.clearInstructions)
            } else if desktopDigest(draft.instructions) == draft.original["current_revision"]["instructions_hash"].text {
                facts("The instructions match the saved revision.")
            }
        }
    }

    private func checkPending() {
        guard draft.original.isNull, let pending = model.pending, pending.projectID == scope.project.id,
              let command = pending.request?.body?["command"], command["kind"] == "save_agent_profile",
              command["profile_id"].isNull else { return }
        needsReview = true
    }

    private func save() {
        guard draft.valid, !stale, !needsReview else { return }
        var input = draft.choice.payload
        input["display_name"] = .string(draft.name.trimmed)
        input["instructions_text"] = .string(draft.instructions)
        let command: J = ["kind": "save_agent_profile", "profile": input, "profile_id": draft.original["id"],
                          "expected_version": draft.original["version"]]
        let change = draft.original.isNull ? "Create a retained workspace writer" :
            "Edit writer \(draft.original.id) at version \(countText(draft.original["version"]))"
        let detail = "\(change)\n\(draft.name.trimmed) · \(modelSummary(input))\n\nInstructions\n" +
            (draft.instructions.isEmpty ? "None" : draft.instructions) +
            "\n\nSaving does not run the writer. New revisions require separate verification and activation."
        scope.submit(model, command, "Save writer profile", detail) { finish($0["detail"]["profile_revision_id"].text) }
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

    func invalidate() {
        guard loading || !result.isNull else { return }
        reset()
        failure = "The workspace changed. Run the inspection again for current results."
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
private struct ModelFields: View {
    @ObservedObject var model: DesktopModel
    @Binding var choice: ModelChoice
    let writer: Bool
    @StateObject private var lookup = ProviderLookup()

    private var known: [String] {
        let profiles = model.state["workflow_execution"].items.flatMap { $0["profiles"].items.map { $0["current_revision"] } }
        let entries = (profiles + model.state["provider_validation"]["proofs"].items)
            .filter { $0["provider"].text == choice.provider }.map { $0["model"].text }.filter(\.providerWord)
        return Set(entries).sorted()
    }

    private var catalog: J { lookup.result["provider"].text == choice.provider ? lookup.result : .null }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Picker("Provider", selection: Binding(get: { choice.provider }, set: { provider in
                    if provider != choice.provider { choice = ModelChoice(provider: provider) }
                })) {
                    Text("Codex").tag("codex")
                    Text("Claude").tag("claude")
                    if writer { Text("Antigravity (AGY)").tag("agy") }
                }.frame(maxWidth: 210)
                TextField("Exact model ID", text: $choice.model)
                    .accessibilityLabel("\(providerName(choice.provider)) exact model ID")
                Picker("Effort", selection: $choice.effort) {
                    ForEach(efforts, id: \.self) { effort in Text(verbatim: effort.readable).tag(effort) }
                }.frame(maxWidth: 150)
            }
            let recommended = ModelChoice(provider: choice.provider)
            if choice != recommended, !recommended.model.isEmpty {
                Button(choice.model == recommended.model ? "Use High effort" : "Use \(recommended.model) at High effort") {
                    choice = recommended
                }
            }
            suggestions
            if !choice.model.trimmed.isEmpty && !choice.valid {
                Text("Use plain model and effort IDs of up to 128 bytes. Use letters, digits or . _ - : / [ ] and no leading hyphen.")
            }
        }
        .onChange(of: choice.provider) { _ in lookup.reset() }
        .onDisappear { lookup.reset() }
    }

    private var efforts: [String] {
        let values = ["low", "medium", "high", "xhigh", "max", "ultra"]
        return values.contains(choice.effort) ? values : [choice.effort] + values
    }

    @ViewBuilder private var suggestions: some View {
        let existing = known
        let entries = catalog["models"].items
        HStack {
            Button(lookup.loading ? "Reading catalog…" : "Refresh local suggestions") {
                let provider = choice.provider
                let path = desktopPath("/api/model-catalog", ["provider": provider])
                lookup.load(model, path) { value in
                    guard value["provider"].text == provider, value["advisory_only"].flag,
                          case .array(let models) = value["models"], models.count <= 100 else { return false }
                    if value["state"] == "unavailable" { return models.isEmpty }
                    return value["state"] == "available" && !models.isEmpty &&
                        models.allSatisfy { !$0["slug"].text.isEmpty }
                }
            }.disabled(lookup.loading)
            Menu("Choose an exact model") {
                ForEach(existing, id: \.self) { name in
                    Button("Existing · \(name)") { choice.model = name }
                }
                ForEach(entries.indices, id: \.self) { index in
                    let entry = entries[index]
                    let label = [entry["display_name"], entry["slug"], entry["visibility"]]
                        .map(\.text).filter { !$0.isEmpty }.joined(separator: " · ")
                    Button(label) { choice.model = entry["slug"].text }
                }
            }.disabled(existing.isEmpty && entries.isEmpty).frame(maxWidth: 235)
        }
        if !lookup.failure.isEmpty { Text(verbatim: lookup.failure) }
        if catalog["state"] == "available" {
            let freshness = catalog["stale"] == true ? "Stale" : catalog["stale"] == false ? "Cached" : "Freshness unknown"
            facts("\(freshness) · \(catalog["fetched_at"].localTime). Suggestions do not confirm model access or change the effort.")
            if let alias = entries.first(where: {
                !$0["display_name"].text.isEmpty && $0["display_name"].text.caseInsensitiveCompare(choice.model.trimmed) == .orderedSame &&
                    $0["slug"].text != choice.model.trimmed
            }) {
                Text(verbatim: "That display name refers to \(alias["slug"].text). Choose the ID explicitly to change it.")
            }
            if let match = entries.first(where: { $0["slug"].text == choice.model.trimmed }),
               !match["efforts"].items.isEmpty {
                facts("Catalog efforts · " + match["efforts"].items.map(\.text).joined(separator: ", "))
            }
        } else if catalog["state"] == "unavailable" {
            facts("Suggestions unavailable. Enter the exact model manually. " + catalog["reason"].text)
        }
    }
}

private func writerEvidence(_ state: J, admission: J, task: J, writer: J) -> J? {
    let run = task["workflow"]["run"]
    return state["capabilities"].items.first {
        let proof = $0["proof"]
        return $0["provider"] == writer["provider"] && $0["role"] == "single_agent" &&
            $0["mode"] == "single_agent_writer" && proof["admission_id"].text == admission.id &&
            proof["probe_task_id"].text == task.id && !run["attempt_id"].text.isEmpty &&
            proof["attempt_id"] == run["attempt_id"]
    }
}

@MainActor
func preflightWriterActivation(_ model: DesktopModel, admission: J, task: J, writer: J, submit: @escaping () -> Void) {
    guard let evidence = writerEvidence(model.state, admission: admission, task: task, writer: writer),
          evidence["status"] == "supported", !evidence["version"].text.isEmpty,
          writer["id"] == admission["profile_revision_id"], task["id"] == admission["probe_task_id"] else {
        model.showError("No matching writer proof. Refresh and review the latest probe in Providers.")
        return
    }
    let revision = model.state["revision"], identity = model.identity, page = model.page
    Task {
        do {
            let (installation, check) = try await inspectSelection(writer, model: model)
            guard revision == model.state["revision"], identity == model.identity, page == model.page else {
                throw DesktopError.stale
            }
            if let issue = try writerProbeIssue(installation, check: check) {
                model.showError(issue)
            } else if evidence["version"] != installation["executable_version"] {
                model.showError("The CLI changed after verification. Run a new probe in Providers before activating this writer.")
            } else {
                submit()
            }
        } catch is CancellationError {
            return
        } catch {
            model.showError(error.localizedDescription)
        }
    }
}

@MainActor
private struct AdmissionPanel: View {
    @ObservedObject var model: DesktopModel
    let scope: WriterScope
    let writer, config: J
    @State private var receipt: J = .null
    @State private var checkingPreparation = false
    @State private var preparationIssue = ""
    @State private var checkingWriter = false
    @State private var probeIssue = ""

    private var admission: J {
        let matches = scope.execution["admissions"].items.filter {
            $0["profile_revision_id"].text == writer.id && $0["execution_config_revision_id"].text == config.id
        }
        guard let latest = matches.first else { return .null }
        // Activation can invalidate the previous admission at the same timestamp.
        return matches.first { $0["updated_at"] == latest["updated_at"] && $0["state"] == "activated" } ?? latest
    }

    private var awaitingSnapshot: Bool {
        guard !receipt.isNull else { return false }
        if receipt["entity_id"] != admission["id"] { return true }
        if receipt["state"] == "probe_queued" { return receipt["detail"]["probe_task_id"] != admission["probe_task_id"] }
        return receipt["state"] == "activated" && admission["state"] != "activated"
    }

    private var bindingDetails: String {
        "\(modelSummary(writer)) · retained workspace writer\nProfile revision \(countText(writer["revision"])) · \(writer.id)\nConfiguration \(countText(config["revision"])) · \(config.id)\nContent hash \(config["content_hash"].text)"
    }

    private var probe: J {
        let id = admission["probe_task_id"].text
        guard !id.isEmpty, let task = model.state["tasks"].items.first(where: { $0.id == id }),
              task["project_id"].text == scope.project.id else { return .null }
        let selection = task["workflow"], run = selection["run"]
        guard selection["family"] == "single_agent", selection["preset"] == "single_agent",
              selection["workspace_mode"] == "isolated_worktree",
              selection["profile_revision_id"].text == writer.id, selection["execution_config_revision_id"].text == config.id,
              run.isNull || (run["probe_admission_id"].text == admission.id &&
                  run["profile_revision_id"].text == writer.id && run["execution_config_revision_id"].text == config.id)
        else { return .null }
        return task
    }

    var body: some View {
        Divider()
        Text("Writer verification · Configuration \(countText(config["revision"]))").font(.headline)
        if awaitingSnapshot {
            Text("The latest project records do not show the exact admission outcome yet. Refresh state and review the receipt before continuing.")
            facts("Receipt · \(receipt["state"].text.readable) · admission \(receipt["entity_id"].text)")
            if !receipt["detail"]["probe_task_id"].isNull {
                facts("Probe task " + receipt["detail"]["probe_task_id"].text)
            }
            Button("Review current project records instead") { receipt = .null }.disabled(model.refreshing)
        } else if admission.isNull {
            Text("Check this writer and configuration together. Preparing verification won’t use model credits.")
            prepare
        } else {
            let task = probe
            Text(verbatim: "Verification · " + admission["state"].text.readable)
            if !admission["state_reason"].text.isEmpty { facts(admission["state_reason"].text) }
            if !task.isNull { probeStatus(task) }
            if admission["state"] == "pending", scope.execution["admissions"].items.contains(where: {
                $0["profile_revision_id"] == writer["id"] && $0["execution_config_revision_id"] == config["id"] && $0["state"] == "activated"
            }) {
                facts("Your previous activation remains in place. Activating this replacement can prevent older tasks from resuming. Finish those tasks first or plan to start a new task.")
            }
            switch admission["state"].text {
            case "invalidated":
                prepare
            case "pending":
                pending(task)
            case "activated":
                facts("Activated \(admission["activated_at"].localTime). Queue task checks the selected configuration and checkout. A different executable, account or policy can require fresh evidence.")
                Button("Choose settings in Tickets") { model.navigate(.tickets) }
                prepare
            default:
                Text("The admission state is unknown. Refresh before continuing.")
            }
            DisclosureGroup("Verification details") {
                facts("Admission \(admission.id) · updated \(admission["updated_at"].localTime)\n" + bindingDetails)
            }
        }
    }

    @ViewBuilder private var prepare: some View {
        let replacing = admission["state"] == "activated"
        let title = replacing ? "Reverify writer" : "Prepare verification"
        if !preparationIssue.isEmpty {
            Text(verbatim: preparationIssue).textSelection(.enabled)
        }
        Button(checkingPreparation ? "Checking writer…" : title + "…") {
            preparationIssue = ""
            checkingPreparation = true
        }
        .disabled(checkingPreparation || model.pending != nil)
        .task(id: checkingPreparation) {
            guard checkingPreparation else { return }
            defer { checkingPreparation = false }
            do {
                let result = try await inspectWriterProbe(writer, model: model)
                try Task.checkCancellation()
                if let reason = result.issue {
                    preparationIssue = "Verification unavailable. " + reason
                    return
                }
                var fields: J = ["kind": "prepare_profile_admission", "profile_revision_id": writer["id"],
                                 "execution_config_revision_id": config["id"]]
                if replacing { fields["replace_admission_id"] = admission["id"] }
                let detail = replacing
                    ? "Prepare a new test. The current verification stays active until you activate the replacement. Existing conversations keep their original settings."
                    : "Record this writer and configuration together or reuse an existing match."
                scope.submit(model, fields, title, detail + " This makes no model call.\n\n" + bindingDetails) {
                    receipt = $0
                }
            } catch {
                guard !Task.isCancelled else { return }
                preparationIssue = "Couldn’t check this writer. " + error.localizedDescription
            }
        }
    }

    @ViewBuilder private func probeStatus(_ task: J) -> some View {
        let run = task["workflow"]["run"]
        HStack {
            Text(verbatim: "Probe · \(task["title"].text) · \(task["lifecycle"].text.readable)")
            Spacer()
            if !model.ticketHasEdits {
                Button("Open probe in Decisions") {
                    model.openOverview(.decisions, revision: scope.revision, project: scope.project.id, task: task.id)
                }
            } else {
                facts("Save your ticket draft before opening this test in Decisions.")
            }
        }
        if admission["state"] != "activated", !run["stage_reason"].text.isEmpty { facts(run["stage_reason"].text) }
        if let evidence = writerEvidence(model.state, admission: admission, task: task, writer: writer) {
            facts("Recorded writer evidence · \(evidence["status"].text.readable) · \(evidence["version"].text) · \(evidence["checked_at"].localTime). Current account access is checked separately.")
        }
    }

    @ViewBuilder private func pending(_ task: J) -> some View {
        let run = task["workflow"]["run"]
        let canProbe = admission["probe_available"].flag && admission.fields["probe_unavailable_reason"] == J.null
        if !admission["probe_task_id"].isNull && task.isNull {
            Text("The recorded probe could not be matched to this project, profile and configuration. Refresh state or inspect Diagnostics.")
        } else if !task.isNull && task["lifecycle"] != "done" && task["lifecycle"] != "cancelled" {
            facts("Finish or cancel this probe before starting another. Use Decisions to review a blocked run.")
        } else if task["lifecycle"] == "done" && run["stage"] == "probe_evidence_recorded" && !run["attempt_id"].text.isEmpty {
            Button("Activate writer…") {
                preflightWriterActivation(model, admission: admission, task: task, writer: writer) {
                    let fields: J = ["kind": "activate_profile_admission", "admission_id": admission["id"]]
                    scope.submit(model, fields, "Activate writer",
                        "Use the recorded probe for this pair. This replaces any earlier activation for the same pair. It does not queue work.\n\n" +
                        bindingDetails + "\nAdmission \(admission.id)\nProbe \(task.id) · attempt \(run["attempt_id"].text)") {
                        receipt = $0
                    }
                }
            }.disabled(model.pending != nil)
        }
        if !canProbe {
            unavailable
        } else if admission["probe_task_id"].isNull || task["lifecycle"] == "done" || task["lifecycle"] == "cancelled" {
            let warning = "Queue one disposable task in an isolated worktree. The writer can edit files there. This uses a paid model call and provides evidence only for this admission."
            facts(warning)
            if scope.project["queue_paused"].flag { facts("Automatic start is off. Turn it on in Tickets to let queued work start.") }
            if !probeIssue.isEmpty {
                Text(verbatim: probeIssue)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }
            if task["lifecycle"] == "done" {
                facts("Only probe again if your CLI or account changed. Starting another probe replaces the pending evidence.")
            }
            Button(checkingWriter ? "Checking writer version…" : "Check version and probe…") {
                checkingWriter = true
                probeIssue = ""
            }
            .disabled(checkingWriter || model.pending != nil)
            .task(id: checkingWriter) {
                guard checkingWriter else { return }
                defer { checkingWriter = false }
                do {
                    let result = try await inspectWriterProbe(writer, model: model)
                    if let reason = result.issue {
                        probeIssue = "Probe unavailable. " + reason
                        return
                    }
                    let fields: J = ["kind": "probe_profile_admission", "admission_id": admission["id"]]
                    scope.submit(model, fields, "Queue the probe run",
                                 warning + "\n\nInstalled version \(result.version)\n" +
                                 bindingDetails + "\nAdmission \(admission.id)") {
                        receipt = $0
                    }
                } catch {
                    guard !Task.isCancelled else { return }
                    probeIssue = "Could not verify the installed writer. " + error.localizedDescription
                }
            }
        }
    }

    private var unavailable: some View {
        let reason = admission["probe_unavailable_reason"].text
        return VStack(alignment: .leading, spacing: 6) {
            Text(verbatim: "Probe unavailable. " + (reason.isEmpty ? "Refresh to check the current requirements." : reason))
            prepare
        }
    }
}

private struct InspectionRow: Identifiable {
    let id: Int
    var included: Bool
    var choice: ModelChoice
}

@MainActor
private struct ProviderInspection: View {
    @ObservedObject var model: DesktopModel
    let agyStatus: ProviderLookup
    @State private var rows: [InspectionRow]
    @State private var nextID = 2

    init(model: DesktopModel, agyStatus: ProviderLookup) {
        self.model = model
        self.agyStatus = agyStatus
        let proofs = model.state["provider_validation"]["proofs"].items
        _rows = State(initialValue: ["codex", "claude"].enumerated().map { index, name in
            let proof = proofs.first { $0["provider"].text == name }
            return InspectionRow(id: index, included: proof != nil,
                                 choice: proof.map { ModelChoice($0) } ?? ModelChoice(provider: name))
        })
    }

    // The preview API takes model selections. Only display installation facts for this comparison.
    private static let installations = ["codex", "claude", "agy"].map { ModelChoice(provider: $0) }

    private var selections: [ModelChoice] { rows.filter(\.included).map(\.choice) }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Local inspection").font(.title2.bold())
            facts("Sign in through each provider’s CLI as the user running LLMRelay. These checks read installation and local catalog details. They start no model sessions and cannot confirm model access.")
            facts("Choose Compare CLI versions to preview the effect of a proposed update on your projects.")
            LocalPreview(model: model, selections: Self.installations, title: "Compare CLI versions", versionsOnly: true)
            facts("After an upgrade, check affected roles in Projects → TRIP setup → Runtime verification. For Single agent, select the writer and configuration in Providers and choose Reverify writer. Quota, folder trust and project verification are separate checks.")
            GroupBox("Codex and Claude model inspection") {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach($rows) { $row in
                        let id = row.id
                        HStack {
                            Toggle("Include", isOn: $row.included)
                                .accessibilityLabel("Include \(modelSummary(row.choice.payload))")
                            Spacer()
                            Button("Remove") { rows.removeAll { $0.id == id } }
                                .accessibilityLabel("Remove \(modelSummary(row.choice.payload))")
                        }
                        ModelFields(model: model, choice: $row.choice, writer: false)
                        Divider()
                    }
                    Button("Add a model") {
                        rows.append(InspectionRow(id: nextID, included: true, choice: ModelChoice(provider: "codex")))
                        nextID += 1
                    }.disabled(rows.count >= 8)
                    if selections.isEmpty || selections.contains(where: { !$0.valid }) {
                        facts("Include at least one model and enter an exact ID in each included row.")
                    } else if duplicates {
                        Text("Include each provider, model and effort combination once.")
                    }
                    LocalPreview(model: model, selections: selections, title: "Inspect providers")
                        .id(selections).disabled(selections.isEmpty || duplicates)
                }.padding(6).frame(maxWidth: .infinity, alignment: .leading)
            }
            GroupBox("Google Antigravity (AGY)") {
                VStack(alignment: .leading, spacing: 8) {
                    facts(writerRequirements("agy"))
                    AgyInspection(model: model, lookup: agyStatus)
                }.padding(6).frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    private var duplicates: Bool {
        let values = selections.map(\.payload)
        return values.indices.contains { values[..<$0].contains(values[$0]) }
    }
}

@MainActor
private struct LocalPreview: View {
    @ObservedObject var model: DesktopModel
    let selections: [ModelChoice]
    let title: String
    var versionsOnly = false
    @StateObject private var lookup = ProviderLookup()

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            Button(lookup.loading ? "Checking installations…" : title) {
                let values = selections.map(\.payload)
                let request: J = ["kind": "provider_validation_preview", "selections": .array(values)]
                lookup.load(model, "/api/operation", body: request) { result in
                    Self.matches(result, values)
                }
            }.disabled(lookup.loading || !selections.allSatisfy(\.valid))
            if !lookup.failure.isEmpty { Text(verbatim: lookup.failure) }
            if !lookup.result.isNull {
                let installations = lookup.result["installations"].items
                let checks = versionsOnly ? [] : lookup.result["checks"].items
                if versionsOnly {
                    ProviderUpgrade(installations: installations, state: model.state)
                }
                ForEach(installations.indices, id: \.self) { index in
                    InstallationFacts(installation: installations[index])
                }
                ForEach(checks.indices, id: \.self) { index in
                    let check = checks[index]
                    let listed = check["model_listed"]
                    let status = listed == true ? "Listed locally" : listed == false ? "Not listed locally" : "Local catalog unknown"
                    facts(modelSummary(check) + " · " + status + ". Model access was not tested.")
                    let tripIssue = settingsIssue(check, mode: "trip")
                    let writerIssue = settingsIssue(check, mode: "writer")
                    if !tripIssue.isEmpty {
                        Text(verbatim: (tripIssue == writerIssue ? "TRIP and Single agent · " : "TRIP · ") + tripIssue)
                    }
                    if !writerIssue.isEmpty && writerIssue != tripIssue {
                        Text(verbatim: "Single agent · " + writerIssue)
                    }
                }
                DisclosureGroup("Inspection details") {
                    facts("Inspection " + lookup.result["preview_hash"].text)
                }
            }
        }
        .onDisappear { lookup.reset() }
        .onChange(of: model.identity) { _ in lookup.invalidate() }
        .onChange(of: model.state["revision"].text) { _ in lookup.invalidate() }
    }

    static func matches(_ result: J, _ values: [J]) -> Bool {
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
}

@MainActor
func inspectSelections(_ selections: [J], model: DesktopModel) async throws -> J {
    let request: J = ["kind": "provider_validation_preview", "selections": .array(selections)]
    let result = try await model.read("/api/operation", body: request)["result"]
    try Task.checkCancellation()
    guard !selections.isEmpty, LocalPreview.matches(result, selections) else { throw DesktopError.invalid }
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
func inspectWriterProbe(_ profile: J, model: DesktopModel) async throws -> (version: String, issue: String?) {
    let (installation, check) = try await inspectSelection(profile, model: model)
    let version = installation["executable_version"].text
    if let issue = try writerProbeIssue(installation, check: check) { return (version, issue) }
    return (version, try await checkAgySignIn(installation, model: model))
}

@MainActor
private func checkAgySignIn(_ installation: J, model: DesktopModel) async throws -> String? {
    guard installation["provider"] == "agy" else { return nil }
    let status = try await model.read("/api/providers/agy/installation")
    try Task.checkCancellation()
    return agyProbeIssue(installation, status: status)
}

@MainActor
func preflightTripProbe(_ profile: J, model: DesktopModel, expectedVersion: String = "", submit: @escaping () -> Void) {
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

func tripProbeIssue(_ installation: J, check: J, expectedVersion: String = "") throws -> String? {
    if let reason = try versionIssue(installation, mode: "trip") { return reason }
    let version = installation["executable_version"].text
    if !expectedVersion.isEmpty && version != expectedVersion {
        return "Prepared with \(expectedVersion). The service now sees \(version). Prepare verification again for the affected role."
    }
    return try profileIssue(installation, check: check, mode: "trip")
}

func mainCheckoutIssue(_ installation: J, check: J, single: Bool) throws -> String? {
    let mode = single ? "writer" : "trip"
    if let issue = try versionIssue(installation, mode: mode) { return issue }
    if installation[mode + "_requires_worktree"].flag {
        return "\(installation["executable_version"].text) requires a task with an isolated worktree."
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
        return "Update the service and run Local inspection again to confirm support for \(version)."
    }
    return nil
}

// Only shorten a mismatch when the service names the same settings as this app.
private func settingsIssue(_ check: J, mode: String) -> String {
    let issue = check[mode + "_profile_issue"].text
    guard !issue.isEmpty, let model = recommendedAgentModel(check["provider"].text),
          issue.contains(model), issue.contains("high effort") else { return issue }
    let effort = check["effort"].text
    if check["model"].text == model && !effort.isEmpty && effort != "high" {
        return "Change effort from \(effort.readable) to High."
    }
    if effort == "high" && check["model"].text != model { return "Change the model to \(model)." }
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
        return guidance.isEmpty ? "Check CLI sign-in and run Local inspection again." : guidance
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
        return "AGY \(status["version"].text) is unavailable for this probe. Use Providers → Local inspection → Compare CLI versions to find a reviewed version."
    }
    switch status["sign_in"].text {
    case "cli_available": return nil
    case "authentication_required": return "Open agy in Terminal as the user running LLMRelay and sign in."
    default: return "The service could not confirm AGY sign-in. Open agy in Terminal as the user running LLMRelay to check the account."
    }
}

func validAgyInspection(_ item: J) -> Bool {
    if item["state"] == "unavailable" || item["state"] == "inspection_failed" { return true }
    let runtime = item["runtime"].text
    guard item["state"] == "installed",
          item["version"].text.range(of: #"^[0-9][A-Za-z0-9.+-]{0,95}\z"#, options: .regularExpression) != nil,
          ["unqualified", "managed_sign_in_blocked_in_qualification", "interactive_role_tools_observed", "interactive_candidate"]
            .contains(runtime) else { return false }
    // A CLI can support account checks before it can run a managed role.
    if item["sign_in"] == "unchecked" { return runtime == "unqualified" }
    return ["cli_available", "authentication_required", "undetermined"].contains(item["sign_in"].text)
}

private struct InstallationFacts: View {
    let installation: J

    private func compatibility(_ name: String, mode: String) -> some View {
        let versions = installation[mode + "_supported_versions"].items.map(\.text).filter { !$0.isEmpty }
        let workspace = installation[mode + "_requires_worktree"].flag ? " · isolated worktree required" : ""
        let status: String
        do {
            if let reason = try versionIssue(installation, mode: mode) {
                status = reason
            } else {
                status = "Reviewed CLI version" + workspace
            }
        } catch {
            status = "Compatibility unknown. Check for a service update."
        }
        return VStack(alignment: .leading, spacing: 2) {
            Text(verbatim: name + " · " + status).fixedSize(horizontal: false, vertical: true)
            facts(versions.isEmpty ? "No supported versions reported." : "Supported versions · " + versions.joined(separator: ", "))
        }
    }

    private var signIn: String {
        if installation["executable_version"].text.isEmpty { return "Sign-in unchecked. Check the CLI installation first." }
        if installation["provider"] == "agy" { return "Use Check AGY status below to inspect sign-in and quota." }
        if installation["authentication"] == "not_inspected" {
            return "CLI sign-in was not inspected. Check the account in your CLI."
        }
        guard installation["ready"].flag else { return "CLI sign-in unconfirmed. Check the local setup details below." }
        switch installation["authentication"].text {
        case "cli_available": return "CLI sign-in confirmed for this service."
        case "chatgpt_free", "chatgpt_plus", "chatgpt_pro":
            guard installation["provider"] == "codex" else { return "Sign-in unknown. Check the provider CLI in Terminal." }
            let plan = String(installation["authentication"].text.dropFirst("chatgpt_".count)).capitalized
            return "CLI sign-in confirmed · ChatGPT \(plan)"
        default: return "Sign-in unknown. Check the provider CLI in Terminal."
        }
    }

    var body: some View {
        let version = installation["executable_version"].text
        Divider()
        Text(verbatim: providerName(installation["provider"].text) + " · " + (version.isEmpty ? "Version unknown" : "Installed " + version)).bold()
        compatibility("TRIP", mode: "trip")
        compatibility("Single agent", mode: "writer")
        Text(verbatim: signIn)
        if !installation["guidance"].text.isEmpty && (version.isEmpty || installation["provider"] != "agy") {
            facts(installation["guidance"].text)
        }
        DisclosureGroup("Installation details") {
            let path = installation["executable_path"].text
            facts(installation["account_identity"].text.isEmpty ? "Account identity unavailable" : "Account identity reported by the CLI")
            facts((path.isEmpty ? "Executable path unknown" : path) + "\n" + installation["model_calls_disabled_reason"].text)
        }
    }
}

@MainActor
private struct AgyInspection: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var lookup: ProviderLookup

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            facts("Check the installed version, CLI sign-in and Gemini quota without starting a model session.")
            Button(lookup.loading ? "Checking AGY…" : "Check AGY status") {
                lookup.load(model, "/api/providers/agy/installation", validate: validAgyInspection)
            }.disabled(lookup.loading)
            if !lookup.failure.isEmpty { Text(verbatim: lookup.failure) }
            switch lookup.result["state"].text {
            case "unavailable": Text("The service could not start agy. Check installation and the service’s PATH.")
            case "inspection_failed": Text("The service could not read the version. Check agy --version in Terminal.")
            case "installed": installed(lookup.result)
            default: EmptyView()
            }
        }
    }

    @ViewBuilder private func installed(_ item: J) -> some View {
        Text(verbatim: "AGY " + item["version"].text).bold()
        switch item["runtime"].text {
        case "interactive_role_tools_observed":
            Text("Reviewed for project verification")
            facts("Verify and publish each TRIP role. For Single agent, verify and activate the writer for this project.")
        case "interactive_candidate":
            Text("TRIP verification available · Single agent unavailable")
            facts("The writer still needs qualification and review.")
        case "managed_sign_in_blocked_in_qualification":
            Text("Managed sessions unavailable").foregroundColor(.orange)
            facts("The managed read-only check could not use the saved CLI sign-in with Keychain files protected.")
        default:
            Text("TRIP and Single agent unavailable").foregroundColor(.orange)
            facts("This service has no reviewed runtime for this AGY version on this platform. Under Local inspection, choose Compare CLI versions to find a reviewed version, or use a compatible LLMRelay release. Signing in or trusting a folder won’t enable this version.")
        }
        switch item["sign_in"].text {
        case "cli_available":
            Text("CLI sign-in confirmed")
            if let checked = item.fields["gemini_quota_checked_at"], checked.timestampDate != nil {
                facts("Quota checked " + checked.localTime)
            }
        case "authentication_required":
            Text("CLI sign-in required. Open agy in Terminal as the user running LLMRelay to sign in.")
        case "unchecked":
            Text("CLI sign-in unchecked. This version and platform have no verified sign-in check.")
        default:
            Text("CLI sign-in unknown. Check your account in agy in Terminal.")
        }
        ForEach(GeminiQuota.details(item), id: \.self) { line in facts(line) }
        if item["runtime"] == "interactive_role_tools_observed" || item["runtime"] == "interactive_candidate" {
            facts("During interactive verification, open /mcp in the managed terminal. Close the panel and return keyboard control when the LLMRelay tools appear.")
        }
    }
}

enum GeminiQuota {
    static func details(_ item: J) -> [String] {
        if item["gemini_quota_status"] == "unsupported" {
            return ["This version does not support quota checks in LLMRelay. Check usage in the AGY CLI."]
        }
        if item["gemini_quota_status"] == "unchecked" {
            return ["Gemini quota was not checked. Check usage in the AGY CLI."]
        }
        guard item["sign_in"] == "cli_available" else { return [] }
        switch item["gemini_quota_status"].text {
        case "failed": return ["Gemini quota check failed. Check usage in the AGY CLI or choose Check AGY status to retry."]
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

    var body: some View {
        let capacity = model.state["resources"]["capacity"]
        let restrictions = model.state["production_role_restrictions"].items
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("Provider capacity and settings").font(.title2.bold())
                Spacer()
                Button("Resources and settings in Diagnostics") { model.navigate(.diagnostics) }
            }
            if capacity.isNull {
                Text("The service did not report capacity. Refresh state to check again.")
            } else {
                Text(verbatim: "Occupied globally · \(countText(capacity["occupied_global"])) of \(countText(capacity["global_processes"]))   ·   Reservations \(countText(capacity["issued_reservations"]))")
                ForEach(["codex", "claude", "agy"], id: \.self) { name in
                    HStack {
                        Text(verbatim: providerName(name)).frame(width: 160, alignment: .leading)
                        Text(verbatim: "Invocations \(countText(capacity["occupied_by_provider"][name])) of \(countText(capacity["active_invocations_per_provider"]))")
                        Spacer()
                        Text(verbatim: "Managers \(countText(capacity["occupied_managers_by_provider"][name])) of \(countText(capacity["managers_per_provider"]))")
                    }
                }
                facts("The service sets these limits. " + capacity["policy"].text)
            }
            let resume = model.state["instance_settings"]["auto_resume_eligible"]
            let setting = resume == true ? "On" : resume == false ? "Off" : "Unknown"
            facts("Automatic resume of eligible sessions · " + setting + ". Change this setting in Diagnostics.")
            ForEach(restrictions.indices, id: \.self) { index in
                let rule = restrictions[index]
                Text(verbatim: "\(providerName(rule["provider"].text)) · TRIP \(rule["role"].text.readable) · \(rule["status"].text.readable)")
                facts(rule["reason"].text)
            }
            Button("Verify TRIP roles in Projects") { model.navigate(.projects) }
        }
    }
}

@MainActor
private struct ValidationHistory: View {
    @ObservedObject var model: DesktopModel
    @State private var search = ""

    var body: some View {
        let validation = model.state["provider_validation"]
        let batches = validation["batches"].items
        let proofs = validation["proofs"].items.filter(matches)
        VStack(alignment: .leading, spacing: 10) {
            Text("Historical provider checks").font(.title2.bold())
            facts("New app-wide coding checks are retired. Historical results cannot grant project access. For an unconfirmed request, review its saved details above before taking any action.")
            if batches.isEmpty { Text("No recent checks.") }
            ForEach(batches, id: \.id) { batch in
                ValidationBatch(model: model, snapshot: batch)
            }
            Text("Recorded model access").font(.headline)
            facts("A confirmation covers the account at the time of the check. Current entitlement remains unknown until the provider verifies access.")
            if !validation["proofs"].items.isEmpty {
                TextField("Find a provider, model or effort", text: $search)
            }
            if proofs.isEmpty { Text(search.isEmpty ? "No model access evidence." : "No matching evidence.") }
            ForEach(proofs.indices, id: \.self) { index in
                let proof = proofs[index]
                let version = proof["executable_version"].text
                let account = proof["account_identity"].text.isEmpty ? "Account unknown" : "Account recorded"
                Text(verbatim: modelSummary(proof)).bold()
                facts("Observed \(proof["observed_at"].localTime) · \(version.isEmpty ? "Version unknown" : version) · \(account) · \(expiry(proof))")
            }
        }
    }

    private func matches(_ item: J) -> Bool {
        search.trimmed.isEmpty || modelSummary(item).localizedCaseInsensitiveContains(search.trimmed)
    }

    private func expiry(_ proof: J) -> String {
        guard !proof["expires_at"].text.isEmpty else { return "Expiry unknown" }
        if proof["expired"] == true { return "Expired \(proof["expires_at"].localTime)" }
        if proof["expired"] == false { return "Recorded expiry \(proof["expires_at"].localTime)" }
        return "Expiry unknown"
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
                    "Original limit · \(countText(item["max_model_calls"])) new sessions" : "No new sessions authorized")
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
            facts("This check did not start. Verify scoped coding access in the project.")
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
