import Foundation
import SwiftUI

@MainActor
struct ProvidersView: View {
    @ObservedObject var model: DesktopModel
    @StateObject private var inspections = ProviderInspections()
    @State private var configID: String?
    @State private var profileRevisionID = ""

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
                if model.returnPage == .tickets {
                    facts("Use Back to Tickets to return with your edits, even if setup fails. Choose the writer there. This setup won’t queue your ticket.")
                } else if model.returnPage == .projects {
                    facts("Use Back to Project settings to continue setup. TRIP roles and Single agent writers need separate checks.")
                } else if model.returnPage == .conversations {
                    facts("Use Back to Conversations to prepare a read-only profile for the latest configuration.")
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
            if model.providerTab == .writers && !model.project.isNull {
                WriterProfiles(model: model, configID: $configID, profileRevisionID: $profileRevisionID)
                    .id(model.projectID)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 14) {
                        switch model.providerTab {
                        case .overview:
                            ProviderInspection(model: model)
                        case .writers:
                            Text("Choose a project above to save settings and verify a writer.")
                            if !model.ticketHasEdits {
                                Button("Add project…") { model.addProject() }.desktopAction(.primary)
                            }
                        case .usage:
                            ProviderCapacity(model: model)
                        case .verification:
                            ProjectVerification(model: model)
                            ValidationHistory(model: model)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(16)
                }.id(model.providerTab)
            }
        }
        .textFieldStyle(.roundedBorder)
        .environmentObject(inspections)
        .onChange(of: model.identity) { _ in
            inspections.reset()
            clearSelection()
        }
        .onChange(of: [model.projectID, model.project["repository_identity"].text, model.project["repository_path"].text]) { _ in
            clearSelection()
        }
        .onDisappear { inspections.cancel() }
    }

    private func clearSelection() {
        configID = nil
        profileRevisionID = ""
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
    let identity: DesktopIdentity
    var configs: [J] { execution["configurations"].items }
    var profiles: [J] { execution["profiles"].items }
    var latest: J { configs.first ?? .null }

    @MainActor init?(_ model: DesktopModel) {
        guard let identity = model.identity, !model.projectID.isEmpty, model.project.id == model.projectID else { return nil }
        self.identity = identity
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
        guard model.page == .providers, model.providerTab == .writers, model.identity == identity,
              model.project == project, model.state["revision"].text == revision,
              WriterScope(model)?.execution == execution else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        var command = fields
        command["project_id"] = .string(project.id)
        command["operation_id"] = .string(UUID().uuidString)
        let request: J = ["kind": "workflow", "command": command]
        let destination = project["display_name"].text + "\n" + project["repository_path"].text
        model.submit("/api/operation", body: request, confirm: title, detail: destination + "\n\n" + detail,
                     validate: { Self.matches(request["command"], $0["result"]) }) { reply in
            saved(reply["result"])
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
private struct WriterProfiles: View {
    @ObservedObject var model: DesktopModel
    @Binding var configID: String?
    @Binding var profileRevisionID: String
    @State private var configuration: ConfigurationDraft?
    @State private var profileDraft: ProfileDraft?
    @State private var saved: J = .null

    var body: some View {
        let scope = WriterScope(model)
        // Keep the editor mounted if a refresh can no longer resolve its original settings.
        if let draft = configuration {
            ConfigurationEditor(model: model, scope: scope, draft: draft) { result in
                if let result {
                    saved = result
                    configID = result["entity_id"].text
                }
                configuration = nil
            }
        } else if let draft = profileDraft {
            ProfileEditor(model: model, scope: scope, draft: draft) { result in
                if let result {
                    saved = result
                    profileRevisionID = result["detail"]["profile_revision_id"].text
                }
                profileDraft = nil
            }
        } else if let scope {
            ScrollView {
                WriterSetup(model: model, scope: scope,
                            configID: Binding(get: { configID ?? scope.latest.id }, set: { saved = .null; configID = $0 }),
                            profileRevisionID: Binding(get: { profileRevisionID }, set: { saved = .null; profileRevisionID = $0 }),
                            saved: saved,
                            configure: { saved = .null; configuration = ConfigurationDraft(scope) },
                            edit: { saved = .null; profileDraft = ProfileDraft(profile: $0, project: scope.project) })
                    .padding(16)
            }.onAppear { if configID == nil && !scope.latest.isNull { configID = scope.latest.id } }
        } else {
            VStack(alignment: .leading, spacing: 8) {
                Text("Writer settings are unavailable. Refresh to check this project again.")
                if model.returnPage == .tickets {
                    Text("You can return to the ticket without setting up a writer.")
                }
                Button("Open provider overview") { model.openProviders(.overview) }.desktopAction(.navigation)
            }.padding().frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
    }
}

@MainActor
private struct WriterSetup: View {
    @ObservedObject var model: DesktopModel
    let scope: WriterScope
    @Binding var configID: String
    @Binding var profileRevisionID: String
    let saved: J
    let configure: () -> Void
    let edit: (J) -> Void
    @State private var search = ""

    private var config: J { scope.configs.first { $0.id == configID } ?? .null }
    private var profile: J {
        scope.profiles.first { !profileRevisionID.isEmpty && $0["current_revision"].id == profileRevisionID } ?? .null
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(verbatim: "Project default · " + defaultName)
                Text(scope.project["queue_paused"].flag ? "Automatic start off" : "Automatic start on")
                Spacer()
                if !model.ticketHasEdits && model.returnPage != .tickets {
                    Button("Ticket defaults") { model.navigate(.tickets) }.desktopAction(.navigation)
                }
            }
            facts("Verify a writer and configuration to start a Single agent ticket here. Other new tickets use the project default. Saving and local checks are free. Starting or resuming a session can use quota.")
            GroupBox("Execution configuration") {
                VStack(alignment: .leading, spacing: 8) {
                    configurationSelection
                }.frame(maxWidth: .infinity, alignment: .leading).padding(6)
            }
            GroupBox("Writer profiles") {
                VStack(alignment: .leading, spacing: 10) {
                    profileSelection
                    if !profile.isNull { selectedProfile }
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
        if saved["entity_kind"] == "execution_configuration" {
            if saved["entity_id"] == config["id"], saved["version"] == config["revision"],
               saved["detail"]["content_hash"] == config["content_hash"] {
                Label("Configuration \(countText(config["revision"])) saved." + (scope.profiles.isEmpty ? " Add a writer next." : ""),
                      systemImage: "checkmark.circle.fill")
            } else { checkSave }
        }
        if config.isNull && !configID.isEmpty && model.refreshing {
            Text("Refreshing the selected configuration…")
        } else if scope.configs.isEmpty {
            Text("Create a configuration to choose guidance files and checks for this project.")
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
                let guides = content["guidance"].items.count
                let checks = config["checks"].items.count
                facts("\(content["testing_coverage"].text.readable) testing · \(guides) guidance \(guides == 1 ? "file" : "files") · \(checks) \(checks == 1 ? "check" : "checks")")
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
        Button(scope.latest.isNull ? "Create configuration" : "New revision from latest", action: configure)
            .desktopAction(scope.latest.isNull ? .primary : .secondary)
            .disabled(config.isNull && !configID.isEmpty && model.refreshing)
    }

    private var visibleProfiles: [J] {
        scope.profiles.filter {
            search.trimmed.isEmpty || $0["current_revision"].id == profileRevisionID ||
                ($0["display_name"].text + " " + modelSummary($0["current_revision"])).localizedCaseInsensitiveContains(search.trimmed)
        }
    }

    @ViewBuilder private var profileSelection: some View {
        if saved["entity_kind"] == "agent_profile" {
            if saved["entity_id"] == profile["id"], saved["version"] == profile["version"],
               saved["detail"]["profile_revision_id"] == profile["current_revision"]["id"] {
                Label("\(profile["display_name"].text) saved · Revision \(countText(profile["current_revision"]["revision"]))",
                      systemImage: "checkmark.circle.fill")
            } else { checkSave }
        }
        if profile.isNull && !profileRevisionID.isEmpty && model.refreshing {
            Text("Refreshing the selected writer…")
        } else if scope.profiles.isEmpty {
            Text("Add a writer to choose a provider, model, effort and instructions.")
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
        Button("Add writer profile") { edit(.null) }
            .desktopAction(!config.isNull && scope.profiles.isEmpty ? .primary : .secondary)
            .disabled(profile.isNull && !profileRevisionID.isEmpty && model.refreshing)
    }

    private var checkSave: some View {
        HStack {
            Text("Waiting for the saved settings to appear. Check status before saving again.")
            Button("Check status") { model.refresh() }.disabled(model.refreshing)
        }
    }

    @ViewBuilder private var selectedProfile: some View {
        let writer = profile["current_revision"]
        if writer["purpose"] != "workspace_writer" {
            Text(verbatim: writer["purpose"].text.readable + " · This profile can’t be edited or verified. Add a writer profile.")
        } else if writer["authority"] != "workspace_write" || writer["session_contract"] != "retained" ||
                    !["codex", "claude", "agy"].contains(writer["provider"].text) ||
                    (profile["version"].number ?? 0) < 1 || writer["profile_hash"].text.isEmpty ||
                    !ModelChoice(writer).valid || writer["instructions_hash"].text.isEmpty {
            Text("The service did not confirm a retained writer for this profile. Refresh or check Diagnostics.")
        } else {
            HStack {
                Text(verbatim: "Revision \(countText(writer["revision"])) · " + modelSummary(writer)).font(.headline)
                Spacer()
                Button("Edit writer") { edit(profile) }
            }
            facts("This writer can edit its separate copy. Editing the original folder needs separate permission on the ticket.")
            DisclosureGroup("Profile details") {
                facts("Profile \(profile.id) · version \(countText(profile["version"]))\nRevision \(writer.id)\nProfile hash \(writer["profile_hash"].text)\nPolicy \(writer["policy_id"].text) · \(writer["policy_hash"].text)\nAdapter \(writer["adapter_hash"].text)")
            }
            LocalPreview(model: model, selections: [ModelChoice(writer)], title: "Check writer locally")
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

private enum CheckField: Hashable {
    case name, purpose, program, shell, folder, timeout, line(UUID)
}

private struct CheckFocus: Hashable {
    let id: UUID
    let field: CheckField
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

    init(name: String, purpose: String, program: String, arguments: [String]) {
        self.init()
        self.name = name
        description = purpose
        self.program = program
        self.arguments = arguments.map { CheckLine(text: $0) }
    }

    var issue: (field: CheckField, message: String)? {
        if name.trimmed.isEmpty { return (.name, "Enter a check name, such as unit-tests.") }
        if name.trimmed.range(of: "^[a-z0-9_-]{1,64}$", options: .regularExpression) == nil {
            return (.name, "Use 1–64 lowercase letters, digits, hyphens or underscores for the check name.")
        }
        if description.trimmed.isEmpty { return (.purpose, "Describe what this check verifies.") }
        if description.trimmed.utf8.count > 4096 { return (.purpose, "Shorten the purpose to 4 KB.") }
        if command == "exact_shell" {
            if shell.trimmed.isEmpty { return (.shell, "Enter the exact shell command.") }
        } else if command != "exact_argv" || program.trimmed.isEmpty || arguments.count > 64 {
            return (.program, "Enter a program and up to 64 arguments.")
        }
        if folder.trimmed != "." && !folder.trimmed.repositoryPath { return (.folder, "Use a project folder or . for the root.") }
        if !(1...3600).contains(Int64(timeout.trimmed) ?? 0) { return (.timeout, "Set a time limit from 1 to 3,600 seconds.") }
        for list in [acceptance, inputs] {
            if let line = list.first(where: { $0.text.trimmed.isEmpty || $0.text.utf8.count > 2048 }) {
                return (.line(line.id), line.text.trimmed.isEmpty ? "Fill in or remove the empty entry." : "Shorten this entry to 2 KB.")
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
    @Binding var advanced: Bool
    let focus: FocusState<CheckFocus?>.Binding

    private func target(_ field: CheckField) -> CheckFocus {
        CheckFocus(id: check.id, field: field)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            TextField("Check name", text: $check.name)
                .focused(focus, equals: target(.name)).id(target(.name))
            TextField("What this check verifies", text: $check.description)
                .focused(focus, equals: target(.purpose)).id(target(.purpose))
            Text("Command preview").font(.callout.bold())
            if check.command == "exact_shell" {
                Text("Shell commands can run multiple programs. Only use commands you trust.").foregroundColor(.orange)
                facts(check.shell.trimmed.isEmpty ? "Enter a shell command in Advanced." : check.shell)
            } else if check.program.trimmed.isEmpty {
                facts("Set the program in Advanced.")
            } else {
                let parts = [check.program] + check.arguments.map(\.text)
                Text(verbatim: parts.map { "‹" + $0 + "›" }.joined(separator: " "))
                    .font(.body.monospaced()).textSelection(.enabled)
            }
            facts("Folder · \(check.folder == "." ? "Project root" : check.folder) · \(check.timeout) seconds")
            DisclosureGroup("Advanced check settings", isExpanded: $advanced) {
                VStack(alignment: .leading, spacing: 7) {
                    Picker("Command form", selection: $check.command) {
                        Text("Program and arguments").tag("exact_argv")
                        Text("One shell command").tag("exact_shell")
                    }
                    if check.command == "exact_shell" {
                        multiline("Exact shell command", $check.shell)
                            .focused(focus, equals: target(.shell)).id(target(.shell))
                    } else {
                        TextField("Exact program", text: $check.program)
                            .focused(focus, equals: target(.program)).id(target(.program))
                        entries("argument", $check.arguments)
                    }
                    HStack {
                        Text("Folder")
                        TextField("Project folder", text: $check.folder)
                            .focused(focus, equals: target(.folder)).id(target(.folder))
                        Text("Time limit in seconds")
                        TextField("Seconds", text: $check.timeout).frame(width: 80)
                            .focused(focus, equals: target(.timeout)).id(target(.timeout))
                    }
                    Text("Optional criteria and inputs").font(.callout.bold())
                    entries("criterion", $check.acceptance)
                    entries("input", $check.inputs)
                }.padding(.vertical, 4)
            }
            if let issue = check.issue { Text(verbatim: issue.message).foregroundColor(.orange) }
        }
    }

    @ViewBuilder private func entries(_ label: String, _ list: Binding<[CheckLine]>) -> some View {
        ForEach(list) { $line in
            let id = line.id
            HStack {
                TextField(label.capitalized, text: $line.text)
                    .focused(focus, equals: target(.line(id))).id(target(.line(id)))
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
        policy = scope.latest.isNull
            ? "Update the relevant documentation when behavior changes. Otherwise, explain why no update is needed."
            : content["documentation_policy"].text
        checks = scope.latest["checks"].items.map { CheckDraft($0) }
    }

    var paths: [String] { guidance.components(separatedBy: "\n").map(\.trimmed).filter { !$0.isEmpty } }
    var revision: J { base.isNull ? 0 : base["revision"] }
    var settingsIssue: String? {
        if paths.count > 32 || paths.contains(where: { !$0.repositoryPath }) || Set(paths).count != paths.count {
            return "Use up to 32 distinct repository-relative paths, each up to 512 bytes. Omit .git and parent directories."
        }
        if !["minimal", "moderate", "extensive"].contains(coverage) { return "Choose testing coverage." }
        if policy.trimmed.isEmpty { return "Say when the writer should update documentation." }
        if policy.trimmed.utf8.count > 4096 { return "Shorten the documentation policy to 4 KB." }
        if checks.count > 32 { return "Keep up to 32 checks." }
        return nil
    }

    var checkIssue: (focus: CheckFocus, message: String)? {
        var names = Set<String>()
        for (index, check) in checks.enumerated() {
            let label = "Check \(index + 1) · "
            if !names.insert(check.name.trimmed).inserted {
                return (CheckFocus(id: check.id, field: .name), label + "Choose a different name. This one is already used.")
            }
            if let issue = check.issue {
                return (CheckFocus(id: check.id, field: issue.field), label + issue.message)
            }
        }
        return nil
    }

    var issue: String? { settingsIssue ?? checkIssue?.message }
}

@MainActor
private struct ConfigurationEditor: View {
    @ObservedObject var model: DesktopModel
    let scope: WriterScope?
    @State var draft: ConfigurationDraft
    @State private var original: ConfigurationDraft?
    @State private var expandedChecks = Set<UUID>()
    @State private var addedCheck: UUID?
    @FocusState private var focused: CheckFocus?
    let finish: (J?) -> Void

    private var stale: Bool {
        guard let scope else { return true }
        return draft.project.id != scope.project.id || draft.base != scope.latest ||
            draft.project["base_revision"] != scope.project["base_revision"] ||
            draft.project["repository_identity"] != scope.project["repository_identity"] ||
            draft.project["repository_path"] != scope.project["repository_path"]
    }

    var body: some View {
        ScrollViewReader { proxy in
            VStack(spacing: 0) {
                ScrollView {
                    VStack(alignment: .leading, spacing: 10) { fields }.padding(16)
                }
                Divider()
                HStack {
                    if let issue = draft.settingsIssue {
                        facts(issue)
                    } else if let issue = draft.checkIssue {
                        Text(verbatim: issue.message).foregroundColor(.orange)
                            .fixedSize(horizontal: false, vertical: true)
                        Button("Fix check") { reveal(issue.focus, proxy: proxy) }
                    } else if original != nil && draft != original {
                        facts("Unsaved configuration")
                    }
                    Spacer()
                    Button("Cancel") { if model.canDiscardEdits() { finish(nil) } }.keyboardShortcut(.cancelAction)
                    Button("Save configuration…") { save() }
                        .desktopAction(.primary)
                        .disabled(stale || draft.issue != nil || model.pending != nil || !model.storageAvailable)
                }.padding(12)
            }
            .onChange(of: addedCheck) { id in
                if let id { reveal(CheckFocus(id: id, field: .name), proxy: proxy) }
            }
        }
        .onAppear { if original == nil { original = draft } }
        .protectEdits(model, name: "configuration", when: original != nil && draft != original)
    }

    private func reveal(_ target: CheckFocus, proxy: ScrollViewProxy) {
        if target.field != .name && target.field != .purpose { expandedChecks.insert(target.id) }
        Task { @MainActor in
            await Task.yield()
            guard draft.checks.contains(where: { $0.id == target.id }) else { return }
            proxy.scrollTo(target, anchor: .center)
            focused = target
        }
    }

    @ViewBuilder private var fields: some View {
        Text(draft.base.isNull ? "First configuration" : "Editing from revision \(countText(draft.revision))").font(.headline)
        facts("Choose the instructions a writer should read and any checks you want to offer. Existing tickets keep their settings.")
        if stale {
            Text("The original settings changed or are unavailable. Refresh or copy your edits before closing.").foregroundColor(.orange)
            facts(draft.project["repository_path"].text)
            if let scope {
                Button("Discard edits and load latest configuration…") {
                    guard model.canDiscardEdits() else { return }
                    draft = ConfigurationDraft(scope)
                    original = draft
                }.desktopAction(.destructive)
            }
        }
        if let scope, !stale {
            GuideChooser(project: scope.project, paths: $draft.guidance, model: model)
        }
        multiline("Guidance files · optional · one path per line from the project root", $draft.guidance)
        facts("Use committed files up to 256 KB each. Conversation profiles need the latest configuration.")
        Picker("Testing coverage", selection: $draft.coverage) {
            Text("Minimal").tag("minimal")
            Text("Moderate").tag("moderate")
            Text("Extensive").tag("extensive")
        }
        multiline("Documentation policy · required", $draft.policy)
        facts("Tell the writer when to update guides or explain why they can stay as they are.")
        if draft.policy.trimmed.utf8.count > 3584 {
            Text("\(draft.policy.trimmed.utf8.count) of 4,096 bytes").foregroundColor(.orange)
        }
        checkEditors
    }

    @ViewBuilder private var checkEditors: some View {
        Text("Checks · optional").font(.headline)
        facts("Choose checks on each ticket. Editing or saving here runs nothing. Only add commands you trust.")
        ForEach($draft.checks) { $check in
            let id = check.id
            GroupBox {
                VStack(alignment: .leading) {
                    CheckEditor(check: $check, advanced: Binding(get: { expandedChecks.contains(id) }, set: { value in
                        if value { expandedChecks.insert(id) } else { expandedChecks.remove(id) }
                    }), focus: $focused)
                    Button("Remove check") {
                        expandedChecks.remove(id)
                        draft.checks.removeAll { $0.id == id }
                    }
                        .accessibilityLabel("Remove check \(check.name)")
                }.padding(4)
            }
        }
        HStack {
            Button("Add check") { addCheck(CheckDraft()) }
            Menu("Add from template") {
                Button("Swift package tests · swift test") {
                    addCheck(CheckDraft(name: "swift-tests", purpose: "Run Swift package tests.",
                                        program: "swift", arguments: ["test"]))
                }
                Button("Rust tests · cargo test --offline") {
                    addCheck(CheckDraft(name: "rust-tests", purpose: "Run Rust tests with cached dependencies.",
                                        program: "cargo", arguments: ["test", "--offline"]))
                }
                Button("Node project tests · npm test") {
                    addCheck(CheckDraft(name: "node-tests", purpose: "Run the project’s npm test script.",
                                        program: "npm", arguments: ["test"]))
                }
            }.fixedSize()
            DesktopHelp("Check templates", "Choose a template for your project and review the program, each argument and the folder. Running project tests can execute project code and download dependencies.")
        }.disabled(draft.checks.count >= 32)
    }

    private func addCheck(_ check: CheckDraft) {
        draft.checks.append(check)
        addedCheck = check.id
    }

    private func save() {
        guard let scope, !stale, draft.issue == nil else { return }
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
            finish($0)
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

private struct ProfileDraft: Equatable {
    let original, project: J
    var name: String
    var choice: ModelChoice
    var instructions = ""
    var clearInstructions = false

    init(profile: J, project: J) {
        original = profile
        self.project = project
        name = profile["display_name"].text
        choice = profile.isNull ? ModelChoice(provider: "codex") : ModelChoice(profile["current_revision"])
    }

    var clearing: Bool {
        !original.isNull && instructions.isEmpty &&
            original["current_revision"]["instructions_hash"].text != desktopDigest("")
    }

    var issue: String? {
        if !(1...120).contains(name.trimmed.unicodeScalars.count) { return "Enter a name of up to 120 characters." }
        if !choice.valid { return "Check the model and effort." }
        if instructions.utf8.count > 32 * 1024 { return "Shorten the instructions to 32,768 bytes." }
        if clearing && !clearInstructions { return "Enter the full instructions or confirm removal." }
        return nil
    }
}

@MainActor
private struct ProfileEditor: View {
    @ObservedObject var model: DesktopModel
    @EnvironmentObject private var inspections: ProviderInspections
    let scope: WriterScope?
    @State var draft: ProfileDraft
    let finish: (J?) -> Void
    @State private var needsReview = false

    private var issue: String? {
        if let issue = draft.issue { return issue }
        guard let check = inspections.results[draft.choice.provider]?.check(draft.choice),
              !check["writer_profile_issue"].text.isEmpty else { return nil }
        return settingsIssue(check, mode: "writer")
    }

    private var stale: Bool {
        guard let scope, draft.project.id == scope.project.id,
              draft.project["repository_identity"] == scope.project["repository_identity"],
              draft.project["repository_path"] == scope.project["repository_path"],
              draft.project["base_revision"] == scope.project["base_revision"] else { return true }
        return !draft.original.isNull && !scope.profiles.contains(draft.original)
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 10) { fields }.padding(16)
        }
        Divider()
        HStack {
            if let issue { facts(issue) }
            else if model.editedForm != nil { facts("Unsaved writer profile") }
            Spacer()
            Button("Cancel") { if model.canDiscardEdits() { finish(nil) } }.keyboardShortcut(.cancelAction)
            Button("Save writer profile…") { save() }
                .desktopAction(.primary)
                .disabled(issue != nil || stale || needsReview || model.pending != nil || !model.storageAvailable)
        }.padding(12)
        .protectEdits(model, name: "writer profile", value: draft)
        .onAppear { checkPending() }
        .onChange(of: model.busy) { busy in if !busy { checkPending() } }
    }

    @ViewBuilder private var fields: some View {
        Text(draft.original.isNull ? "New writer" : "Edit writer").font(.headline)
        TextField("Profile name · up to 120 characters", text: $draft.name)
        ModelFields(model: model, choice: $draft.choice, writer: true)
        LocalPreview(model: model, selections: [draft.choice], title: "Check writer locally")
        instructions
        if stale {
            Text("The original project or profile changed or is unavailable. Refresh or copy your edits before closing.").foregroundColor(.orange)
            facts(draft.project["repository_path"].text)
        }
        if needsReview {
            Text("Check the earlier profile creation before creating another. Use the saved request to resend the same operation if needed.")
            if model.pending == nil {
                Button("I checked the profiles and still want a new one") { needsReview = false }
            }
        }
    }

    @ViewBuilder private var instructions: some View {
        facts("The writer keeps a conversation and may edit its authorized workspace. Use your provider CLI to sign in. Keep credentials out of instructions.")
        multiline("Writer instructions · \(draft.instructions.utf8.count) of 32,768 bytes", $draft.instructions)
            .onChange(of: draft.instructions) { _ in draft.clearInstructions = false }
        if !draft.original.isNull {
            facts("Saved instructions are hidden. Enter them in full. Changing instructions, provider, model or effort creates a revision that needs verification.")
            if draft.clearing {
                Toggle("Clear the saved instructions on this revision", isOn: $draft.clearInstructions)
            } else if desktopDigest(draft.instructions) == draft.original["current_revision"]["instructions_hash"].text {
                facts("The instructions match the saved revision.")
            }
        }
    }

    private func checkPending() {
        guard draft.original.isNull, let pending = model.pending, pending.projectID == draft.project.id,
              let command = pending.request?.body?["command"], command["kind"] == "save_agent_profile",
              command["profile_id"].isNull else { return }
        needsReview = true
    }

    private func save() {
        guard let scope, issue == nil, !stale, !needsReview else { return }
        var input = draft.choice.payload
        input["display_name"] = .string(draft.name.trimmed)
        input["instructions_text"] = .string(draft.instructions)
        let command: J = ["kind": "save_agent_profile", "profile": input, "profile_id": draft.original["id"],
                          "expected_version": draft.original["version"]]
        let change = draft.original.isNull ? "Create a writer that can edit its assigned workspace" :
            "Edit \(draft.original["display_name"].text) at version \(countText(draft.original["version"]))"
        let detail = "\(change)\n\(draft.name.trimmed) · \(modelSummary(input))\n\nInstructions\n" +
            (draft.instructions.isEmpty ? "None" : draft.instructions) +
            "\n\nSaving does not run the writer. New revisions require separate verification and activation."
        scope.submit(model, command, "Save writer profile", detail) { finish($0) }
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
private struct ModelFields: View {
    @ObservedObject var model: DesktopModel
    @EnvironmentObject private var inspections: ProviderInspections
    @Binding var choice: ModelChoice
    let writer: Bool
    @StateObject private var lookup = ProviderLookup()
    @State private var selections: [String: ModelChoice] = [:]

    private func selectProvider(_ provider: String) {
        guard provider != choice.provider else { return }
        selections[choice.provider] = choice
        choice = selections[provider] ?? ModelChoice(provider: provider)
    }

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
                Picker("Provider", selection: Binding(get: { choice.provider }, set: { selectProvider($0) })) {
                    Text("Codex").tag("codex")
                    Text("Claude").tag("claude")
                    if writer { Text("Antigravity (AGY)").tag("agy") }
                }.frame(maxWidth: 210)
                Text(verbatim: choice.model.isEmpty ? "Enter a model in Advanced" : choice.model)
                    .textSelection(.enabled)
                Picker("Effort", selection: $choice.effort) {
                    ForEach(efforts, id: \.self) { effort in Text(verbatim: effort.readable).tag(effort) }
                }.frame(maxWidth: 150)
            }
            let recommended = ModelChoice(provider: choice.provider)
            if let item = inspections.results[choice.provider] {
                if item.compatible(recommended, mode: "writer") || (!writer && item.compatible(recommended, mode: "trip")) {
                    let mode = item.compatible(recommended, mode: "writer") ? "Single agent" : "TRIP"
                    facts("Supported \(mode) preset · " + modelSummary(recommended.payload))
                    if choice.payload != recommended.payload {
                        Button(choice.model.trimmed == recommended.model ? "Use High effort" : "Use \(recommended.model) at High effort") {
                            choice = recommended
                        }
                    }
                } else if !item.version.isEmpty {
                    facts("No supported preset confirmed. Review compatibility in Overview.")
                }
            } else {
                facts("Suggested settings. Check locally to confirm support for this version.")
            }
            DisclosureGroup("Advanced model settings") {
                TextField("Exact model ID", text: $choice.model)
                    .accessibilityLabel("\(providerName(choice.provider)) exact model ID")
                suggestions
            }
            if !choice.model.trimmed.isEmpty && !choice.valid {
                Text("Use plain model and effort IDs of up to 128 bytes. Use letters, digits or . _ - : / [ ] and no leading hyphen.")
            }
        }
        .onChange(of: choice.provider) { _ in lookup.reset() }
        .onDisappear { lookup.reset() }
    }

    private var efforts: [String] {
        let values = ["low", "medium", "high", "xhigh", "max"] + (choice.provider == "codex" ? ["ultra"] : [])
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
private func writerActivationIssue(_ model: DesktopModel, admission: J, task: J, writer: J) async throws -> String? {
    guard let evidence = writerEvidence(model.state, admission: admission, task: task, writer: writer),
          evidence["status"] == "supported", !evidence["version"].text.isEmpty,
          writer["id"] == admission["profile_revision_id"], task["id"] == admission["probe_task_id"] else {
        return "No matching writer evidence. Refresh and review the latest test in Writer profiles."
    }
    let (installation, check) = try await inspectSelection(writer, model: model)
    if let issue = try writerProbeIssue(installation, check: check) { return issue }
    if evidence["version"] != installation["executable_version"] {
        return "The CLI changed after verification. Test the writer again before activation."
    }
    return nil
}

@MainActor
func preflightWriterActivation(_ model: DesktopModel, admission: J, task: J, writer: J, submit: @escaping () -> Void) {
    let revision = model.state["revision"], identity = model.identity, page = model.page
    let project = model.projectID, ticket = model.taskID
    Task {
        do {
            let issue = try await writerActivationIssue(model, admission: admission, task: task, writer: writer)
            guard revision == model.state["revision"], identity == model.identity, page == model.page,
                  project == model.projectID, ticket == model.taskID else { throw DesktopError.stale }
            if let issue { model.showError(issue) } else { submit() }
        } catch is CancellationError {
            return
        } catch {
            model.showError(error.localizedDescription)
        }
    }
}

func writerTestStatus(_ task: J, project: J, decisions: [J]) -> String {
    let run = task["workflow"]["run"]
    switch task["lifecycle"].text {
    case "ready":
        if task["attention"] == "run_next_requested" { return "Preparing this test only. Agent work will wait for Continue." }
        let queue = TicketQueueState(task: task, project: project, decisions: decisions)
        if queue.canPrepare {
            return "Test queued. Automatic start is off. Open the test in Decisions and choose Prepare this test only. Continue is a separate step and can use credits."
        }
        if queue.decision["reason_code"] == "scheduler.queue_paused" {
            return "Test queued. Automatic start is off. Refresh to check whether this test can be prepared."
        }
        let start = project["queue_paused"].flag ? "Automatic start is off." : "Automatic start is on."
        return "Test queued. \(start) \(queue.progress.message)."
    case "done":
        return run["stage"] == "probe_evidence_recorded" && !run["attempt_id"].text.isEmpty
            ? "Test passed. Review the result before activating this writer."
            : "Test ended without a verified result. Review the test in Decisions."
    case "cancelled": return "Test cancelled."
    default:
        if run["stage_reason"].text.hasPrefix("The probe did not prove the profile:") || task["active_attempt"]["status"] == "failed" {
            return "Test failed. Open the test in Decisions to review what happened."
        }
        if ["blocked", "needs_action", "review_blocked"].contains(run["stage"].text) {
            return "Test needs attention. Open the test in Decisions."
        }
        if run["stage"] == "waiting_to_start" && task["active_attempt"]["status"] == "held" {
            return "Test prepared. Open the test in Decisions to review Continue. Starting can use provider credits."
        }
        return task["lifecycle"] == "in_progress" ? "Test in progress." : "Test · " + task["lifecycle"].text.readable
    }
}

@MainActor
private struct AdmissionPanel: View {
    @ObservedObject var model: DesktopModel
    @EnvironmentObject private var inspections: ProviderInspections
    @Environment(\.openTestFromDraft) private var openTestFromDraft
    let scope: WriterScope
    let writer, config: J
    @State private var receipt: J = .null
    @State private var checkingPreparation = false
    @State private var preparationIssue = ""
    @State private var checkingWriter = false
    @State private var probeIssue = ""
    @State private var checkingActivation = false

    private var inspecting: Bool {
        checkingPreparation || checkingWriter || checkingActivation || !inspections.checking.isEmpty
    }

    private var blocked: Bool {
        inspecting || model.pending != nil || !model.storageAvailable
    }

    private var localMismatch: Bool {
        let choice = ModelChoice(writer)
        guard let result = inspections.results[choice.provider], result.check(choice) != nil else { return false }
        return !result.compatible(choice, mode: "writer")
    }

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
        let matches = model.state["tasks"].items.filter { $0.id == id }
        guard !id.isEmpty, matches.count == 1, let task = matches.first,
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
            .onChange(of: inspections.checking) { providers in
                if providers.contains(writer["provider"].text) {
                    preparationIssue = ""
                    probeIssue = ""
                }
            }
        if awaitingSnapshot {
            Text("Waiting for the matching verification record. Refresh before continuing.")
            DisclosureGroup("Receipt details") {
                facts("Receipt · \(receipt["state"].text.readable) · admission \(receipt["entity_id"].text)")
                if !receipt["detail"]["probe_task_id"].isNull {
                    facts("Probe ticket " + receipt["detail"]["probe_task_id"].text)
                }
            }
            Button("Review current project records instead") { receipt = .null }.disabled(model.refreshing)
        } else if admission.isNull {
            Text("Check this writer and configuration together. Preparing verification won’t use model credits.")
            prepare
        } else {
            let task = probe
            if admission["state"] == "pending" {
                if !task.isNull { probeStatus(task) }
            } else {
                Text(verbatim: "Verification · " + admission["state"].text.readable)
            }
            if admission["state"] == "pending", scope.execution["admissions"].items.contains(where: {
                $0["profile_revision_id"] == writer["id"] && $0["execution_config_revision_id"] == config["id"] && $0["state"] == "activated"
            }) {
                facts("Your previous activation remains in place. Activating this replacement can prevent older tickets from resuming. Finish those tickets first.")
            }
            switch admission["state"].text {
            case "invalidated":
                prepare
            case "pending":
                pending(task)
            case "activated":
                facts("Activated \(admission["activated_at"].localTime). Changes to the tool, account or project settings may require a new test.")
                if !task.isNull { evidenceSummary(task) }
                if let parked = model.parkedTicket, parked.scope.projectID == scope.project.id,
                   model.forms(.ticket).contains(parked), !model.ticketHasEdits {
                    facts("Use the draft action above to return to your ticket.")
                } else if model.returnPage == .tickets {
                    Button("Return to my ticket") { model.goBack() }.desktopAction(.primary)
                } else if !model.ticketHasEdits {
                    Button("New Single agent ticket") {
                        model.newWriterTicket(project: scope.project.id, revision: scope.revision,
                                              profile: writer.id, configuration: config.id)
                    }
                    .desktopAction(.primary)
                    .disabled(model.newTicketBlock != nil || localMismatch)
                    if let reason = model.newTicketBlock { facts(reason) }
                }
                prepare
            default:
                Text("Verification status unknown. Refresh before continuing.")
            }
            DisclosureGroup("Verification details") {
                facts("Admission \(admission.id) · updated \(admission["updated_at"].localTime)\n" + bindingDetails)
                if !admission["state_reason"].text.isEmpty { facts(admission["state_reason"].text) }
            }
        }
        if localMismatch {
            Text("Verification needs compatible settings. Edit the writer or fix the installation, then choose Check writer locally.")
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
        .desktopAction(replacing || admission["state"] == "pending" ? .secondary : .primary)
        .disabled(blocked || localMismatch)
        .task(id: checkingPreparation) {
            guard checkingPreparation else { return }
            defer { checkingPreparation = false }
            do {
                let result = try await inspections.verifyWriter(writer, model: model)
                try Task.checkCancellation()
                if let reason = result.issue {
                    preparationIssue = "Verification unavailable. " + reason
                    return
                }
                var fields: J = ["kind": "prepare_profile_admission", "profile_revision_id": writer["id"],
                                 "execution_config_revision_id": config["id"]]
                if replacing { fields["replace_admission_id"] = admission["id"] }
                let detail = replacing
                    ? "Prepare a new test. The current verification stays active until you activate the replacement. Older tickets may then be unable to resume."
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
        GroupBox {
            VStack(alignment: .leading, spacing: 8) {
                Text(verbatim: writerTestStatus(task, project: scope.project, decisions: model.state["decisions"].items))
                    .fixedSize(horizontal: false, vertical: true)
                facts(task["title"].text)
                if model.ticketHasEdits {
                    if let openTestFromDraft {
                        Button("Save draft and open test") {
                            openTestFromDraft(scope.revision, scope.project.id, task.id)
                        }.desktopAction(.navigation)
                    } else {
                        facts("Return to your ticket to save the draft before opening this test.")
                    }
                } else {
                    Button("Open test in Decisions") {
                        model.openOverview(.decisions, revision: scope.revision, project: scope.project.id, task: task.id)
                    }.desktopAction(.navigation)
                }
                if !run["stage_reason"].text.isEmpty {
                    DisclosureGroup("Test details") { facts(run["stage_reason"].text) }
                }
                evidenceSummary(task)
            }.frame(maxWidth: .infinity, alignment: .leading).padding(6)
        }
    }

    @ViewBuilder private func evidenceSummary(_ task: J) -> some View {
        if let evidence = writerEvidence(model.state, admission: admission, task: task, writer: writer) {
            facts("Recorded writer evidence · \(evidence["status"].text.readable) · \(evidence["version"].text) · \(evidence["checked_at"].localTime). Current account access is checked separately.")
            if let item = inspections.results[writer["provider"].text], !item.version.isEmpty,
               item.version != evidence["version"].text {
                Text("The installed version changed. Test this writer again before using it.")
            }
        }
    }

    @ViewBuilder private func pending(_ task: J) -> some View {
        let run = task["workflow"]["run"]
        let canProbe = admission["probe_available"].flag && admission.fields["probe_unavailable_reason"] == J.null
        let recorded = task["lifecycle"] == "done" && run["stage"] == "probe_evidence_recorded" &&
            !run["attempt_id"].text.isEmpty
        if !admission["probe_task_id"].isNull && task.isNull {
            Text("The test could not be matched to this project, writer and configuration. Refresh or inspect Diagnostics.")
        } else if admission["probe_task_id"].isNull || task["lifecycle"] == "done" || task["lifecycle"] == "cancelled" {
            if recorded { activation(task) }
            if canProbe {
                queueTest(task, recorded: recorded)
            } else if !recorded {
                unavailable
            }
        }
    }

    @ViewBuilder private func queueTest(_ task: J, recorded: Bool) -> some View {
        Group {
            let warning = "The test can read and edit a separate copy. Your original folder stays protected. Starting or resuming the test can use account quota, including multiple paid requests."
            facts(warning)
            let pickup = scope.project["queue_paused"].flag
                ? "Automatic start is off. After queuing, open the test in Decisions to prepare just this test."
                : "Automatic start is on. The test may start as soon as you queue it."
            facts(pickup)
            if !probeIssue.isEmpty {
                Text(verbatim: probeIssue)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }
            if task["lifecycle"] == "done" {
                facts("A new test replaces the pending evidence. Test again if the CLI or account changed.")
            }
            Button(checkingWriter ? "Checking writer version…" : "Review and queue test…") {
                checkingWriter = true
                probeIssue = ""
            }
            .desktopAction(recorded ? .secondary : .primary)
            .disabled(blocked || localMismatch)
            .task(id: checkingWriter) {
                guard checkingWriter else { return }
                defer { checkingWriter = false }
                do {
                    let result = try await inspections.verifyWriter(writer, model: model)
                    try Task.checkCancellation()
                    if let reason = result.issue {
                        probeIssue = "Test unavailable. " + reason
                        return
                    }
                    let fields: J = ["kind": "probe_profile_admission", "admission_id": admission["id"]]
                    scope.submit(model, fields, "Queue writer test",
                                 warning + "\n" + pickup + "\n\nInstalled version \(result.version)\n" +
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

    @ViewBuilder private func activation(_ task: J) -> some View {
        let evidence = writerEvidence(model.state, admission: admission, task: task, writer: writer)
        let version = evidence?["version"].text ?? ""
        let observed = inspections.results[writer["provider"].text]?.version ?? ""
        let changed = !observed.isEmpty && version != observed
        let missing = version.isEmpty || evidence?["status"] != "supported"
        if missing { Text("No matching writer evidence. Refresh and review the latest test.") }
        facts("Activate with the saved test. This starts no session and can replace an earlier activation for this pair.")
        Button(checkingActivation ? "Checking version…" : "Activate writer…") { checkingActivation = true }
            .desktopAction(.primary)
            .disabled(blocked || localMismatch || missing || changed)
            .task(id: checkingActivation) {
                guard checkingActivation else { return }
                defer { checkingActivation = false }
                do {
                    let issue = try await writerActivationIssue(model, admission: admission, task: task, writer: writer)
                    try Task.checkCancellation()
                    if let issue { model.showError(issue); return }
                    let fields: J = ["kind": "activate_profile_admission", "admission_id": admission["id"]]
                    scope.submit(model, fields, "Activate writer",
                        "Reuse this test for this pair. Replacing an earlier activation can prevent older tickets from resuming. No work is queued.\n\n" +
                        bindingDetails + "\nAdmission \(admission.id)\nTest \(task.id) · attempt \(task["workflow"]["run"]["attempt_id"].text)") {
                        receipt = $0
                    }
                } catch {
                    if !Task.isCancelled { model.showError(error.localizedDescription) }
                }
            }
    }

    private var unavailable: some View {
        let reason = admission["probe_unavailable_reason"].text
        return VStack(alignment: .leading, spacing: 6) {
            Text("Test unavailable. Review this verification and refresh before preparing again.")
            if !reason.isEmpty { DisclosureGroup("Details") { facts(reason) } }
            prepare
        }
    }
}

private struct InspectionRow: Identifiable {
    let id = UUID()
    var included: Bool
    var choice: ModelChoice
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

    func compatible(_ choice: ModelChoice, mode: String) -> Bool {
        guard let check = check(choice), check.fields[mode + "_profile_issue"] == J.null else { return false }
        do { return try versionIssue(installation, mode: mode) == nil }
        catch { return false }
    }
}

private let providerIDs = ["codex", "claude", "agy"]

// These observations survive tab and snapshot changes. Launches always inspect afresh.
@MainActor
private final class ProviderInspections: ObservableObject {
    @Published private(set) var results: [String: ProviderObservation] = [:]
    @Published private(set) var previous: [String: ProviderObservation] = [:]
    @Published private(set) var checking = Set<String>()
    @Published private(set) var failures: [String: String] = [:]
    @Published var rows: [InspectionRow] = []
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
        rows = []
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
                _ = try await refresh(choices, model: model)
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

    func verifyWriter(_ writer: J, model: DesktopModel) async throws -> (version: String, issue: String?) {
        let choice = ModelChoice(writer)
        guard checking.isEmpty, choice.valid else { throw DesktopError.stale }
        checking = [choice.provider]
        defer { checking = [] }
        let fresh: [String: ProviderObservation]
        do {
            fresh = try await refresh([choice], model: model)
        } catch {
            if !Task.isCancelled { recordFailedRefresh(error) }
            throw error
        }
        try Task.checkCancellation()
        guard let item = fresh[choice.provider], let check = item.check(choice) else { throw DesktopError.invalid }
        if let issue = try writerProbeIssue(item.installation, check: check) { return (item.version, issue) }
        let issue = choice.provider == "agy" ? agyProbeIssue(item.installation, status: item.agy) : nil
        return (item.version, issue)
    }

    private func refresh(_ choices: [ModelChoice], model: DesktopModel) async throws -> [String: ProviderObservation] {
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
        return fresh
    }
}

@MainActor
private struct ProviderInspection: View {
    @ObservedObject var model: DesktopModel
    @EnvironmentObject private var inspections: ProviderInspections

    private var selections: [ModelChoice] { inspections.rows.filter(\.included).map(\.choice) }

    var body: some View {
        CompatibilityUpdates(model: model, status: $inspections.compatibility) {
            inspections.invalidateChecks()
            model.refresh()
        }.id(model.identity?.incarnation)
        let stale = providerIDs.filter { inspections.previous[$0] != nil }
        HStack {
            Text("Installed providers").font(.title2.bold()).accessibilityAddTraits(.isHeader)
            DesktopHelp("Local checks", "The service checks its own CLI environment. Sign in through your usual CLI as the user running LLMRelay. Model access, folder trust and project permissions are checked separately.")
            Spacer()
            Button(inspections.checking.isEmpty ? (stale.isEmpty ? "Check all locally" : "Recheck all locally") : "Checking…") {
                inspections.check(providerIDs.map { ModelChoice(provider: $0) }, model: model)
            }.desktopAction(.primary).disabled(!inspections.checking.isEmpty)
        }
        if !stale.isEmpty {
            Text(verbatim: "Previous checks need refreshing · " + stale.map(providerName).joined(separator: ", "))
        }
        facts("Free · No model requests, installations or project changes. Sign-in stays in your usual provider CLI.")
        if model.project.isNull {
            Text("Choose a project above to check editing access. You can inspect installed providers now.")
        }
        ForEach(providerIDs, id: \.self) { provider in
            ProviderRow(model: model, provider: provider)
        }
        let installations = providerIDs.compactMap { inspections.results[$0]?.installation }
        ProviderUpgrade(installations: installations, state: model.state,
                        conversationVersions: inspections.conversationVersions)
        DisclosureGroup("Compare model settings") {
            modelComparison
        }
        .onAppear {
            guard inspections.rows.isEmpty else { return }
            let proofs = model.state["provider_validation"]["proofs"].items
            inspections.rows = ["codex", "claude"].map { name in
                let proof = proofs.first { $0["provider"].text == name }
                return InspectionRow(included: proof != nil,
                                     choice: proof.map { ModelChoice($0) } ?? ModelChoice(provider: name))
            }
        }
    }

    private var modelComparison: some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach($inspections.rows) { $row in
                let id = row.id
                HStack {
                    Toggle("Include", isOn: $row.included)
                        .accessibilityLabel("Include \(modelSummary(row.choice.payload))")
                    Spacer()
                    Button("Remove") { inspections.rows.removeAll { $0.id == id } }
                        .accessibilityLabel("Remove \(modelSummary(row.choice.payload))")
                }
                ModelFields(model: model, choice: $row.choice, writer: false)
                Divider()
            }
            Button("Add a model") {
                inspections.rows.append(InspectionRow(included: true, choice: ModelChoice(provider: "codex")))
            }.disabled(inspections.rows.count >= 8)
            if selections.isEmpty || selections.contains(where: { !$0.valid }) {
                facts("Include at least one model and enter an exact ID in each included row.")
            } else if duplicates {
                Text("Include each provider, model and effort combination once.")
            } else {
                LocalPreview(model: model, selections: selections, title: "Compare locally")
            }
        }.padding(6).frame(maxWidth: .infinity, alignment: .leading)
    }

    private var duplicates: Bool {
        let values = selections.map(\.payload)
        return values.indices.contains { values[..<$0].contains(values[$0]) }
    }
}

@MainActor
private struct LocalPreview: View {
    @ObservedObject var model: DesktopModel
    @EnvironmentObject private var inspections: ProviderInspections
    let selections: [ModelChoice]
    let title: String

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack {
                Button(inspections.checking.isEmpty ? title : "Checking…") {
                    inspections.check(selections, model: model)
                }.disabled(!inspections.checking.isEmpty || !selections.allSatisfy(\.valid))
                facts("Free · No model requests")
            }
            ForEach(selections, id: \.self) { choice in
                if let error = inspections.failures[choice.provider] { Text(verbatim: error) }
                if let item = inspections.results[choice.provider] {
                    if let check = item.check(choice) {
                        let listed = check["model_listed"]
                        let status = listed == true ? "Listed locally" : listed == false ? "Not listed locally" : "Local catalog unknown"
                        InstallationFacts(item: item, choice: choice)
                        if !item.version.isEmpty {
                            facts(status + " · A local check can’t confirm access to this model.")
                        }
                    } else {
                        facts("Settings changed. Check this selection before verification.")
                    }
                }
            }
        }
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
        return "\(installation["executable_version"].text) requires a separate copy. Choose Separate copy in Workflow."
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
private func settingsIssue(_ check: J, mode: String) -> String {
    let issue = check[mode + "_profile_issue"].text
    guard !issue.isEmpty, let model = recommendedAgentModel(check["provider"].text),
          issue.contains(model), issue.contains("high effort") else { return issue }
    let effort = check["effort"].text
    if check["model"].text == model && !effort.isEmpty && effort != "high" {
        return "\(providerName(check["provider"].text)) needs High effort for \(model). You chose \(effort.readable)."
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
    // A signed release may independently qualify diagnostics and managed roles.
    return ["unchecked", "cli_available", "authentication_required", "undetermined"].contains(item["sign_in"].text)
}

private extension ProviderObservation {
    var version: String { installation["executable_version"].text }
    var provider: String { installation["provider"].text }

    var installationIssue: String {
        if installation["executable_path"].text.isEmpty {
            return "LLMRelay can’t find \(providerName(provider)). Check that the tool is installed for this Mac account, then check again. Sign-in hasn’t been checked."
        }
        return "LLMRelay found \(providerName(provider)) but couldn’t read its version. Check the installation, then check again."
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
            if provider == "claude" && installation["guidance"].text ==
                "Claude Code sign-in is unavailable to this service. Sign in through Claude Code as the user running LLMRelay, then inspect again." {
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
                if !model.project.isNull {
                    projectSummary
                }
            }.frame(maxWidth: .infinity, alignment: .leading).padding(6)
        }
    }

    @ViewBuilder private var projectSummary: some View {
        let roles = RunRole.tripOrder.filter { model.project["settings"]["roles"][$0]["provider"].text == provider }
        if !roles.isEmpty {
            facts("Project TRIP roles · " + roles.map { desktopWords($0).capitalized }.joined(separator: ", ") +
                  " · Project setup " + model.project["trip"]["readiness"].text.readable)
        } else {
            facts("No TRIP roles assigned in project settings.")
        }
        if let scope = WriterScope(model) {
            let writers = scope.profiles.map { $0["current_revision"] }.filter {
                $0["provider"].text == provider && $0["purpose"] == "workspace_writer" && !$0.id.isEmpty
            }
            let activated = scope.execution["admissions"].items.filter { admission in
                admission["state"] == "activated" && writers.contains { $0.id == admission["profile_revision_id"].text }
            }
            if !activated.isEmpty {
                facts("\(activated.count) recorded writer \(activated.count == 1 ? "activation" : "activations"). Check the exact profile and configuration before use.")
            } else {
                facts(writers.isEmpty ? "Add a writer in Writer profiles to use Single agent." :
                    "Writer unverified in recent records. Choose the writer and configuration in Writer profiles.")
            }
        } else {
            facts("Project writer settings unavailable. Refresh to check again.")
        }
        HStack {
            Button("Writer profiles") { model.openProviders(.writers) }
            Button("Verification history") { model.openProviders(.verification) }
            if !model.ticketHasEdits {
                Button("TRIP setup") { model.navigate(.projects) }
                if provider == "codex" {
                    Button("Conversations") { model.navigate(.conversations) }
                }
            }
        }.desktopAction(.navigation)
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
                Text(verbatim: "Conversations · " + ConversationSupport.status(
                    provider: item.provider, version: item.version, versions: inspections.conversationVersions,
                    reason: installation["conversation_unavailable_reason"].text))
                if let checked = item.agy.fields["gemini_quota_checked_at"], checked.timestampDate != nil {
                    facts("Quota checked " + checked.localTime)
                }
                ForEach(item.quota, id: \.self) { line in facts(line) }
            }
            if item.agy["runtime"] == "interactive_role_tools_observed" {
                facts("During verification, open /mcp in the managed terminal. Close the panel and return keyboard control when the LLMRelay tools appear.")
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
    @StateObject private var inspections = ProviderInspections()

    var body: some View {
        HStack {
            Button(inspections.checking.isEmpty ? "Check Codex locally" : "Checking…") {
                inspections.check([ModelChoice(ConversationSupport.selection)], model: model)
            }.disabled(!inspections.checking.isEmpty).onDisappear { inspections.cancel() }
            facts("Free · No model requests")
        }
        if let error = inspections.failures["codex"] { Text(verbatim: error) }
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
                        if !Task.isCancelled { inspections.compatibility = status }
                    } catch {
                        if !Task.isCancelled { inspections.compatibility = .null }
                    }
                }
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
        Text("Recorded ticket usage").font(.headline)
        if model.project.isNull {
            Text("Choose a project above to see recorded tokens by ticket.")
        } else {
            let tickets = model.state["tasks"].items.filter { $0["project_id"].text == model.projectID }
            let measured = tickets.filter {
                let usage = $0["observed_usage"]
                return usage["status"] == "observed" && (usage["counters"]["total_tokens"].number ?? -1) >= 0
            }
            if tickets.isEmpty {
                Text("No tickets in this project yet. Usage appears after a provider reports it.")
            } else {
                facts("Usage reported for \(measured.count) of \(tickets.count) tickets. Missing or partial counts can’t show the full cost.")
                if !measured.isEmpty {
                    DisclosureGroup("Tokens by ticket") {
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
        return rows.filter { $0["task_id"].isNull }
    }

    var body: some View {
        Text("Project verification").font(.title2.bold()).accessibilityAddTraits(.isHeader)
        if model.project.isNull {
            Text("Choose a project above to check editing access and see the settings tested.")
        } else {
            facts("Past results apply to the settings shown. The service checks access again before work starts.")
            Text("Single agent").font(.headline)
            if let scope = WriterScope(model) {
                let admissions = scope.execution["admissions"].items
                if admissions.isEmpty {
                    Text("No writer checks yet. Select a saved writer and configuration to verify them together.")
                }
                ForEach(admissions, id: \.id) { admission in
                    writerCheck(admission, scope: scope)
                }
                if admissions.count == 50 { facts("Showing the latest 50 writer records.") }
            } else {
                Text("Writer records unavailable. Choose Refresh to try again.")
            }
            Button("Open Writer profiles") { model.openProviders(.writers) }.desktopAction(.navigation)
            Divider()
            tripChecks
        }
        Divider()
    }

    private func writerCheck(_ admission: J, scope: WriterScope) -> some View {
        let revision = admission["profile_revision_id"].text
        let writer = scope.profiles.first { $0["current_revision"].id == revision }
        let config = scope.configs.first { $0.id == admission["execution_config_revision_id"].text }
        let title = writer.map { $0["display_name"].text + " · " + modelSummary($0["current_revision"]) }
            ?? "Earlier writer revision"
        let settings = config.map { "Configuration \(countText($0["revision"]))" } ?? "Earlier configuration"
        return VStack(alignment: .leading, spacing: 3) {
            Text(verbatim: title + " · " + admission["state"].text.readable)
            facts(settings + " · " + admission["updated_at"].localTime)
            DisclosureGroup("Details") {
                facts("Writer \(revision)\nConfiguration \(admission["execution_config_revision_id"].text)\nVerification \(admission.id)")
                if !admission["state_reason"].text.isEmpty { facts(admission["state_reason"].text) }
            }
        }
    }

    @ViewBuilder private var tripChecks: some View {
        let checks = runtimeChecks
        let rules = model.state["production_role_restrictions"].items
        Text("TRIP project roles").font(.headline)
        ForEach(rules.indices, id: \.self) { index in
            let rule = rules[index]
            Text(verbatim: "Standing rule · \(providerName(rule["provider"].text)) · \(rule["role"].text.readable)")
            if rule["provider"] == "codex" && rule["role"] == "implementer" {
                facts("Editing requires proof that this profile can write in its assigned workspace and continue the same session. Approvals remain separate.")
            }
            DisclosureGroup("Rule details") { facts(rule["reason"].text) }
        }
        if checks == nil {
            Text("Project role checks unavailable. Refresh and review TRIP setup.")
        } else if checks?.isEmpty == true {
            Text("No project role checks in the current setup. Open TRIP setup to verify the selected roles.")
        }
        ForEach(checks ?? [], id: \.id) { check in
            let probes = check["probes"].items
            Text(verbatim: check["updated_at"].localTime + " · " + check["state"].text.readable).bold()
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
                        Text("The installed version changed. Verify the role again in TRIP setup.")
                    }
                }
                if !probe["failure_reason"].text.isEmpty {
                    DisclosureGroup("Check details") { facts(probe["failure_reason"].text) }
                }
            }
        }
        if model.ticketHasEdits {
            facts("Return to the ticket before opening project setup.")
        } else {
            Button("Review TRIP setup") { model.navigate(.projects) }.desktopAction(.navigation)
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
            Text("Earlier app-wide checks").font(.headline)
            facts("These checks are retired. Their results can’t grant project access.")
            if validation.isNull {
                Text("History unavailable. Choose Refresh to try again.")
            } else if batches.isEmpty {
                Text("No app-wide checks recorded. Use Overview for a free local check.")
            }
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
