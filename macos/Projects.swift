import AppKit
import Foundation
import SwiftUI

private let setupRoles = ["manager", "explorer", "plan_reviewer", "implementer", "code_reviewer", "final_verifier"]
private let setupProviders = ["codex", "claude", "agy"]
private let checkCategories = ["focused", "broad", "cleanup"]

private extension String {
    var trimmed: String { trimmingCharacters(in: .whitespacesAndNewlines) }
    var words: String { desktopWords(self) }
    var roleTitle: String { words.capitalized }
    var setupAuthority: String { self == "implementer" ? "workspace-write" : "read-only" }
    var setupMode: String { self == "final_verifier" ? "fresh" : "retained" }
}

private extension J {
    var checked: Bool { flag || number == 1 }
    var lines: String { items.map(\.text).joined(separator: "\n") }
    var isDigest: Bool { text.utf8.count == 64 && text.allSatisfy(\.isHexDigit) }
    var profileLabel: String {
        [self["provider"], self["model"], self["effort"], self["adapter"]]
            .map(\.text).filter { !$0.isEmpty }.joined(separator: " · ")
    }
    var completeProfile: Bool {
        setupProviders.contains(self["provider"].text) && !self["model"].text.trimmed.isEmpty &&
            !self["effort"].text.trimmed.isEmpty
    }
    func advances(_ version: J) -> Bool {
        guard let current = self["version"].number, current > 0 else { return false }
        return current - 1 == version.number
    }
    func selection(_ role: String) -> J {
        self["selected_profiles"].items.first { $0["role"].text == role && $0["selection_state"] == "selected" } ?? .null
    }
    func receipt(_ role: String) -> J {
        let selected = selection(role), profile = selected["profile"]
        guard let row = self["probe_receipts"].items.filter({ $0["role"].text == role })
            .max(by: { $0["created_at"].text < $1["created_at"].text }),
            row["result"] == "success", !row.id.isEmpty, !row["generation_id"].text.isEmpty,
            !row["created_at"].text.isEmpty, !row["model_evidence"].text.trimmed.isEmpty,
            !row["capability_key"].text.isEmpty, row["provider"] == profile["provider"],
            row["profile_hash"].isDigest, row["profile_hash"] == selected["profile_hash"],
            row["adapter_hash"].isDigest, row["adapter_hash"] == selected["current_adapter_hash"],
            row["authority"].text == role.setupAuthority, row["session_mode"].text == role.setupMode,
            row["evidence"]["session_mode_observed"] == row["session_mode"],
            role == "manager" || (profile["authority"] == row["authority"] && profile["session"] == row["session_mode"])
        else { return .null }
        return row
    }
    var allowsFreshCheck: Bool {
        !["unknown_version", "ambiguous_manifest", "manifest_invalid"].contains(self["status"].text)
    }
    var allowsCheckResume: Bool {
        if self["status"] == "evidence_stale" {
            return self["observed_version"].isNull && self["missing_evidence"] == ["exact_selected_profile_observation"]
        }
        return allowsFreshCheck && self["status"] != "contract_changed"
    }
}

@MainActor
private struct ProjectContext {
    let model: DesktopModel
    let state, project, setup, target: J
    let identity: DesktopIdentity?
    let ambiguous: Bool

    init(_ model: DesktopModel) {
        self.model = model
        state = model.state
        identity = model.identity
        target = model.target
        let selected = model.project
        project = selected
        let expected = selected["trip"]["setup_operation_id"]
        let rows = model.state["trip_setups"].items.filter { $0["project_id"].text == selected.id }
        let matches = rows.filter {
            expected.isNull ? !["aborted", "superseded"].contains($0["state"].text) : $0["setup_operation_id"] == expected
        }
        let current = matches.count == 1 ? matches[0] : J.null
        setup = current
        ambiguous = (current["setup_operation_id"].text.isEmpty && (!matches.isEmpty || !expected.isNull)) ||
            (!model.target.isNull && (model.target["kind"] != "project_setup" ||
                model.target["project_id"].text != selected.id || model.target["setup_operation_id"] != current["setup_operation_id"]))
    }

    var trip: J { project["trip"] }
    var managesWorkflow: Bool {
        trip["setup_storage"] == "application" && !trip["bundled_version"].text.isEmpty
    }
    var setupID: J { setup["setup_operation_id"] }
    var draftScope: [String] {
        [identity?.instanceKey ?? "", state["incarnation"].text, project.id, project["repository_path"].text,
         project["base_revision"].text, setupID.text, setup["state"].text, setup["proposal_hash"].text,
         setup.selection("manager")["profile_hash"].text,
         trip["setup_storage"].text, trip["bundled_version"].text,
         trip["detected"]["observation_hash"].text, setup["agents_file"]["sha256"].text]
    }
    var tasks: [J] { state["tasks"].items.filter { $0["project_id"].text == project.id } }
    var execution: J {
        state["workflow_execution"].items.first { $0["project_id"].text == project.id } ?? .null
    }
    var selectedDraft: J {
        let ticket = model.task
        return ticket["lifecycle"] == "backlog" && ticket["project_id"] == project["id"] ? ticket : .null
    }
    var projectLabel: String {
        "\(project["display_name"].text) · \(project.id)\n\(project["repository_path"].text)\nProject version \(project["version"].number ?? 0)"
    }
    var detectedKind: String {
        let kind = trip["detected"]["kind"].text
        return kind.isEmpty ? trip["detected_installation"].text : kind
    }
    var inspected: Bool {
        !detectedKind.isEmpty && detectedKind != "unknown" && trip["detected"]["observation_hash"].isDigest
    }
    func verifySelection() -> Bool {
        guard model.page == .projects, model.identity == identity, model.target == target,
              model.projectID == project.id, model.state == state else {
            model.showError(DesktopError.stale.localizedDescription)
            return false
        }
        return true
    }

    func send(_ request: J, _ title: String, _ detail: String, operation: Bool = false,
              success: ((J) -> Void)? = nil) {
        guard verifySelection() else { return }
        var body = request
        let id = J.string(UUID().uuidString)
        if body["kind"] == "workflow" {
            body["command"]["operation_id"] = id
        } else {
            body["operation_id"] = id
        }
        let adding = body["kind"] == "add_project"
        let source = adding ? "" : "\n\n" + projectLabel
        model.submit(operation ? "/api/operation" : "/api/command", body: body,
                     confirm: title, detail: detail + source, onSuccess: success)
    }

    func sendProbe(_ request: J, _ title: String, _ detail: String, profile: J, expectedVersion: String = "",
                   stillSelected: @escaping () -> Bool = { true },
                   success: ((J) -> Void)? = nil) {
        guard verifySelection() else { return }
        preflightTripProbe(profile, model: model, expectedVersion: expectedVersion) {
            guard stillSelected() else { return }
            send(request, title, detail, operation: true, success: success)
        }
    }

    func configure(_ request: J, _ title: String, _ detail: String, success: ((J) -> Void)? = nil) {
        var body = request
        body["project_id"] = project["id"]
        body["expected_version"] = project["version"]
        let expected: J
        switch request["kind"].text {
        case "relink_project": expected = "relinked"
        case "update_project_settings": expected = "settings_updated"
        case "upsert_check_suite": expected = "check_suite_updated"
        case "remove_check_suite": expected = "check_suite_removed"
        default:
            model.showError(DesktopError.invalid.localizedDescription)
            return
        }
        send(body, title, detail) { reply in
            let result = reply["result"]
            guard result["entity_kind"] == "project", result["entity_id"] == project["id"],
                  result["state"] == expected, result.advances(project["version"]) else {
                model.showError("The project change was not confirmed. Review the refreshed settings before continuing.")
                return
            }
            success?(reply)
        }
    }

    func setupAction(_ request: J, _ title: String, _ detail: String, success: ((J) -> Void)? = nil) {
        guard !ambiguous || request["action"] == "inspect_project" else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        var body = request
        body["kind"] = "trip"
        let source = setupID.isNull ? "" : "\n\nSelected setup \(setupID.text)"
        send(body, title, detail + source, success: success)
    }

    func sessionLink(_ session: J) -> some View {
        Button("Open session output") {
            guard verifySelection() else { return }
            if let row = state["active_sessions"].items.first(where: { $0.id == session.id }),
               !["attempt_id", "role", "generation", "provider"].allSatisfy({ row[$0] == session[$0] }) {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            model.taskID = ""
            model.sessionID = session.id
            model.navigate(.sessions)
        }
        .disabled(session.id.isEmpty)
        .accessibilityLabel("Open \(session["role"].text.roleTitle) session \(session.id) in Sessions")
    }
}

private struct ProjectFolder {
    let input: String
    var path: String?
    var problem: String?

    static func check(_ input: String) -> Self {
        guard input.hasPrefix("/") else {
            return Self(input: input, problem: "Choose a folder or paste its full path, starting with /.")
        }
        let url = URL(fileURLWithPath: input, isDirectory: true).resolvingSymlinksInPath()
        var directory: ObjCBool = false
        let files = FileManager.default
        guard files.fileExists(atPath: url.path, isDirectory: &directory), directory.boolValue else {
            return Self(input: input, problem: "Folder not found. Choose an existing project folder.")
        }
        guard files.isReadableFile(atPath: url.path) else {
            return Self(input: input, problem: "LLMRelay can’t read this folder. Check access in Finder.")
        }
        guard files.fileExists(atPath: url.appendingPathComponent(".git").path) else {
            return Self(input: input, problem: "Choose the top-level project folder that contains .git.")
        }
        return Self(input: input, path: url.path)
    }
}

@MainActor
struct ProjectsView: View {
    @ObservedObject var model: DesktopModel
    @State private var adding = false
    @State private var name = ""
    @State private var path = ""
    @State private var folder: ProjectFolder?
    @State private var automaticName = ""
    @State private var search = ""
    @State private var addedID = ""

    init(model: DesktopModel) {
        self.model = model
        _adding = State(initialValue: !model.state.isNull && model.state["projects"].items.isEmpty)
    }

    var body: some View {
        let context = ProjectContext(model)
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                HStack {
                    if !adding && addedID.isEmpty {
                        Button("Add project…") {
                            guard model.canDiscardEdits() else { return }
                            adding = true
                        }.disabled(model.state.isNull)
                    }
                    Spacer()
                    Button("Refresh projects") { model.refresh() }
                }
                if model.state.isNull {
                    Text("Refresh the service to load projects.")
                } else if !addedID.isEmpty {
                    Text("Project added. Loading setup…")
                } else if adding {
                    registration(context)
                } else if context.project.isNull {
                    projectList(context)
                } else {
                    ProjectDetails(context: context)
                        .id([model.state["incarnation"].text, context.project.id, model.target["kind"].text])
                }
            }
            .textFieldStyle(.roundedBorder)
            .frame(maxWidth: .infinity, alignment: .leading).padding(18)
        }
        .onChange(of: model.projectID) { _ in
            addedID = ""
            if adding { closeRegistration() }
        }
        .onChange(of: model.target) { _ in
            if adding { closeRegistration() }
        }
        .onChange(of: model.state["projects"]) { projects in
            if !addedID.isEmpty, projects.items.contains(where: { $0.id == addedID }) {
                model.projectID = addedID
                addedID = ""
            }
        }
    }

    private func closeRegistration() {
        adding = false
        name = ""
        path = ""
        folder = nil
        automaticName = ""
    }

    private func registration(_ context: ProjectContext) -> some View {
        let input = path.trimmed
        let checked = folder?.input == input ? folder : nil
        let duplicate = (checked?.path).flatMap { canonical in
            context.state["projects"].items.first { $0["repository_path"].text == canonical }
        }
        return GroupBox("Add a project") {
            VStack(alignment: .leading, spacing: 8) {
                Text("Choose a local Git project with at least one commit and no submodules.")
                HStack {
                    TextField("Project folder", text: $path)
                    Button("Choose folder…") {
                        let panel = NSOpenPanel()
                        panel.canChooseFiles = false
                        panel.canChooseDirectories = true
                        panel.canCreateDirectories = false
                        panel.prompt = "Choose project"
                        guard let window = NSApp.keyWindow else { return }
                        panel.beginSheetModal(for: window) { response in
                            guard response == .OK, let folder = panel.url else { return }
                            path = folder.path
                        }
                    }
                }
                .task(id: input) {
                    guard !input.isEmpty else { folder = nil; return }
                    let result = await Task.detached { ProjectFolder.check(input) }.value
                    guard !Task.isCancelled, path.trimmed == input else { return }
                    folder = result
                    if let canonical = result.path, name.trimmed.isEmpty || name == automaticName {
                        automaticName = (canonical as NSString).lastPathComponent
                        name = automaticName
                    }
                }
                if let duplicate {
                    Text("Already added as \(duplicate["display_name"].text).")
                    Button("Open \(duplicate["display_name"].text)") {
                        guard model.canDiscardEdits(), context.verifySelection() else { return }
                        closeRegistration()
                        model.projectID = duplicate.id
                    }
                } else {
                    if let problem = checked?.problem { Text(verbatim: problem).foregroundColor(.orange) }
                    TextField("Project name", text: $name)
                    Text("Automatic start is off. You can draft tickets before you set up an agent.")
                    if checked?.path != nil && name.trimmed.isEmpty { Text("Enter a project name.") }
                    Button("Add project") {
                        if let path = checked?.path { register(context, path: path) }
                    }.disabled(checked?.path == nil || name.trimmed.isEmpty)
                }
                Button("Cancel") {
                    if model.canDiscardEdits() { closeRegistration() }
                }
            }.padding(6)
        }
        .protectEdits(model, name: "new project", when: !input.isEmpty || !name.isEmpty)
    }

    private func register(_ context: ProjectContext, path: String) {
        let label = name.trimmed
        context.send(["kind": "add_project", "display_name": .string(label), "path": .string(path)],
                     "Add project", "\(label)\n\(path)\n\nUse the current Git commit. This won’t start an agent or change project files.") { reply in
            let result = reply["result"]
            guard result["entity_kind"] == "project", result["state"] == "created", result["version"] == 1,
                  !context.state["projects"].items.contains(where: { $0["id"] == result["entity_id"] }),
                  !result["entity_id"].text.isEmpty else {
                model.showError("Check the refreshed list before adding this project again.")
                return
            }
            addedID = result["entity_id"].text
            closeRegistration()
        }
    }

    @ViewBuilder private func projectList(_ context: ProjectContext) -> some View {
        let projects = context.state["projects"].items
        let rows = projects.filter {
            search.isEmpty || $0["display_name"].text.localizedCaseInsensitiveContains(search) ||
                $0["repository_path"].text.localizedCaseInsensitiveContains(search)
        }
        if projects.isEmpty {
            if !adding { Text("No repositories registered. Choose Add project to begin.") }
        } else {
            TextField("Find a project by name or folder", text: $search)
            if rows.isEmpty { Text("No matching projects.") }
            ForEach(rows, id: \.id) { row in
                Button {
                    guard context.verifySelection() else { return }
                    model.projectID = row.id
                } label: {
                    VStack(alignment: .leading) {
                        Text(verbatim: row["display_name"].text).font(.headline)
                        Text(verbatim: row["repository_path"].text)
                        Text(row["queue_paused"].flag ? "Automatic start off" : "Automatic start on")
                            .foregroundColor(.secondary)
                    }
                }.buttonStyle(.plain)
                Divider()
            }
        }
    }
}

@MainActor
private struct ProjectDetails: View {
    let context: ProjectContext
    @State private var panel = "Setup"
    private var project: J { context.project }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(verbatim: project["display_name"].text).font(.title2.bold())
                Spacer()
                Text(project["queue_paused"].flag ? "Automatic start off" : "Automatic start on")
                Button(context.selectedDraft.isNull ? "Manage tickets" : "Return to ticket") { context.model.navigate(.tickets) }
            }
            Text(verbatim: project["repository_path"].text).textSelection(.enabled)
            Picker("Project section", selection: context.model.guardedSelection($panel)) {
                ForEach(["Setup", "Repository & defaults", "Check suites", "Worktrees"], id: \.self) { label in
                    Text(label).tag(label)
                }
            }.pickerStyle(.segmented)
            switch panel {
            case "Repository & defaults":
                RepositorySettings(context: context).id(project["version"].number)
            case "Check suites":
                ProjectSuites(context: context)
            case "Worktrees":
                ProjectWorktrees(context: context)
            default:
                ProjectGuide(context: context).id(context.selectedDraft.id)
            }
        }
    }
}

@MainActor
private struct ProjectGuide: View {
    let context: ProjectContext
    @State private var family: String

    init(context: ProjectContext) {
        self.context = context
        let ticket = context.selectedDraft
        let family = ticket.isNull ? context.execution["default_family"] : ticket["workflow"]["family"]
        let team = context.target["kind"] == "project_setup" || family != "single_agent"
        _family = State(initialValue: team ? "trip" : "single_agent")
    }

    var body: some View {
        let current = context.execution["default_family"].text
        let single = family == "single_agent"
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Label("Project added", systemImage: "checkmark.circle.fill").foregroundColor(.green)
                Spacer()
                Button("New ticket") { context.model.newTicket() }
            }
            Text(context.project["queue_paused"].flag ?
                 "Automatic start is off. You can save a draft now. Turn it on in Tickets when you’re ready for queued work to start." :
                 "Automatic start is on. Eligible queued tickets can start and use quota. New drafts stay paused.")
                .foregroundColor(.secondary)
            Text("How do you want to work?").font(.title3.bold())
            Picker("Workflow to set up", selection: $family) {
                Text("Single agent").tag("single_agent")
                Text("Team with separate reviews (TRIP)").tag("trip")
            }.pickerStyle(.segmented).labelsHidden().frame(maxWidth: 520)
            Text(single ? "One agent makes changes in a separate copy. You review the result." :
                 "Six roles plan, make and review changes. You approve the plan and decide when editing can start.")
            if !current.isEmpty {
                HStack {
                    Text("New tickets use \(current == "trip" ? "TRIP" : current.words.capitalized) by default.")
                    if current != family {
                        Button("Make \(single ? "Single agent" : "TRIP") the default…") {
                            context.saveDefault(family)
                        }.disabled(context.execution["default_version"].number == nil)
                    }
                }
            }
            Divider()
            if single {
                singleAgent
            } else if context.ambiguous {
                Text("The current setup could not be identified. Refresh and check Diagnostics before continuing.")
                Button("Open Diagnostics") { context.model.navigate(.diagnostics) }
            } else {
                TripSetup(context: context).id(context.draftScope)
            }
        }
    }

    private var singleAgent: some View {
        let execution = context.execution
        let config = execution["configurations"].items.first
        let profiles = execution["profiles"].items.compactMap { profile -> String? in
            let writer = profile["current_revision"]
            guard writer["purpose"] == "workspace_writer", writer["authority"] == "workspace_write",
                  writer["session_contract"] == "retained", !writer.id.isEmpty else { return nil }
            return writer.id
        }
        let verified = execution["admissions"].items.contains {
            $0["state"] == "activated" && $0["execution_config_revision_id"].text == config?.id &&
                profiles.contains($0["profile_revision_id"].text)
        }
        return VStack(alignment: .leading, spacing: 8) {
            Text("Single agent setup").font(.headline)
            Label("Choose project instructions and checks", systemImage: config == nil ? "circle" : "checkmark.circle.fill")
            Label("Save a writer profile", systemImage: profiles.isEmpty ? "circle" : "checkmark.circle.fill")
            Label("Test and activate the writer", systemImage: verified ? "checkmark.circle.fill" : "circle")
            Text("Use Providers for these steps. Sign in through the provider’s own CLI. A writer test uses account quota. The service checks eligibility again before work starts.")
            Button("Set up Single agent in Providers") { context.model.navigate(.providers) }
            Text("This workflow leaves your project’s TRIP setup alone.").foregroundColor(.secondary)
        }
    }
}

@MainActor
private struct RepositorySettings: View {
    let context: ProjectContext
    @State private var path: String
    @State private var reminders: Bool

    init(context: ProjectContext) {
        self.context = context
        _path = State(initialValue: context.project["repository_path"].text)
        _reminders = State(initialValue: context.project["settings"]["role_report_reminders"].flag)
    }

    var body: some View {
        let project = context.project
        let validSettings: Bool = {
            if case .object = project["settings"] { return true }
            return false
        }()
        let active = context.tasks.contains {
            let attempt = $0["active_attempt"]
            return !attempt.isNull && !["done", "cancelled", "failed", "reworked"].contains(attempt["status"].text)
        }
        VStack(alignment: .leading, spacing: 10) {
            DisclosureGroup("Registered commit and repository details") {
                Text("Registered commit \(project["base_revision"].text)\nPhysical repository \(project["repository_identity"].text)")
                    .textSelection(.enabled)
            }
            TextField("Absolute repository folder", text: $path)
            Text(active ? "Wait for active attempts to finish before relinking." :
                "Relink the same physical repository after moving it or committing changes. New tasks start from its current commit.")
            Button("Validate and relink") {
                context.configure(["kind": "relink_project", "path": .string(path.trimmed)],
                                  "Validate and relink", "Use the current commit in \(path.trimmed) for new tasks.\nRegistered identity \(project["repository_identity"].text)")
            }.disabled(active || !path.trimmed.hasPrefix("/"))
            Divider()
            if !context.execution.isNull {
                WorkflowDefault(context: context, execution: context.execution).id(context.execution["default_version"].number)
            } else {
                Text("The default workflow is unavailable. Refresh project settings.")
            }
            Button("Configure Single agent in Providers") { context.model.navigate(.providers) }
            Toggle("Remind agents to submit reports", isOn: $reminders)
            Text("Reminders can spend provider quota. Each eligible generation has two reservations across all resumes. Final verification is excluded. Turning reminders off cannot recall sent prompts or reset the allowance.")
            Button("Save report reminders") {
                var settings = project["settings"]
                settings["role_report_reminders"] = .bool(reminders)
                context.configure(["kind": "update_project_settings", "settings": settings], "Save report reminders",
                                  reminders ? "Allow up to two reminder reservations per eligible agent generation." : "Stop future report reminders.")
            }.disabled(!validSettings || reminders == project["settings"]["role_report_reminders"].flag)
        }
    }
}

@MainActor
private struct WorkflowDefault: View {
    let context: ProjectContext
    let execution: J
    @State private var family = ""

    var body: some View {
        let current = execution["default_family"].text
        let preset = execution["default_preset"].text
        let retired = current == "single_agent" && !["", "single_agent"].contains(preset)
        VStack(alignment: .leading, spacing: 8) {
            Text("Default workflow for new tasks").font(.headline)
            if retired {
                Text("The saved \(preset.words) preset is retired. Choose a supported workflow to replace it.")
            } else {
                Text("Current default · \(current == "trip" ? "TRIP" : current.words.capitalized)")
            }
            Picker("New default", selection: $family) {
                Text("Choose workflow").tag("")
                Text("TRIP").tag("trip")
                Text("Single agent · Build with one agent").tag("single_agent")
            }
            Button("Save default workflow") {
                context.saveDefault(family)
            }.disabled(family.isEmpty || (!retired && current == family) || execution["default_version"].number == nil)
        }
    }
}

private extension ProjectContext {
    func saveDefault(_ family: String) {
        let command: J = ["kind": "set_project_workflow_default", "project_id": project["id"],
                          "expected_version": execution["default_version"], "family": .string(family)]
        send(["kind": "workflow", "command": command], "Save default workflow",
             "Use \(family == "trip" ? "TRIP" : "Single agent") for new tickets. Existing tickets, recipes and schedules keep their workflow.",
             operation: true) { response in
            let receipt = response["result"]
            guard receipt["entity_kind"] == "project_workflow_default",
                  receipt["entity_id"] == command["project_id"], receipt["state"] == command["family"],
                  receipt.advances(command["expected_version"]) else {
                model.showError("The default workflow change was not confirmed. Refresh and check the new default.")
                return
            }
        }
    }
}

@MainActor
private struct ProjectWorktrees: View {
    let context: ProjectContext
    @State private var filter = ""

    var body: some View {
        let tasks = context.tasks.filter {
            filter.isEmpty || $0["title"].text.localizedCaseInsensitiveContains(filter) || $0.id.localizedCaseInsensitiveContains(filter)
        }
        VStack(alignment: .leading, spacing: 12) {
            Text("Choose the checkout and authorize Main access for each task in Tickets. Only one managed writer can own the repository at a time.")
            TextField("Filter tasks by title or ID", text: $filter)
            if tasks.isEmpty {
                Text(filter.isEmpty ? "No tickets yet. Create a ticket to choose where the agent works." : "No tickets match this filter.")
            }
            ForEach(tasks, id: \.id) { task in
                let attempt = task["active_attempt"]
                let mode = task["workflow"]["workspace_mode"].isNull ? task["workspace_mode"] : task["workflow"]["workspace_mode"]
                Divider()
                Text(verbatim: task["title"].text).font(.headline)
                Text("\(task.id) · \(mode == "main_checkout" ? "Main checkout" : "Isolated worktree") · \(task["lifecycle"].text.words)")
                if !attempt.id.isEmpty {
                    Text("Attempt \(attempt.id) · \(attempt["status"].text.words)\nBase \(attempt["base_revision"].text)").textSelection(.enabled)
                    reservations(task, attempt)
                }
                Button("Open task in Tickets") {
                    guard context.verifySelection() else { return }
                    context.model.taskID = task.id
                    context.model.navigate(.tickets)
                }.accessibilityLabel("Open \(task["title"].text) in Tickets")
            }
        }
    }

    @ViewBuilder private func reservations(_ task: J, _ attempt: J) -> some View {
        let records = context.state["recovery"].items.filter {
            $0["attempt_id"].text == attempt.id && $0["state"] == "attention_required" && $0["detail"]["kind"] == "workspace_reservation"
        }
        ForEach(records, id: \.id) { record in
            let workspace = record["detail"]["workspace_id"]
            let action = context.state["continuation_actions"].items.first {
                $0["kind"] == "recover_workspace_reservation" && $0["operation"] == "recover_workspace_reservation" &&
                    $0["binding"]["recovery_id"].text == record.id && $0["binding"]["workspace_id"] == workspace &&
                    $0["binding"]["attempt_id"].text == attempt.id && $0["binding"]["detail"] == record["detail"]
            }
            if let action, action["enabled"].flag, record["actionable"].checked, !workspace.text.isEmpty,
               record["detail"]["task_id"] == task["id"], record["detail"]["attempt_id"] == attempt["id"],
               record["detail"]["repository_identity"] == context.project["repository_identity"] {
                Text(verbatim: action["reason"].text)
                Text("Workspace \(workspace.text) · \(record["detail"]["worktree_path"].text)").textSelection(.enabled)
                HStack {
                    Button("Inspect and retry reservation") { resolve(task, record, cancel: false) }
                    Button("Verify and cancel reservation", role: .destructive) { resolve(task, record, cancel: true) }
                }
            } else {
                Text("The reservation no longer matches an available action. Refresh to review its status.")
            }
            if let target = context.state["attention"].items.map({ $0["target"] }).first(where: {
                $0["kind"] == "recovery_record" && $0["recovery_id"].text == record.id &&
                    $0["task_id"].text == task.id && $0["attempt_id"].text == attempt.id && $0["project_id"].text == context.project.id
            }) {
                Button("Review recovery in Decisions") { context.model.navigate(.decisions, target: target) }
            }
        }
    }

    private func resolve(_ task: J, _ record: J, cancel: Bool) {
        let kind: J = cancel ? "cancel_workspace_reservation" : "retry_workspace_reservation"
        let effect = cancel ? "Verify ownership and cancel this attempt and task. Files remain on disk." :
            "Check the reserved path and base. The service can recreate a missing worktree."
        context.send(["kind": kind, "task_id": task["id"], "attempt_id": record["attempt_id"],
                      "workspace_id": record["detail"]["workspace_id"], "expected_version": task["version"]],
                     cancel ? "Verify and cancel reservation" : "Inspect and retry reservation",
                     "\(task["title"].text) · \(task.id)\nAttempt \(record["attempt_id"].text)\nWorkspace \(record["detail"]["workspace_id"].text)\n\(record["detail"]["worktree_path"].text)\nBase \(record["detail"]["base_revision"].text)\n\(effect)") { response in
            let result = response["result"]
            let expected: J = cancel ? "workspace_reservation_cancelled" : "workspace_reservation_recovered"
            guard result["entity_kind"] == "workspace", result["entity_id"] == record["detail"]["workspace_id"],
                  result["state"] == expected, result["detail"]["attempt_id"] == record["attempt_id"],
                  result["detail"]["workspace_path"] == record["detail"]["worktree_path"],
                  !cancel || (result.advances(task["version"]) && result["detail"]["worktree_deleted"] == false) else {
                context.model.showError("The workspace change was not confirmed. Refresh and check this reservation before continuing.")
                return
            }
            if result["detail"]["surviving_path_requires_explicit_cleanup"].flag {
                context.model.showError("The reservation was cancelled. The worktree remains on disk for separate cleanup.")
            }
        }
    }
}

@MainActor
private struct ProjectSuites: View {
    let context: ProjectContext
    @State private var editing: String?
    private var suites: [J] { context.state["check_suites"].items.filter { $0["project_id"].text == context.project.id } }

    var body: some View {
        let revision = context.trip["active_config_revision_id"]
        let checks = context.state["trip_checks"].items.filter {
            !revision.text.isEmpty && $0["project_id"].text == context.project.id && $0["config_revision_id"] == revision
        }
        VStack(alignment: .leading, spacing: 10) {
            Text("Active TRIP checks").font(.headline)
            Text("Use a reviewed TRIP proposal to change these commands. The task manager selects applicable checks. Each run needs separate permission.")
            if checks.isEmpty { Text("No TRIP checks are active. Missing required evidence can block completion.") }
            ForEach(checks, id: \.id) { check in
                Text("\(check["check_key"].text) · \(check["category"].text) · \(check["enabled"].checked ? "Inherited" : "Disabled")")
                Text(verbatim: check["original_text"].text).font(.body.monospaced()).textSelection(.enabled)
                Text("Folder \(check["cwd"].text) · \(check["timeout_seconds"].number ?? 0)s · \(check["command_kind"].text.words)")
                if !check["relevant_inputs"].items.isEmpty { Text(verbatim: check["relevant_inputs"].lines) }
            }
            Divider()
            suiteControls
        }
    }

    private var suiteControls: some View {
        let held = context.tasks.contains {
            let attempt = $0["active_attempt"]
            return !attempt.isNull && !["done", "cancelled", "reworked"].contains(attempt["status"].text)
        }
        return VStack(alignment: .leading, spacing: 8) {
            Text("Advanced · Project check suites").font(.headline)
            Text("These older suites are separate. Change TRIP checks in Setup or Single agent checks in Providers. Saving a suite doesn’t run it.")
            Button("Open Single agent checks in Providers") { context.model.navigate(.providers) }
            if suites.isEmpty { Text("No project check suites.") }
            ForEach(suites, id: \.id) { row in
                HStack {
                    Text("\(row["name"].text) · \(row["enabled"].checked ? "Enabled" : "Disabled") · \(row["timeout_seconds"].number ?? 0)s")
                    Spacer()
                    Button("Edit") { editing = row.id }.accessibilityLabel("Edit \(row["name"].text)")
                    Button("Remove", role: .destructive) {
                        context.configure(["kind": "remove_check_suite", "name": row["name"]], "Remove check suite",
                                          "\(row["name"].text) · \(row.id)\n\(row["executable"].text)\n\(row["arguments"].lines)")
                    }.accessibilityLabel("Remove \(row["name"].text)")
                }.disabled(held || editing != nil)
                Text(verbatim: row["executable"].text).textSelection(.enabled)
            }
            Button("New check suite") { editing = "" }.disabled(held || editing != nil)
            if let editing {
                let existing = suites.first { $0.id == editing } ?? .null
                SuiteForm(context: context, row: existing, names: suites.map { $0["name"].text }, held: held) {
                    self.editing = nil
                }.id(editing)
            }
            if held { Text("The service blocks suite changes while the project owns an active attempt.").foregroundColor(.secondary) }
        }
    }
}

@MainActor
private struct SuiteForm: View {
    let context: ProjectContext
    @State private var row: J
    @State private var version: J
    let names: [String]
    let held: Bool
    let close: () -> Void
    @State private var name: String
    @State private var executable: String
    @State private var arguments: [String]
    @State private var position: String
    @State private var timeout: String
    @State private var enabled: Bool

    init(context: ProjectContext, row: J, names: [String], held: Bool, close: @escaping () -> Void) {
        self.context = context
        _row = State(initialValue: row)
        _version = State(initialValue: context.project["version"])
        self.names = names
        self.held = held
        self.close = close
        _name = State(initialValue: row["name"].text)
        _executable = State(initialValue: row["executable"].text)
        _arguments = State(initialValue: row["arguments"].items.map(\.text))
        _position = State(initialValue: String(row["position"].number ?? 0))
        _timeout = State(initialValue: String(row["timeout_seconds"].number ?? 900))
        _enabled = State(initialValue: row["enabled"].checked)
    }

    private var issue: String? {
        if version != context.project["version"] { return "This project changed. Copy any edits, cancel and reopen the suite." }
        if held { return "Wait for active work to finish before saving." }
        if name.trimmed.isEmpty || (row.isNull && names.contains(name)) { return "Enter a unique suite name." }
        if !executable.hasPrefix("/") { return "Enter the absolute path to an executable." }
        if Int64(position) == nil || !(1...3600).contains(Int(timeout) ?? 0) { return "Use a whole number for position and a timeout of 1 to 3600 seconds." }
        if arguments.count > 64 || arguments.contains(where: { $0.utf8.count > 4096 }) { return "Use up to 64 arguments of 4096 bytes each." }
        return nil
    }

    private var changed: Bool {
        name != row["name"].text || executable != row["executable"].text ||
            arguments != row["arguments"].items.map(\.text) || position != String(row["position"].number ?? 0) ||
            timeout != String(row["timeout_seconds"].number ?? 900) || enabled != row["enabled"].checked
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            TextField("Suite name", text: $name).disabled(!row.isNull)
            TextField("Absolute executable path", text: $executable)
            ForEach(arguments.indices, id: \.self) { index in
                HStack {
                    TextField("Argument \(index + 1)", text: Binding(
                        get: { arguments.indices.contains(index) ? arguments[index] : "" },
                        set: { if arguments.indices.contains(index) { arguments[index] = $0 } }
                    ))
                    Button("Remove argument") { if arguments.indices.contains(index) { arguments.remove(at: index) } }
                        .accessibilityLabel("Remove argument \(index + 1)")
                }
            }
            Button("Add argument") { arguments.append("") }.disabled(arguments.count >= 64)
            HStack {
                Text("Position")
                TextField("Position", text: $position)
                Text("Timeout in seconds")
                TextField("Timeout in seconds", text: $timeout)
                Toggle("Enabled", isOn: $enabled)
            }
            if let issue { Text(issue).foregroundColor(.secondary) }
            HStack {
                Button("Cancel") { if context.model.canDiscardEdits() { close() } }
                Button("Save check suite") {
                    guard let order = Int64(position), let seconds = Int64(timeout), issue == nil else { return }
                    let args = arguments.enumerated().map { "Argument \($0.offset + 1) · \($0.element)" }.joined(separator: "\n")
                    context.configure(["kind": "upsert_check_suite", "name": .string(name), "position": .int(order),
                                       "executable": .string(executable), "arguments": .array(arguments.map(J.string)),
                                       "timeout_seconds": .int(seconds), "enabled": .bool(enabled)],
                                      "Save check suite",
                                      "\(name) · \(enabled ? "Enabled" : "Disabled") · Position \(order) · \(seconds)s\n\(executable)\n\(args)") { _ in close() }
                }.disabled(issue != nil)
            }
        }
        .protectEdits(context.model, name: "check suite", when: changed)
    }
}

private struct AgentChoice: Equatable {
    var provider, model, effort, adapter: String
    var tier: String

    init(_ profile: J = .null) {
        provider = profile["provider"].text
        model = profile["model"].text
        effort = profile["effort"].text
        adapter = profile["adapter"].text
        tier = profile["service_tier"].text
    }

    var config: J { ["provider": .string(provider), "model": .string(model), "effort": .string(effort)] }

    func profile(_ role: String, preserving source: J) -> J {
        var value = source
        for (key, field) in config.fields { value[key] = field }
        value["adapter"] = .string(adapter)
        value["authority"] = .string(role.setupAuthority)
        value["session"] = .string(role.setupMode)
        if source.isNull || tier != source["service_tier"].text {
            value["service_tier"] = tier.isEmpty ? .null : .string(tier)
        }
        return value
    }
}

private struct SetupDraft: Equatable {
    var manager: AgentChoice
    var name, guidance, documentation, coverage, cmux: String
    var commands: [String: String] = [:]
    var profiles: [String: AgentChoice] = [:]
    var profileIDs: [String: String] = [:]
    let source, adapters, observed, guidanceFile: J

    init(project: J, setup: J) {
        let detected = project["trip"]["detected"]
        let saved = setup["proposal"]
        let origin = saved["workflow_storage"] == "application" ? saved : J.null
        source = origin
        observed = detected
        guidanceFile = setup["agents_file"]
        manager = AgentChoice(setup.selection("manager")["profile"])
        name = origin["project_name"].isNull ? project["display_name"].text : origin["project_name"].text
        guidance = origin["guidance"].items.map(\.text).filter { $0 != "AGENTS.md" }.joined(separator: "\n")
        documentation = origin["documentation"]["no_change_text"].text
        coverage = origin["testing"]["coverage"].text
        cmux = origin["observability"]["cmux"].isNull ? "off" : origin["observability"]["cmux"].text
        var definitions = origin["adapters"]["adapters"]
        for provider in setupProviders where definitions["llmrelay_" + provider].isNull {
            definitions["llmrelay_" + provider] = [
                "provider": .string(provider), "kind": "native-agent",
                "capabilities": ["read_only": true, "workspace_write": true, "resume": true, "fresh_session": true]
            ]
        }
        adapters = definitions
        for key in checkCategories { commands[key] = origin["verification"][key].lines }
        for role in setupRoles.dropFirst() {
            let original = origin["roles"][role]["profile"].text
            let id = original.isEmpty ? role : original
            profileIDs[role] = id
            profiles[id] = AgentChoice(origin["profiles"][id])
        }
    }

    mutating func apply(_ suggestion: J) {
        if !suggestion["project_name"].text.trimmed.isEmpty { name = suggestion["project_name"].text }
        if case .array(let paths) = suggestion["guidance"] {
            guidance = paths.map(\.text).filter { $0 != "AGENTS.md" }.joined(separator: "\n")
        }
        let policy = suggestion["documentation"]["no_change_text"].text
        if !policy.trimmed.isEmpty { documentation = policy }
        for key in checkCategories {
            if case .array = suggestion["verification"][key] { commands[key] = suggestion["verification"][key].lines }
        }
    }

    // Accept only the known upstream Codex binding. Never import executables, commands or extra fields.
    var codexSuggestions: [String: AgentChoice] {
        guard source.isNull, observed["configuration_error"].isNull else { return [:] }
        let config = observed["configuration"]
        let adapter = observed["adapters"]["adapters"]["codex-cli"]
        guard adapter["kind"] == "builtin-cli", adapter["builtin"] == "codex",
              adapter["executable"] == "codex", adapter["provider"] == "openai" else { return [:] }
        var choices = [String: AgentChoice]()
        for role in setupRoles.dropFirst() {
            let id = config["roles"][role]["profile"].text
            let profile = config["profiles"][id]
            guard !id.trimmed.isEmpty, profile["provider"] == "openai", profile["adapter"] == "codex-cli",
                  profile["authority"].text == role.setupAuthority, profile["session"].text == role.setupMode,
                  profile["service_tier"].isNull else { continue }
            var choice = AgentChoice(profile)
            choice.provider = "codex"
            choice.adapter = "llmrelay_codex"
            if choice.config.completeProfile { choices[role] = choice }
        }
        return choices
    }

    mutating func useCodexSuggestions() {
        let suggestions = codexSuggestions
        var shared: [String: String] = [:]
        for role in setupRoles.dropFirst() {
            guard let choice = suggestions[role] else { continue }
            let sourceID = observed["configuration"]["roles"][role]["profile"].text
            let id = shared[sourceID] ?? role
            shared[sourceID] = id
            profileIDs[role] = id
            profiles[id] = choice
        }
    }

    mutating func fillEmptyRoles() {
        var choice = manager
        choice.adapter = "llmrelay_" + choice.provider
        for (role, id) in profileIDs where profiles[id] == AgentChoice() && supports(choice.adapter, role: role) {
            profiles[id] = choice
        }
    }

    func supports(_ adapter: String, role: String) -> Bool {
        let definition = adapters[adapter]
        let capabilities = definition["capabilities"]
        return ["native-agent", "builtin-cli"].contains(definition["kind"].text) &&
            setupProviders.contains(definition["provider"].text) &&
            capabilities[role == "implementer" ? "workspace_write" : "read_only"].flag &&
            capabilities[role == "final_verifier" ? "fresh_session" : "resume"].flag
    }

    var guidancePaths: [String] {
        var seen = Set<String>()
        let paths = guidance.components(separatedBy: "\n").map(\.trimmed).filter {
            !$0.isEmpty && $0 != "AGENTS.md" && seen.insert($0).inserted
        }
        return guidanceFile["exists"].flag ? ["AGENTS.md"] + paths : paths
    }

    var issue: String? {
        if !manager.config.completeProfile { return "Choose an exact manager profile." }
        if name.trimmed.isEmpty || documentation.trimmed.isEmpty { return "Enter the project name and documentation policy." }
        if !["minimal", "moderate", "extensive"].contains(coverage) { return "Choose test coverage." }
        if !["off", "auto", "on"].contains(cmux) { return "Choose the cmux policy." }
        for path in guidancePaths {
            if path.components(separatedBy: "/").contains(where: { ["", ".", ".."].contains($0) }) {
                return "Replace \(path) with a path relative to the project folder."
            }
            let normalized = path.lowercased()
            let restricted = [".agents/skills", ".agents/trip-explorer", ".agents/trip",
                              ".claude/skills", ".codex/skills", ".gemini/skills"]
            if restricted.contains(where: { normalized == $0 || normalized.hasPrefix($0 + "/") }) {
                return "Remove \(path) and choose instructions outside the local workflow folders."
            }
        }
        if !guidanceFile["error"].isNull || guidanceFile.fields["content"] == nil { return "Refresh to obtain a safe AGENTS.md preview." }
        for role in setupRoles.dropFirst() {
            guard let id = profileIDs[role], let choice = profiles[id], choice.config.completeProfile else {
                return "Complete the \(role.roleTitle) profile."
            }
            if !choice.tier.isEmpty { return "Clear the unsupported service tier for \(role.roleTitle)." }
            if !supports(choice.adapter, role: role) || adapters[choice.adapter]["provider"].text != choice.provider {
                return "Choose a provider that supports \(role.roleTitle)."
            }
            if profileIDs.contains(where: { $0.value == id && ($0.key.setupMode != role.setupMode || $0.key.setupAuthority != role.setupAuthority) }) {
                return "Give \(role.roleTitle) its own profile to preserve its authority and session mode."
            }
        }
        return nil
    }

    var proposal: J {
        var value = J.object(source.fields.filter { $0.key != "canonical_migration" })
        value["workflow_storage"] = "application"
        value["project_name"] = .string(name.trimmed)
        value["host_manager"] = manager.config
        value["guidance"] = .array(guidancePaths.map(J.string))
        value["documentation"]["no_change_text"] = .string(documentation)
        value["testing"]["coverage"] = .string(coverage)
        value["observability"]["cmux"] = .string(cmux)
        value["agents_file"] = ["relative_path": "AGENTS.md", "approved_content": .string(guidanceFile["content"].text)]
        value["local_exclude"] = ["pattern": "/.local/trip-explorer/", "approved": false]
        var contracts: J = [:]
        for category in checkCategories {
            let lines = (commands[category] ?? "").components(separatedBy: "\n").filter { !$0.trimmed.isEmpty }
            value["verification"][category] = .array(lines.map(J.string))
            for (index, line) in lines.enumerated() {
                let key = "\(category)_\(index + 1)"
                let existing = source["verification_contracts"][key]
                if existing["original_text"].text.utf8.elementsEqual(line.utf8) { contracts[key] = existing }
            }
        }
        value["verification_contracts"] = contracts
        value["profiles"] = [:]
        value["adapters"]["adapters"] = [:]
        for (role, id) in profileIDs {
            guard let agent = profiles[id] else { continue }
            value["roles"][role]["profile"] = .string(id)
            value["profiles"][id] = agent.profile(role, preserving: source["profiles"][id])
            value["adapters"]["adapters"][agent.adapter] = adapters[agent.adapter]
        }
        return value
    }
}

private struct SetupText: View {
    let label: String
    @Binding var text: String
    var height: CGFloat = 76

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(.headline)
            TextEditor(text: $text).font(.body.monospaced()).frame(height: height)
                .border(Color.secondary.opacity(0.4)).accessibilityLabel(label)
        }
    }
}

@MainActor
private struct SetupProfileFields: View {
    let context: ProjectContext
    let role: String
    @Binding var choice: AgentChoice
    var draft: SetupDraft? = nil
    @State private var catalog: J = .null
    @State private var loading = false
    @State private var checkedProfile: J = .null
    @State private var checking = false
    @State private var feedback = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("\(role.roleTitle) · \(role == "implementer" ? "Can edit the isolated copy" : "Read only")").font(.headline)
            HStack {
                if let draft {
                    Picker("Provider", selection: Binding(get: { choice.adapter }, set: { name in
                        choice.adapter = name
                        selectProvider(draft.adapters[name]["provider"].text)
                    })) {
                        Text("Choose provider").tag("")
                        ForEach(draft.adapters.fields.keys.sorted(), id: \.self) { id in
                            let supported = draft.supports(id, role: role)
                            let provider = draft.adapters[id]["provider"].text
                            let label = id == "llmrelay_" + provider ? provider.capitalized : "\(provider.capitalized) · \(id)"
                            Text("\(label)\(supported ? "" : " · unsupported")")
                                .tag(id).disabled(!supported)
                        }
                    }.accessibilityLabel("\(role.roleTitle) provider")
                } else {
                    Picker("Provider", selection: Binding(get: { choice.provider }, set: { selectProvider($0) })) {
                        Text("Choose provider").tag("")
                        Text("Codex").tag("codex")
                        Text("Claude").tag("claude")
                        Text("Antigravity").tag("agy")
                    }
                }
                let efforts = ["low", "medium", "high", "xhigh", "max"] + (choice.provider == "codex" ? ["ultra"] : [])
                Picker("Effort", selection: $choice.effort) {
                    Text("Choose effort").tag("")
                    if !choice.effort.isEmpty && !efforts.contains(choice.effort) { Text(choice.effort).tag(choice.effort) }
                    ForEach(efforts, id: \.self) { effort in Text(effort).tag(effort) }
                }.frame(maxWidth: 215).accessibilityLabel("\(role.roleTitle) reasoning effort")
            }
            if let recommended = recommendedAgentModel(choice.provider) {
                HStack {
                    Button(checking ? "Checking…" : "Check installed CLI") { inspect() }
                        .disabled(checking || !choice.config.completeProfile)
                    Text("No model calls.").foregroundColor(.secondary)
                    if choice.model != recommended || choice.effort != "high" {
                        Button("Use \(recommended) at high effort") {
                            choice.model = recommended
                            choice.effort = "high"
                        }
                    }
                }
                if checkedProfile == choice.config { Text(verbatim: feedback) }
            }
            HStack {
                TextField("Exact \(role.roleTitle) model ID", text: $choice.model)
                if choice.provider == "codex" {
                    Button(loading ? "Reading…" : "Refresh local suggestions") { loadModels() }.disabled(loading)
                    if catalog["provider"].text == choice.provider && !catalog["models"].items.isEmpty {
                        Menu("Choose model") {
                            ForEach(catalog["models"].items.map({ $0["slug"].text }), id: \.self) { slug in
                                Button(slug) { choice.model = slug }
                            }
                        }.frame(maxWidth: 150)
                    }
                }
            }
            if choice.provider == "codex" && catalog["provider"].text == choice.provider {
                if catalog["state"] == "unavailable" || catalog["models"].items.isEmpty {
                    Text("Local suggestions unavailable. Enter the exact model ID.")
                } else if catalog["stale"].flag {
                    Text("Local suggestions may be outdated. Confirm the exact model ID.")
                }
            }
            if !choice.tier.isEmpty {
                Button("Clear unsupported service tier \(choice.tier)") { choice.tier = "" }
            }
        }
    }

    private func selectProvider(_ value: String) {
        if choice.provider != value {
            choice.provider = value
            let recommendation = recommendedAgentModel(value)
            choice.model = recommendation ?? ""
            choice.effort = recommendation == nil ? "" : "high"
            catalog = .null
            checkedProfile = .null
        }
    }

    private func inspect() {
        let selection = choice.config
        guard context.verifySelection(), selection.completeProfile, !checking else { return }
        checking = true
        checkedProfile = .null
        Task { @MainActor in
            defer { checking = false }
            do {
                let result = try await RuntimeInspection.inspect([selection], model: context.model)
                guard selection == choice.config, context.verifySelection() else { return }
                let local = RuntimeInspection(preview: result, bindings: [], revision: context.state["revision"])
                let version = local.installation(selection)["executable_version"].text
                feedback = local.issue(selection) ?? "Compatible with \(version). Check sign-in in Providers before starting."
            } catch is CancellationError {
                return
            } catch {
                feedback = "Couldn’t check this CLI. " + error.localizedDescription
            }
            checkedProfile = selection
        }
    }

    private func loadModels() {
        guard context.verifySelection() else { return }
        loading = true
        catalog = .null
        Task { @MainActor in
            defer { loading = false }
            do {
                let result = try await context.model.read(desktopPath("/api/model-catalog", ["provider": "codex"]))
                guard result["provider"] == "codex", result["advisory_only"].flag,
                      ["available", "unavailable"].contains(result["state"].text),
                      case .array = result["models"], result["models"].items.allSatisfy({ !$0["slug"].text.trimmed.isEmpty })
                else { throw DesktopError.invalid }
                if choice.provider == "codex" { catalog = result }
            } catch is CancellationError {
                return
            } catch {
                context.model.showError(error.localizedDescription)
            }
        }
    }
}

private func proposalSummary(_ proposal: J) -> String {
    var rows = [proposal["project_name"].text, "Manager · " + proposal["host_manager"].profileLabel]
    for role in setupRoles.dropFirst() {
        let name = proposal["roles"][role]["profile"].text
        rows.append("\(role.roleTitle) · \(name) · \(proposal["profiles"][name].profileLabel) · \(role.setupAuthority) · \(role.setupMode)")
    }
    rows.append("Coverage · \(proposal["testing"]["coverage"].text) · cmux \(proposal["observability"]["cmux"].text)")
    rows.append("Guidance\n\(proposal["guidance"].lines)")
    rows.append("Documentation policy\n\(proposal["documentation"]["no_change_text"].text)")
    for category in checkCategories {
        let lines = proposal["verification"][category].lines
        rows.append("\(category.capitalized) checks\n\(lines.isEmpty ? "None" : lines)")
    }
    for (key, value) in proposal["verification_contracts"].fields.sorted(by: { $0.key < $1.key }) {
        let command = value["shell"].isNull ? value["executable"].text + "\n" + value["arguments"].lines : value["shell"].text
        rows.append("\(key) · \(value["cwd"].text) · \(value["timeout_seconds"].number ?? 900)s\n\(command)")
    }
    if proposal["workflow_storage"] == "application" {
        rows.append("Saved in LLMRelay. Project files, skills and Git settings stay unchanged.")
    } else {
        rows.append("Earlier setup saved for this repository. Review it before switching to LLMRelay’s built-in workflow.")
    }
    rows.append("AGENTS.md · SHA-256 \(desktopDigest(proposal["agents_file"]["approved_content"].text))")
    return rows.joined(separator: "\n\n")
}

@MainActor
private struct SetupProposalForm: View {
    let context: ProjectContext
    @Binding var draft: SetupDraft
    let correction: Bool
    let finish: () -> Void
    @State private var selectedRole = "explorer"
    @State private var checkingRoles = false
    @State private var checkedProfiles: [J] = []
    @State private var compatibility = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(correction ? "Reviewed configuration correction" : "Setup proposal").font(.title3.bold())
            Text("Unsaved edits stay in this app session for this project and setup revision. Save before quitting. Saving a proposal does not authorize checks or write files.")
            if !context.setup["proposal"].isNull && draft.source.isNull {
                Text("This is a fresh proposal. Review the older settings above and re-enter any commands and roles you still want.")
            }
            if correction {
                SetupProfileFields(context: context, role: "manager", choice: $draft.manager)
            } else {
                Text("Discovery manager · \(draft.manager.config.profileLabel)")
            }
            suggestions
            policy
            guidance
            roles
            teamCheck
            review
        }
    }

    private var policy: some View {
        VStack(alignment: .leading, spacing: 8) {
            TextField("Project name", text: $draft.name)
            SetupText(label: "Other instruction files · one path per line, relative to the project", text: $draft.guidance)
            SetupText(label: "Documentation policy when no update is needed", text: $draft.documentation)
            HStack {
                Picker("Test coverage", selection: $draft.coverage) {
                    Text("Choose coverage").tag("")
                    ForEach(["minimal", "moderate", "extensive"], id: \.self) { item in Text(item.capitalized).tag(item) }
                }
                Picker("cmux policy", selection: $draft.cmux) {
                    ForEach(["off", "auto", "on"], id: \.self) { item in Text(item.capitalized).tag(item) }
                }
            }
            Text("Use one exact command per line. Retain existing commands in place to keep their verification contracts. Append new commands for a task held at Checks.")
            ForEach(checkCategories, id: \.self) { key in
                SetupText(label: "\(key.capitalized) commands", text: Binding(
                    get: { draft.commands[key] ?? "" }, set: { draft.commands[key] = $0 }
                ))
            }
            if checkCategories.allSatisfy({ (draft.commands[$0] ?? "").trimmed.isEmpty }) {
                Text("No checks proposed. Tasks that require verification may be blocked.").foregroundColor(.orange)
            }
        }
    }

    @ViewBuilder private var suggestions: some View {
        let suggestion = context.setup.receipt("manager")["evidence"]["setup_proposal_summary"]
        if !suggestion.fields.isEmpty {
            DisclosureGroup("Review manager suggestions") {
                VStack(alignment: .leading, spacing: 8) {
                    Text(verbatim: [suggestion["project_name"].text, suggestion["guidance"].lines,
                                    suggestion["documentation"]["no_change_text"].text].joined(separator: "\n"))
                    ForEach(checkCategories, id: \.self) { key in
                        if !suggestion["verification"][key].isNull {
                            Text("\(key.capitalized)\n\(suggestion["verification"][key].lines)")
                        }
                    }
                    Text("Applying replaces the suggested fields in this draft. Check commands before saving.")
                    Button("Use suggestions in draft") { draft.apply(suggestion) }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    private var guidance: some View {
        VStack(alignment: .leading, spacing: 6) {
            if !draft.guidanceFile["error"].isNull {
                Text(verbatim: draft.guidanceFile["error"].text).foregroundColor(.orange)
            } else if draft.guidanceFile["exists"].flag {
                DisclosureGroup("AGENTS.md is included automatically · read only") {
                    Text(verbatim: draft.guidanceFile["content"].text).textSelection(.enabled)
                }
            } else {
                Text("This project has no AGENTS.md. You can continue without one.")
            }
        }
    }

    private var roles: some View {
        let id = draft.profileIDs[selectedRole] ?? selectedRole
        let shared = setupRoles.filter { draft.profileIDs[$0] == id }
        return VStack(alignment: .leading, spacing: 8) {
            Text("Choose the team").font(.title3.bold())
            Text("Only the Implementer can edit the isolated copy. Everyone except the Final Verifier reopens the same conversation to report.")
            ForEach(setupRoles, id: \.self) { role in
                let choice = role == "manager" ? draft.manager : draft.profiles[draft.profileIDs[role] ?? ""] ?? AgentChoice()
                HStack {
                    Text(role.roleTitle)
                    Text(choice.config.completeProfile ? choice.config.profileLabel : "Choose a provider, model and effort")
                        .foregroundColor(choice.config.completeProfile ? .secondary : .orange)
                    if role != "manager" {
                        Button("Edit") { selectedRole = role }.accessibilityLabel("Edit \(role.roleTitle)")
                    }
                }
            }
            if draft.profileIDs.values.allSatisfy({ draft.profiles[$0] == AgentChoice() }) {
                importChoices
            }
            if draft.manager.config.completeProfile && draft.profileIDs.values.contains(where: { draft.profiles[$0] == AgentChoice() }) {
                Button("Use the Manager’s provider and model for empty roles") { draft.fillEmptyRoles() }
            }
            Picker("Edit role", selection: $selectedRole) {
                ForEach(Array(setupRoles.dropFirst()), id: \.self) { role in Text(role.roleTitle).tag(role) }
            }
            Text("Profile \(id) · \(shared.map(\.roleTitle).joined(separator: ", "))")
            if shared.count > 1 {
                Text("Changes affect every role sharing this profile.")
                Button("Give \(selectedRole.roleTitle) a separate profile") {
                    var unique = selectedRole
                    while draft.profiles[unique] != nil || !draft.source["profiles"][unique].isNull { unique += "_new" }
                    draft.profiles[unique] = draft.profiles[id]
                    draft.profileIDs[selectedRole] = unique
                }
            }
            SetupProfileFields(context: context, role: selectedRole, choice: Binding(
                get: { draft.profiles[id] ?? AgentChoice() }, set: { draft.profiles[id] = $0 }
            ), draft: draft).id(selectedRole)
        }
    }

    @ViewBuilder private var importChoices: some View {
        let choices = draft.codexSuggestions
        if !choices.isEmpty {
            DisclosureGroup("Review Codex settings found in this project") {
                VStack(alignment: .leading, spacing: 5) {
                    Text("LLMRelay recognizes the built-in OpenAI CLI as Codex. Shared profiles stay linked. Check these models against your installed CLI.")
                    ForEach(setupRoles, id: \.self) { role in
                        if let choice = choices[role] { Text("\(role.roleTitle) · \(choice.config.profileLabel)") }
                    }
                    Button("Use these Codex settings in the draft") { draft.useCodexSuggestions() }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    private var teamCheck: some View {
        let profiles = setupRoles.map { role in
            role == "manager" ? draft.manager.config : draft.profiles[draft.profileIDs[role] ?? ""]?.config ?? J.null
        }
        return VStack(alignment: .leading, spacing: 5) {
            Button(checkingRoles ? "Checking installed CLIs…" : "Check team settings · no model calls") {
                guard context.verifySelection() else { return }
                checkingRoles = true
                checkedProfiles = []
                Task { @MainActor in
                    defer { checkingRoles = false }
                    do {
                        let preview = try await RuntimeInspection.inspect(profiles, model: context.model)
                        guard context.verifySelection() else { return }
                        let local = RuntimeInspection(preview: preview, bindings: [], revision: context.state["revision"])
                        let issues = zip(setupRoles, profiles).compactMap { role, profile in
                            local.issue(profile).map { "\(role.roleTitle) · \($0)" }
                        }
                        compatibility = issues.isEmpty ? "The current CLIs support these settings. Sign-in and live checks are separate." :
                            issues.joined(separator: "\n")
                    } catch is CancellationError {
                        return
                    } catch {
                        compatibility = "Couldn’t check the installed CLIs. " + error.localizedDescription
                    }
                    checkedProfiles = profiles
                }
            }.disabled(checkingRoles || !profiles.allSatisfy(\.completeProfile))
            if checkedProfiles == profiles { Text(verbatim: compatibility) }
        }
    }

    private var review: some View {
        let value = draft.proposal
        let removed = Set(draft.source["verification_contracts"].fields.keys).subtracting(value["verification_contracts"].fields.keys)
        let summary = proposalSummary(value)
        let title = correction ? "Save corrected proposal" : "Save setup proposal"
        return VStack(alignment: .leading, spacing: 8) {
            Text("Review proposal").font(.title3.bold())
            Text(verbatim: summary).textSelection(.enabled)
            if !removed.isEmpty {
                Text("Changing these commands removes their previous contracts. New command lines use exact shell execution.\n\(removed.sorted().joined(separator: ", "))").foregroundColor(.orange)
            }
            if let issue = draft.issue { Text(issue).foregroundColor(.secondary) }
            HStack {
                Button("Discard local proposal", action: finish)
                Button(title) {
                    guard draft.issue == nil, value == draft.proposal else { return }
                    let action: J = correction ? "revise_setup_draft" : "save_setup_draft"
                    context.setupAction(["action": action, "setup_operation_id": context.setupID,
                                         "expected_project_version": context.project["version"], "proposal": value],
                                        title, "Save this proposal for separate approval.\n\n" + summary) { reply in
                        let result = reply["result"]
                        guard result["version"] == context.project["version"],
                              result["detail"]["proposal_hash"].isDigest,
                              result["detail"]["approved_preimages_hash"].isDigest,
                              !correction || result["entity_id"] != context.setupID else {
                            context.model.showError("The proposal receipt did not match this revision. Review the saved proposal before continuing.")
                            return
                        }
                        finish()
                    }
                }.disabled(draft.issue != nil)
            }
        }
    }
}

@MainActor
private struct TripSetup: View {
    let context: ProjectContext
    private let original: SetupDraft
    private let scope: [String]
    private static var drafts: [String: (scope: [String], draft: SetupDraft, editing: Bool)] = [:]
    @State private var draft: SetupDraft
    @State private var editing: Bool
    @State private var visible = false
    private var setup: J { context.setup }
    private var state: String { setup["state"].text }
    private var manager: J { setup.selection("manager")["profile"] }
    private var control: J { setup["manager_control"] }
    private var legacyProposal: Bool {
        !setup["proposal"].isNull && setup["proposal"]["workflow_storage"] != "application"
    }
    private var recoveringFiles: Bool {
        legacyProposal && ["applying", "recovery_required"].contains(state)
    }
    private var correction: Bool {
        ["probing", "preflight_complete", "finalized", "install_authorized", "activated"].contains(state)
    }
    private var canEdit: Bool {
        if !context.managesWorkflow || needsWorkspace || !setup["recoveries"].items.isEmpty { return false }
        if state == "draft" { return true }
        if state == "discovery" { return control["hold"].isNull && !setup.receipt("manager").isNull }
        return correction && setup["sessions"].items.allSatisfy { ["exited", "launch_failed"].contains($0["status"].text) }
    }
    private var needsWorkspace: Bool {
        if state == "workspace_recovery_required" { return true }
        guard ["discovery", "probing"].contains(state) else { return false }
        let status = setup[state == "discovery" ? "discovery_status" : "probe_status"]
        return ["reserved", "recovery_required"].contains(status["workspace_state"].text)
    }

    init(context: ProjectContext) {
        self.context = context
        let initial = SetupDraft(project: context.project, setup: context.setup)
        original = initial
        let key = context.draftScope
        scope = key
        let cached = Self.drafts[context.project.id]
        let restore = cached?.scope == key
        _draft = State(initialValue: restore ? cached?.draft ?? initial : initial)
        _editing = State(initialValue: restore && cached?.editing == true)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            header
            ForEach(setup["recoveries"].items.indices, id: \.self) { index in
                let record = setup["recoveries"].items[index]
                SetupRecovery(context: context, setup: setup, record: record)
                    .id([record["record_id"].text, record["session_id"].text, String(record["task_version"].number ?? -1)])
            }
            if editing && canEdit {
                SetupProposalForm(context: context, draft: $draft, correction: correction) {
                    draft = original
                    editing = false
                    Self.drafts[context.project.id] = nil
                }
            } else {
                if recoveringFiles {
                    InstallationReview(context: context)
                } else if !context.managesWorkflow {
                    Text("Update LLMRelay and restart its service before setting up a team. This service can’t keep setup separate from project files.").foregroundColor(.orange)
                } else if legacyProposal && !needsWorkspace && state != "activated" {
                    Text("This older proposal would change project files. Edit it and save a new proposal in LLMRelay to continue.").foregroundColor(.orange)
                } else {
                    stages
                }
                if canEdit {
                    Button(correction ? "Review and change setup" : "Edit setup proposal") {
                        draft.manager = AgentChoice(manager)
                        editing = true
                    }
                } else if context.managesWorkflow && correction && !needsWorkspace && setup["recoveries"].items.isEmpty {
                    Text("Wait for setup sessions to stop before proposing a correction.")
                }
                if context.trip["readiness"] == "ready" && !setup.isNull && !recoveringFiles {
                    Divider()
                    ProjectRuntime(context: context)
                }
            }
        }
        .onAppear { visible = true }
        .onDisappear {
            visible = false
            if editing || draft != original {
                Self.drafts[context.project.id] = (scope, draft, editing)
            } else if Self.drafts[context.project.id]?.scope == scope {
                Self.drafts[context.project.id] = nil
            }
        }
    }

    private var header: some View {
        let detected = context.trip["detected"]
        let localVersion = detected["manifest_version"].text
        let bundled = context.trip["bundled_version"].text
        let proofs = setupRoles.filter { !setup.receipt($0).isNull }.count
        let activated = state == "activated" && context.trip["readiness"] == "ready"
        return VStack(alignment: .leading, spacing: 8) {
            Text("Team setup").font(.title3.bold())
            if context.managesWorkflow && !recoveringFiles {
                Text("LLMRelay uses its own TRIP \(bundled). Setup leaves your project files and CLI skills unchanged.")
                if !localVersion.isEmpty && localVersion != bundled {
                    let difference = localVersion.compare(bundled, options: .numeric) == .orderedDescending ? "newer" : "older"
                    Text("This project’s TRIP \(localVersion) is \(difference) than LLMRelay’s copy. Your version stays in place.").foregroundColor(.orange)
                } else if context.inspected && !["absent", "compatible"].contains(context.detectedKind) {
                    Text("We found a different local setup. You can leave those files in place.")
                }
            }
            Label("Check project files", systemImage: context.inspected ? "checkmark.circle.fill" : "circle")
            Label("Review the Manager’s suggestions and save your team", systemImage: setup["proposal"].isNull || legacyProposal ? "circle" : "checkmark.circle.fill")
            Label("Check each role · \(proofs) of 6 passed", systemImage: proofs == 6 ? "checkmark.circle.fill" : "circle")
            Label("Activate the team", systemImage: activated ? "checkmark.circle.fill" : "circle")
            Text(activated ? "Before starting tickets, check installed CLIs and verify the team below." :
                 "After activation, verify the team for tickets. Starting and resuming checks can use provider quota.")
            projectInspection
        }
    }

    private var projectInspection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Button("Check project files") {
                    context.setupAction(["action": "inspect_project", "project_id": context.project["id"]],
                                        "Check project files", "Check this repository and record any local TRIP version. This uses no model calls and changes no project files.")
                }.disabled(editing || recoveringFiles || !context.managesWorkflow)
                Text("No model calls.").foregroundColor(.secondary)
                Spacer()
                Button("Diagnostics") { context.model.navigate(.diagnostics) }
            }
            DisclosureGroup("Setup details") {
                VStack(alignment: .leading, spacing: 5) {
                    Text("Project files · \(context.detectedKind.words)")
                    Text("Team · \(context.trip["readiness"].text.words)")
                    Text(verbatim: context.trip["reason"].text)
                    if !setup.isNull { Text("Setup \(context.setupID.text) · \(state.words)") }
                }.textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
            }
            if !context.trip["detected"]["configuration_error"].isNull {
                Text("We couldn’t read local TRIP settings safely. Choose team settings in LLMRelay.")
            }
            if !setup["error"].text.isEmpty {
                Text("Setup needs attention. Review the recovery options below or open Diagnostics.")
                DisclosureGroup("Technical details") { Text(verbatim: setup["error"].text).textSelection(.enabled) }
            }
            if !setup["proposal"].isNull {
                DisclosureGroup("Saved proposal and setup evidence") {
                    VStack(alignment: .leading, spacing: 8) {
                        Text(verbatim: proposalSummary(setup["proposal"]))
                        Text("Proposal \(setup["proposal_hash"].text)")
                        Text(verbatim: setup["proposal"]["agents_file"]["approved_content"].text)
                        ForEach(setupRoles, id: \.self) { role in
                            let receipt = setup.receipt(role)
                            let selection = setup.selection(role)
                            Text("\(role.roleTitle) · \(receipt.isNull ? "No matching setup receipt" : "Setup receipt recorded \(receipt["created_at"].localTime)")")
                            Text("Profile \(selection["profile_hash"].text)\nAdapter \(selection["current_adapter_hash"].text)")
                            if !receipt["reused_from_receipt_id"].isNull { Text("Reused proof \(receipt["reused_from_receipt_id"].text)") }
                        }
                    }.textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }
    }

    @ViewBuilder private var stages: some View {
        switch needsWorkspace ? "workspace_recovery_required" : state {
        case "", "aborted", "superseded":
            if !context.inspected {
                Text("Choose Check project files above to begin.")
            } else {
                if context.trip["readiness"] == "ready" {
                    Text("This team has no current setup record. Review the project and prepare a new team.")
                }
                Text("Choose a Manager to read project information and suggest settings. Sign in through your provider’s CLI.")
                SetupProfileFields(context: context, role: "manager", choice: $draft.manager)
                Text("Preparing an isolated workspace checks compatibility without starting an agent. Start discovery separately to use your provider account.")
                Button("Prepare discovery workspace") { begin(draft.manager.config, retry: false) }
                    .disabled(!draft.manager.config.completeProfile)
            }
        case "workspace_recovery_required":
            if setup["probe_attempt_id"].isNull {
                Text("Recover the discovery workspace with its original manager · \(manager.profileLabel)")
                Button("Retry discovery workspace reservation") { begin(manager, retry: true) }
                    .disabled(!manager.completeProfile || setup["discovery_attempt_id"].text.isEmpty)
            } else {
                authorizeProbes(retry: true)
            }
        case "discovery": discovery
        case "draft":
            authorizeProbes(retry: false)
        case "probing", "preflight_complete":
            let permits = setup["probe_status"]["issued_permits"].number
            let outstanding = permits ?? 0
            let missing = setupRoles.filter { setup.receipt($0).isNull }
            if missing.isEmpty && (permits == 0 || (state == "preflight_complete" && setup["probe_attempt_id"].isNull)) {
                InstallationReview(context: context)
            } else if !setup["probe_attempt_id"].text.isEmpty {
                Text("Run setup checks").font(.title3.bold())
                Text("Resume each role once to collect its report, except the Final Verifier. Starting and resuming can use quota.")
                if outstanding > Int64(missing.count) {
                    Text("The service still requires checks for previously recorded profiles. Only roles with an outstanding permit can launch.")
                }
                ForEach(setupRoles, id: \.self) { role in
                    SetupInvocation(context: context, role: role, discovery: false, recheck: outstanding > Int64(missing.count))
                }
            } else {
                Text("Required proof is missing. Review the saved proposal and prepare a correction.")
            }
        case "activated":
            if context.trip["readiness"] != "ready" {
                Text("Your saved team needs attention. Check project files again or review and change setup.")
            }
        default:
            Text("This setup state is unavailable in this app. Refresh before continuing.")
        }
    }

    private func begin(_ profile: J, retry: Bool) {
        guard context.managesWorkflow, context.verifySelection() else { return }
        let reserve = {
            guard visible, retry || draft.manager.config == profile else { return }
            context.setupAction(["action": "begin_setup", "project_id": context.project["id"],
                                 "expected_project_version": context.project["version"], "host_manager": profile],
                                retry ? "Retry discovery workspace reservation" : "Prepare discovery workspace",
                                "Reserve an isolated workspace for \(profile.profileLabel). No model calls. You’ll decide when to start discovery.")
        }
        if retry {
            reserve()
        } else {
            preflightTripProbe(profile, model: context.model, submit: reserve)
        }
    }

    private var discovery: some View {
        let action = control["next_action"]["action"].text
        let current = manager == draft.manager.config
        let restart = current && !control["hold"].isNull && control["quiescent"].flag && action == "change"
        let title = restart ? "Restart discovery manager" : "Change discovery manager"
        return VStack(alignment: .leading, spacing: 10) {
            Text("Discovery manager").font(.title3.bold())
            if action == "launch" && control["hold"].isNull && setup.receipt("manager").isNull &&
                setup.selection("manager")["compatibility"].allowsFreshCheck && setup["recoveries"].items.isEmpty &&
                !setup["sessions"].items.contains(where: { $0["attempt_id"] == setup["discovery_attempt_id"] }) {
                Text("Setup is paused. The Manager hasn’t started. Choose Launch manager discovery below when you’re ready.")
                Text("The Manager can read selected project files. Launch and a later resume can both use quota. Each session may make several model requests.")
            } else if canEdit {
                Text("The Manager has reported. Edit the setup proposal below to review suggestions and choose the team.")
            } else {
                Text(verbatim: control["next_action"]["reason"].text)
            }
            DisclosureGroup("Manager details") {
                ForEach(["current", "requested", "effective"], id: \.self) { key in
                    Text("\(key.capitalized) · \(control[key].isNull ? "Unavailable" : control[key].profileLabel)")
                }
            }
            if action == "stop" || action == "retry_stop" {
                Button(action == "retry_stop" ? "Retry Stop discovery manager" : "Stop discovery manager") {
                    context.setupAction(["action": "stop_setup_manager", "setup_operation_id": context.setupID,
                                         "expected_project_version": context.project["version"]],
                                        action == "retry_stop" ? "Retry Stop discovery manager" : "Stop discovery manager",
                                        "Retire discovery authority and request an interrupt only for \(manager.profileLabel).\nAttempt \(setup["discovery_attempt_id"].text)\nWait for confirmed exit before replacing it.")
                }
            }
            SetupInvocation(context: context, role: "manager", discovery: true)
            if ["change", "launch"].contains(action) && control["quiescent"].flag {
                DisclosureGroup("Change the discovery profile or prepare a restart") {
                    VStack(alignment: .leading) {
                        SetupProfileFields(context: context, role: "manager", choice: $draft.manager)
                        Button(title) {
                            let profile = draft.manager.config
                            guard context.verifySelection() else { return }
                            preflightTripProbe(profile, model: context.model) {
                                guard visible, !editing, draft.manager.config == profile else { return }
                                context.setupAction(["action": "change_setup_manager", "setup_operation_id": context.setupID,
                                                     "expected_project_version": context.project["version"], "host_manager": profile],
                                                    title, "Replace \(manager.profileLabel) with \(profile.profileLabel). This prepares a new workspace. You’ll start the Manager separately.")
                            }
                        }.disabled(!draft.manager.config.completeProfile || (current && !restart))
                    }
                }
            }
            if !canEdit { Text("When the first session stops, resume it once to collect the Manager’s suggestions.") }
        }
    }

    private func authorizeProbes(retry: Bool) -> some View {
        let missing = setupRoles.filter { setup.receipt($0).isNull }
        let title = retry ? "Retry setup workspace" : "Authorize team checks"
        let profiles = setupRoles.map { "\($0.roleTitle) · \(setup.selection($0)["profile"].profileLabel)" }.joined(separator: "\n")
        let ready = setupRoles.allSatisfy { role in
            let selection = setup.selection(role)
            let proposal = setup["proposal"]
            let proposed = role == "manager" ? proposal["host_manager"] : proposal["profiles"][proposal["roles"][role]["profile"].text]
            return selection["profile"].completeProfile && selection["profile"] == proposed &&
                selection["profile_hash"].isDigest && selection["current_adapter_hash"].isDigest
        }
        let detail = "Allow checks for these six roles in an isolated workspace. Matching checks may be reused. You launch each separately. Launches and resumes can use quota. Each session can make several model requests. Activation needs separate approval."
        return VStack(alignment: .leading, spacing: 8) {
            Text("Review selected profiles").font(.headline)
            Text(verbatim: profiles)
            Text("\(missing.count) of 6 roles need checks. The service confirms which results it can reuse.")
            Text(detail)
            if !ready { Text("The selected profiles do not match this proposal. Refresh and check the saved settings.") }
            Button(title) {
                context.setupAction(["action": "authorize_setup_probes", "setup_operation_id": context.setupID,
                                     "proposal_hash": setup["proposal_hash"]],
                                    title, "\(detail)\n\n\(profiles)\nProposal \(setup["proposal_hash"].text)")
            }.disabled(!ready || !setup["proposal_hash"].isDigest)
        }
    }
}

private func conflictingRole(_ role: String, attempt: J, sessions: [J]) -> String? {
    let readers = ["explorer", "plan_reviewer", "code_reviewer", "final_verifier"]
    return sessions.first { row in
        let other = row["role"].text
        return !attempt.text.isEmpty && row["attempt_id"] == attempt &&
            ["launch_reserved", "running", "interrupt_requested", "recovery_required"].contains(row["status"].text) &&
            ((role == "implementer" && readers.contains(other)) || (readers.contains(role) && other == "implementer"))
    }?["role"].text.roleTitle
}

@MainActor
private struct SetupInvocation: View {
    let context: ProjectContext
    let role: String
    let discovery: Bool
    var recheck = false
    @State private var visible = false
    private var setup: J { context.setup }
    private var attempt: J { setup[discovery ? "discovery_attempt_id" : "probe_attempt_id"] }
    private var selected: J { setup.selection(role) }
    private var session: J {
        setup["sessions"].items.last { $0["attempt_id"] == attempt && $0["role"].text == role } ?? .null
    }
    private var live: J {
        context.state["active_sessions"].items.first {
            $0.id == session.id && $0["attempt_id"] == attempt && $0["setup_operation_id"] == context.setupID &&
                $0["role"].text == role && $0["generation"] == session["generation"] && $0["status"] == session["status"] &&
                $0["resume_count"] == session["resume_count"] && $0["provider"] == selected["profile"]["provider"] &&
                $0["validation_cell"].text == (discovery ? "trip_setup_discovery" : "trip_setup_probe")
        } ?? .null
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider()
            Text("\(role.roleTitle) · \(selected["profile"].profileLabel)").font(.headline)
            if !session.isNull {
                HStack {
                    Text("\(session["status"].text.words) · \(session["readiness"].text.words)")
                    context.sessionLink(session)
                }
                if !session["input_control"].isNull { Text("Release keyboard control in Sessions to let automatic progress continue.") }
                if !session["launch_error"].text.isEmpty {
                    DisclosureGroup("Launch details") { Text(verbatim: session["launch_error"].text).textSelection(.enabled) }
                }
            }
            if discovery && !setup["manager_control"]["hold"].isNull {
                Text("Launch and resume are held until the manager is replaced.")
            } else if !setup.receipt(role).isNull && (!recheck || setup.receipt(role)["generation_id"] == live["role_generation_id"]) {
                Text("Matching setup receipt recorded.")
            } else if !selected["compatibility"].allowsFreshCheck {
                Text(verbatim: selected["compatibility"]["message"].text)
            } else if let other = conflictingRole(role, attempt: attempt, sessions: setup["sessions"].items) {
                Text("Wait for \(other) to stop in this attempt.")
            } else if setup["recoveries"].items.contains(where: { $0["attempt_id"] == attempt }) {
                Text("Resolve this attempt’s recovery records first.")
            } else if discovery && setup["manager_control"]["next_action"]["action"].text != (session.isNull ? "launch" : "change") {
                Text("Wait for manager control to permit the next discovery action.")
            } else if !attempt.text.isEmpty && selected["profile"].completeProfile && selected["profile_hash"].isDigest {
                actions
            } else {
                Text("This role has no complete setup profile. Refresh or review the saved team settings.")
            }
        }
        .onAppear { visible = true }
        .onDisappear { visible = false }
    }

    @ViewBuilder private var actions: some View {
        let fresh = setup["continuation_actions"].items.first {
            $0["binding"]["attempt_id"] == attempt && $0["binding"]["role"].text == role &&
                $0["binding"]["session_id"].text == session.id && $0["operation"] == "trip_setup_dispatch"
        }
        let compatible = selected["compatibility"].allowsCheckResume
        if let fresh {
            let binding = fresh["binding"]
            Text(verbatim: fresh["reason"].text)
            Text(verbatim: fresh["accounting_note"].text)
            if fresh["kind"] == "fresh_accounted_retry" && fresh["enabled"].flag && !live.isNull &&
                !binding["rejection_event_id"].text.isEmpty && !binding["transcript_epoch"].text.isEmpty &&
                ["task_id", "role_generation_id", "transcript_epoch", "resume_count", "setup_permit_id", "config_revision"].allSatisfy({ binding[$0] == live[$0] }) {
                launch("Start fresh accounted setup session", rejection: binding)
            }
        } else if session.isNull {
            launch(discovery ? "Launch manager discovery" : "Launch \(role.roleTitle) probe")
        } else if role != "final_verifier" && session["status"] == "exited" && session["has_native_session"].flag &&
                    session["resume_count"] == 0 && compatible {
            if live["transcript_epoch"].text.isEmpty || live["has_newer_generation"].checked ||
                live["launch"]["executable_version"].text.trimmed.isEmpty {
                Text("The exact stopped session is unavailable. Refresh or review Diagnostics.")
            } else {
                Button("Resume \(role.roleTitle) reporting turn") {
                    context.sendProbe(["kind": "role_resume", "session_id": session["id"], "prompt": "",
                                  "expected_epoch": live["transcript_epoch"]], "Resume \(role.roleTitle) reporting turn",
                                 "Resume \(role.roleTitle) once for \(context.project["display_name"].text) to collect the report. This can use provider quota.\n\n" + source + "\nSession \(session.id) · \(live["transcript_epoch"].text)",
                                 profile: selected["profile"], expectedVersion: live["launch"]["executable_version"].text,
                                 stillSelected: { visible },
                                 success: { response in
                        let result = response["result"]
                        guard result["status"] == "running_resumed_unverified", result["attempt_id"] == attempt,
                              result["task_id"] == live["task_id"], result["role_generation_id"] == live["role_generation_id"],
                              result["launch"]["role"] == session["role"], result["launch"]["provider"] == session["provider"] else {
                            context.model.showError("The retained resume receipt did not match this setup session. Check Sessions before continuing.")
                            return
                        }
                    })
                }
            }
        } else if ["launch_failed", "exited"].contains(session["status"].text) {
            if !compatible { Text(verbatim: selected["compatibility"]["message"].text) }
            launch(discovery ? "Retry manager discovery" : "Retry \(role.roleTitle) with a fresh session")
        }
    }

    private var source: String {
        "\(role.roleTitle) · \(selected["profile"].profileLabel)\nSetup \(context.setupID.text)\nAttempt \(attempt.text)\nProfile \(selected["profile_hash"].text)"
    }

    private func launch(_ title: String, rejection: J = .null) -> some View {
        Button(title) {
            var body: J = ["kind": "trip_setup_dispatch", "attempt_id": attempt, "role": .string(role)]
            if !rejection.isNull { body["fresh_resume_rejection"] = rejection }
            let effect = discovery ? "The Manager can read selected project files and suggest setup steps." :
                "Run a \(role.setupAuthority) check in a separate test workspace. Your project files stay unchanged."
            let cost = "Start \(selected["profile"]["provider"].text.capitalized) for \(context.project["display_name"].text)? This can use account quota."
            context.sendProbe(body, title, "\(cost)\n\(effect)\n\(context.project["repository_path"].text)\n\n" + source,
                              profile: selected["profile"], stillSelected: { visible })
        }
    }
}

@MainActor
private struct SetupRecovery: View {
    let context: ProjectContext
    let setup: J
    let record: J
    @State private var evidence = ""

    private var matches: Bool {
        let attempt = record["attempt_id"]
        guard record["state"] == "attention_required", record["task_version"].number != nil,
              !record["record_id"].text.isEmpty, !record["task_id"].text.isEmpty, !attempt.text.isEmpty,
              !record["session_id"].text.isEmpty, setup["sessions"].items.contains(where: {
                  $0["id"] == record["session_id"] && $0["attempt_id"] == attempt && $0["role"] == record["role"]
              }) else { return false }
        switch record["validation_cell"].text {
        case "trip_setup_discovery": return attempt == setup["discovery_attempt_id"] && record["task_id"] == setup["validation_task_id"]
        case "trip_setup_probe": return attempt == setup["probe_attempt_id"] && record["task_id"] == setup["validation_task_id"]
        case "trip_runtime_probe":
            return setup["runtime_admissions"].items.contains { admission in
                admission["project_id"] == context.project["id"] && admission["id"] == record["runtime_admission_id"] &&
                    admission["probes"].items.contains { $0["session_id"] == record["session_id"] && $0["attempt_id"] == attempt }
            }
        default: return false
        }
    }

    var body: some View {
        GroupBox("Recover \(record["role"].text.roleTitle) · \(record["validation_cell"].text.words)") {
            VStack(alignment: .leading, spacing: 8) {
                Text("Attempt \(record["attempt_id"].text) · Session \(record["session_id"].text) · \(record["session_status"].text.words)")
                if matches {
                    SetupText(label: "Describe what happened before checking for stopped processes", text: $evidence)
                    HStack {
                        Button("Check recovery and continue") { resolve(cancel: false) }
                        Button("Verify and cancel", role: .destructive) { resolve(cancel: true) }
                    }.disabled(evidence.trimmed.isEmpty || evidence.utf8.count > 65536)
                } else {
                    Text("The exact recovery source is missing. Refresh and review Diagnostics.")
                }
            }.padding(6)
        }
    }

    private func resolve(cancel: Bool) {
        guard matches else { return }
        let effect = cancel ? "Verify process ownership and cancel the validation attempt and task." :
            "Check that the recorded processes stopped. Resuming requires another decision."
        context.send(["kind": "resolve_recovery", "task_id": record["task_id"], "attempt_id": record["attempt_id"],
                      "recovery_id": record["record_id"], "session_id": record["session_id"], "expected_version": record["task_version"],
                      "decision": cancel ? "cancel" : "confirm_quiescent", "evidence": .string(evidence)],
                     cancel ? "Verify and cancel" : "Check recovery and continue",
                     "\(effect)\nSetup \(setup["setup_operation_id"].text)\nTask \(record["task_id"].text) · Attempt \(record["attempt_id"].text)\nSession \(record["session_id"].text)\nRecord \(record["record_id"].text)\n\n\(evidence)") { reply in
            let result = reply["result"]
            let states = cancel ? ["recovery_cancelled"] : ["recovery_quiescence_confirmed", "recovery_identity_confirmed_more_pending"]
            guard result["entity_kind"] == "attempt", result["entity_id"] == record["attempt_id"],
                  states.contains(result["state"].text), result.advances(record["task_version"]) else {
                context.model.showError("The recovery decision was not confirmed. Check this record before continuing.")
                return
            }
        }
    }
}

private func matchesInstallation(_ setup: J) -> Bool {
    let files = setup["final_files"].items
    guard setup["installation_source_binding_complete"].flag, !files.isEmpty,
          setup["proposal_hash"].isDigest, setup["approved_preimages_hash"].isDigest,
          setup["final_source_set_hash"].isDigest else { return false }
    var paths = Set<String>(), sources = [J](), destinations = [J]()
    for file in files {
        let path = file["relative_path"].text, before = file["preimage_content"]
        guard !path.isEmpty, paths.insert(path).inserted, case .string(let after) = file["content"],
              desktopDigest(after) == file["source_sha256"].text, file.fields["preimage_content"] != nil,
              file.fields["preimage_sha256"] != nil else { return false }
        if case .string(let text) = before {
            guard desktopDigest(text) == file["preimage_sha256"].text else { return false }
        } else if !before.isNull || !file["preimage_sha256"].isNull { return false }
        var entry: J = ["relative_path": .string(path), "preimage_sha256": file["preimage_sha256"]]
        destinations.append(entry)
        entry["source_sha256"] = file["source_sha256"]
        sources.append(entry)
    }
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
    func matches(_ entries: [J], _ hash: J) -> Bool {
        guard let data = try? encoder.encode(entries) else { return false }
        return desktopDigest(String(decoding: data, as: UTF8.self)) == hash.text
    }
    return matches(sources, setup["final_source_set_hash"]) && matches(destinations, setup["approved_preimages_hash"])
}

private struct InstallationFile: View {
    let file: J
    @State private var expanded = false

    var body: some View {
        let path = file["relative_path"].text
        DisclosureGroup(isExpanded: $expanded) {
            if expanded {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Before · \(file["preimage_sha256"].isNull ? "File absent" : file["preimage_sha256"].text)").font(.headline)
                    if !file["preimage_content"].isNull { contents(file["preimage_content"].text, path: path) }
                    Text("After · \(file["source_sha256"].text)").font(.headline)
                    contents(file["content"].text, path: path)
                }.frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
            }
        } label: {
            Text(verbatim: path + (file["preimage_content"].isNull ? " · New file" : " · Replace existing file"))
        }
    }

    @ViewBuilder private func contents(_ source: String, path: String) -> some View {
        if path.hasSuffix(".json") {
            if let document = try? JSONDecoder().decode(J.self, from: Data(source.utf8)) {
                Text(verbatim: outline(document, indent: "")).font(.body.monospaced())
            } else {
                Text("This file could not be read as structured settings. Check the file in the repository before continuing.")
            }
        } else {
            Text(verbatim: source).font(.body.monospaced())
        }
    }

    private func outline(_ value: J, indent: String) -> String {
        switch value {
        case .object(let fields):
            if fields.isEmpty { return "Empty group" }
            return fields.keys.sorted().map { key in
                "\n\(indent)\(key) · " + outline(value[key], indent: indent + "  ")
            }.joined()
        case .array(let items):
            if items.isEmpty { return "Empty list" }
            return items.enumerated().map { index, item in
                "\n\(indent)\(index + 1). " + outline(item, indent: indent + "  ")
            }.joined()
        case .string(let text): return "“\(text)”"
        case .int(let number): return String(number)
        case .double(let number): return String(number)
        case .bool(let enabled): return enabled ? "True" : "False"
        case .null: return "No value"
        }
    }
}

@MainActor
private struct InstallationReview: View {
    let context: ProjectContext
    private var setup: J { context.setup }
    private var hash: J { setup["proposal_hash"] }
    private var identity: String {
        "Proposal \(hash.text)\nDestination set \(setup["approved_preimages_hash"].text)\nSource set \(setup["final_source_set_hash"].text)"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 9) {
            if setup["proposal"]["workflow_storage"] == "application" {
                activation
            } else if ["applying", "recovery_required"].contains(setup["state"].text) {
                Text("Finish an earlier file update").font(.title3.bold())
                Text("This older setup already started installing files. Recovery can overwrite project files, including local skills. Check the versions and changes before continuing.").foregroundColor(.orange)
                ForEach(setup["final_files"].items.indices, id: \.self) { index in
                    InstallationFile(file: setup["final_files"].items[index])
                }
                Text(verbatim: identity).font(.caption.monospaced()).textSelection(.enabled)
                if matchesInstallation(setup) {
                    recovery
                } else {
                    Text("The file preview is incomplete or differs from the recorded source. Refresh and check Diagnostics before continuing.")
                }
            }
        }
    }

    @ViewBuilder private var activation: some View {
        let stopped = setup["sessions"].items.allSatisfy { ["exited", "launch_failed"].contains($0["status"].text) }
        Text("Activate the team").font(.title3.bold())
        if !stopped || !setup["recoveries"].items.isEmpty {
            Text("Wait for all setup sessions to finish and resolve any recovery steps above.")
        } else if !context.managesWorkflow || !hash.isDigest || setupRoles.contains(where: { setup.receipt($0).isNull }) {
            Text("Some setup details are missing. Refresh and check the saved proposal.")
        } else {
            Text("All six roles passed their checks. Activate the saved team in LLMRelay, then verify it for tickets.")
            Button("Activate team in LLMRelay") {
                context.setupAction(["action": "adopt_installation", "project_id": context.project["id"],
                                     "expected_project_version": context.project["version"], "configuration": setup["proposal"]],
                                    "Activate team in LLMRelay",
                                    "Use the reviewed settings for \(context.project["display_name"].text). No project files will change.\n\n" +
                                    proposalSummary(setup["proposal"]) + "\n\nProposal \(hash.text)")
            }
        }
    }

    @ViewBuilder private var recovery: some View {
        let paths = setup["final_files"].items.map { $0["relative_path"].text }.joined(separator: "\n")
        if setup["approved_source_set_hash"] != setup["final_source_set_hash"] {
            Text("The approved source differs from the prepared files. Refresh and review Diagnostics.")
        } else if let recovery = setup["continuation_actions"].items.first(where: {
            $0["kind"] == "recover_setup_apply" && $0["operation"] == "recover_installation" &&
                $0["binding"]["setup_operation_id"] == context.setupID && $0["binding"]["project_id"] == context.project["id"]
        }) {
            Text(verbatim: recovery["reason"].text)
            Button("Resume previously approved file changes") {
                context.setupAction(["action": "recover_installation", "setup_operation_id": context.setupID],
                                    "Resume previously approved file changes", "Recovery can overwrite project files. Check existing files and continue only the remaining approved writes. Files that changed since approval block recovery.\n\(paths)\n\n\(identity)")
            }.disabled(!recovery["enabled"].flag || setup["state"] != "recovery_required")
        } else {
            Text("Wait for installation reconciliation. Refresh and check Diagnostics.")
        }
    }
}

struct RuntimeInspection {
    let preview: J
    let bindings: [J]
    let revision: J

    @MainActor
    static func inspect(_ profiles: [J], model: DesktopModel) async throws -> J {
        var selections: [J] = []
        for profile in profiles where profile.completeProfile {
            let selection: J = ["provider": profile["provider"], "model": profile["model"], "effort": profile["effort"]]
            if !selections.contains(selection) { selections.append(selection) }
        }
        guard !selections.isEmpty else { throw DesktopError.invalid }
        return try await inspectSelections(selections, model: model)
    }

    @MainActor
    static func authorizationIssue(_ admission: J, model: DesktopModel) async throws -> String? {
        let probes = admission["probes"].items
        let requested = probes.filter { ["pending_approval", "authorized"].contains($0["state"].text) }
        guard !requested.isEmpty, admission["fresh_call_count"].number == Int64(requested.count),
              Set(probes.map { $0["role"].text }).count == probes.count,
              probes.allSatisfy({ setupRoles.contains($0["role"].text) && $0["profile"].completeProfile &&
                  !$0["executable_version"].text.trimmed.isEmpty &&
                  ["pending_approval", "authorized", "current"].contains($0["state"].text) }) else {
            return "The verification group is incomplete. Refresh or prepare the affected role again."
        }
        let preview = try await inspect(probes.map { $0["profile"] }, model: model)
        let local = RuntimeInspection(preview: preview, bindings: [], revision: model.state["revision"])
        for probe in probes {
            if let issue = local.issue(probe["profile"], expectedVersion: probe["executable_version"].text) {
                return probe["role"].text.roleTitle + " · " + issue
            }
        }
        if let agy = requested.first(where: { $0["profile"]["provider"] == "agy" }) {
            let status = try await model.read("/api/providers/agy/installation")
            try Task.checkCancellation()
            return agyProbeIssue(local.installation(agy["profile"]), status: status)
        }
        return nil
    }

    func installation(_ profile: J) -> J {
        preview["installations"].items.first { $0["provider"] == profile["provider"] } ?? .null
    }

    @MainActor
    func issue(_ profile: J, expectedVersion: String = "") -> String? {
        let check = preview["checks"].items.first { row in
            ["provider", "model", "effort"].allSatisfy { row[$0] == profile[$0] }
        }
        guard let check else { return "No local check matched this profile." }
        do {
            return try tripProbeIssue(installation(profile), check: check, expectedVersion: expectedVersion)
        } catch {
            return "The service could not confirm compatibility. Check the service version and inspect again."
        }
    }
}

@MainActor
private struct ProjectRuntime: View {
    let context: ProjectContext
    @State private var selection = ""
    @State private var role = ""
    @State private var socket = ""
    @State private var inspection: RuntimeInspection?
    @State private var inspecting = false
    @State private var inspectionError = ""

    private var current: RuntimeInspection? {
        inspection?.revision == context.state["revision"] ? inspection : nil
    }

    private var active: J {
        if context.setup["state"] == "activated" { return context.setup }
        return context.state["trip_setups"].items.first {
            $0["project_id"] == context.project["id"] && $0["state"] == "activated" &&
                $0["setup_operation_id"] == context.setup["supersedes_setup_operation_id"]
        } ?? .null
    }

    private var admissions: [J] {
        active["runtime_admissions"].items.filter {
            !$0.id.isEmpty && $0["project_id"].text == context.project.id && $0.fields["task_id"] == J.null
        }
    }

    private var configuration: J { context.trip["configuration"] }
    private var defaults: J { context.project["settings"]["roles"] }
    private var socketValid: Bool {
        socket.isEmpty || (socket.hasPrefix("/") && socket.utf8.count <= 4096 && !socket.contains("\0"))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Verify the team for tickets").font(.title3.bold())
            Text("Check installed CLIs first. If a role needs a test, prepare it, approve the sessions, run the checks and publish the results. Tests use empty workspaces. Working in your main folder needs separate approval.")
            if !active.isNull && !configuration.id.isEmpty && configuration["id"] == context.trip["active_config_revision_id"] &&
                configuration["id"] == context.project["settings"]["trip_config_revision_id"] {
                DisclosureGroup("Active setup details") {
                    Text("Active revision \(configuration["revision"].number ?? 0) · \(configuration.id)").textSelection(.enabled)
                }
                if active["setup_operation_id"] != context.setupID {
                    Text("These checks use the activated setup \(active["setup_operation_id"].text). The pending correction has separate setup checks.")
                    ForEach(active["recoveries"].items.indices, id: \.self) { index in
                        let record = active["recoveries"].items[index]
                        SetupRecovery(context: context, setup: active, record: record)
                            .id([record["record_id"].text, record["session_id"].text, String(record["task_version"].number ?? -1)])
                    }
                }
                Button(inspecting ? "Checking…" : "Check CLI versions and runtime proofs") { inspect() }
                    .disabled(inspecting)
                Text("Local checks use no model calls. Check again after a CLI update. Sign-in, folder trust and quota may still need attention.")
                    .font(.caption).foregroundColor(.secondary)
                if !inspectionError.isEmpty { Text(verbatim: inspectionError) }
                ForEach(setupRoles, id: \.self) { key in runtimeRole(key) }
                prepareControls
                if admissions.isEmpty {
                    Text("No project verification group has been prepared.")
                } else {
                    Picker("Verification group", selection: $selection) {
                        Text("Choose a recorded group").tag("")
                        ForEach(admissions, id: \.id) { group in
                            Text("\(group["created_at"].localTime) · \(group["state"].text.words) · \(group.id)").tag(group.id)
                        }
                    }
                    if let admission = admissions.first(where: { $0.id == selection }) {
                        group(admission)
                    } else if !selection.isEmpty {
                        Text("The selected group is unavailable. Refresh or select a group explicitly.")
                    }
                }
            } else {
                Text("The active setup and project defaults cannot be matched. Refresh and check Diagnostics.")
            }
        }
        .onAppear {
            guard selection.isEmpty else { return }
            let correction = active["continuation_actions"].items.first {
                $0["kind"] == "prepare_corrected_runtime" && $0["operation"] == "prepare_runtime_admission" && $0["enabled"].flag &&
                    $0["binding"]["project_id"].text == context.project.id && $0["binding"].fields["task_id"] == J.null
            }
            selection = correction?["binding"]["admission_id"].text ?? admissions.first?.id ?? ""
        }
    }

    private func inspect() {
        guard context.verifySelection(), !inspecting else { return }
        inspection = nil
        inspectionError = ""
        inspecting = true
        Task {
            defer { inspecting = false }
            do {
                let preview = try await RuntimeInspection.inspect(setupRoles.map { defaults[$0] }, model: context.model)
                let reply = try await context.model.read("/api/diagnostics/runtime-bindings")
                guard case let .array(bindings) = reply["bindings"] else { throw DesktopError.invalid }
                guard context.verifySelection() else { return }
                inspection = RuntimeInspection(preview: preview, bindings: bindings, revision: context.state["revision"])
            } catch is CancellationError {
                return
            } catch {
                inspectionError = "Could not check CLI versions and proofs. " + error.localizedDescription
            }
        }
    }

    private func runtimeRole(_ key: String) -> some View {
        let profile = defaults[key]
        let selected = active.selection(key)
        let publications = admissions.flatMap { $0["probes"].items }.filter {
            $0["role"].text == key && $0["state"] == "published" && matchesActive($0)
        }
        let version = publications.first?["executable_version"].text ?? ""
        let setupVersion = selected["compatibility"]["observed_version"].text
        let installed = current?.installation(profile)["executable_version"].text ?? ""
        let installedLabel = current == nil ? "Unchecked" : (installed.isEmpty ? "Unknown" : installed)
        let recordedLabel = publications.isEmpty ? "No proof" : (version.isEmpty ? "Unknown" : version)
        let capability = ProfileEvidence(project: context.project, setup: active, selection: selected)
            .currentCapability(current?.bindings ?? [], capabilities: context.state["capabilities"].items)
        let proven = !installed.isEmpty && capability["version"].text == installed && selected["profile_hash"].isDigest &&
            publications.contains { probe in
                probe["executable_version"].text == installed && probe["capability_id"].text == capability.id &&
                    probe["capability_key"] == capability["config_hash"]
            }
        return VStack(alignment: .leading, spacing: 4) {
            Text("\(key.roleTitle) · \(profile.profileLabel)").font(.headline)
            Text("Installed · \(installedLabel)    Last published CLI · \(recordedLabel)")
            if publications.isEmpty && !setupVersion.isEmpty {
                Text("Setup observed \(setupVersion). Runtime verification is separate.")
            }
            if current != nil {
                if proven {
                    Text("Current runtime proof · \(capability["checked_at"].localTime)")
                } else if !version.isEmpty && !installed.isEmpty && version != installed {
                    Text("The CLI version changed. This proof does not cover the installed version.")
                } else {
                    Text("No current runtime proof confirmed for this profile.")
                }
                if let issue = prepareIssue(key) {
                    Text(verbatim: issue)
                } else if !proven {
                    Button("Prepare \(key.roleTitle) verification only") { prepare(key) }
                        .disabled(!socketValid)
                }
            }
        }
    }

    private func prepareIssue(_ key: String) -> String? {
        let selected = active.selection(key)
        guard defaults[key].completeProfile, selected["profile_hash"].isDigest, selected["current_adapter_hash"].isDigest,
              ["provider", "model", "effort"].allSatisfy({ defaults[key][$0] == selected["profile"][$0] }) else {
            return "The active profile is incomplete or changed. Check project settings."
        }
        guard let current else { return "Check CLI versions and proofs first." }
        return current.issue(defaults[key])
    }

    private var prepareControls: some View {
        let requested = role.isEmpty ? setupRoles : [role]
        let blocked = requested.contains { prepareIssue($0) != nil }
        return VStack(alignment: .leading, spacing: 8) {
            Picker("Profiles to verify", selection: $role) {
                Text("All six defaults").tag("")
                ForEach(setupRoles, id: \.self) { key in Text(key.roleTitle).tag(key) }
            }
            if current == nil { Text("Check CLI versions and proofs before preparing verification.") }
            if setupRoles.contains(where: { defaults[$0]["provider"] == "claude" }) {
                TextField("Confirmed absolute cmux socket path for legacy Claude checks only", text: $socket)
                if !socketValid { Text("Use an absolute socket path or leave it blank for functional verification.") }
            }
            Button("Prepare exact runtime verification") { prepare(role) }.disabled(blocked || !socketValid)
        }
    }

    private func prepare(_ role: String) {
        let roles = role.isEmpty ? setupRoles : [role]
        guard socketValid, roles.allSatisfy({ prepareIssue($0) == nil }) else { return }
        var body: J = ["action": "prepare_runtime_admission", "project_id": context.project["id"],
                       "expected_version": context.project["version"]]
        if !role.isEmpty { body["role"] = .string(role) }
        let profiles = roles.map { "\($0.roleTitle) · \(defaults[$0].profileLabel)" }.joined(separator: "\n")
        let useSocket = !socket.isEmpty && roles.contains { defaults[$0]["provider"] == "claude" }
        if useSocket { body["cmux_socket_path"] = .string(socket) }
        let detail = "Prepare verification for active revision \(configuration.id) without launching sessions.\nActive setup \(active["setup_operation_id"].text)\n\(profiles)" +
            (useSocket ? "\nLegacy cmux socket \(socket)" : "")
        context.setupAction(body, "Prepare runtime verification", detail) { result in
            selection = result["result"]["entity_id"].text
        }
    }

    private func matchesActive(_ probe: J) -> Bool {
        let key = probe["role"].text, profile = probe["profile"]
        let selected = active.selection(key)
        return setupRoles.contains(key) && probe["settings_revision"].isNull && profile.completeProfile &&
            probe["project_config_revision_id"].text == configuration.id &&
            probe["project_configuration_hash"].isDigest && probe["project_configuration_hash"] == configuration["configuration_hash"] &&
            probe["adapter_hash"].isDigest && probe["adapter"] == profile["adapter"] &&
            probe["adapter_hash"] == selected["current_adapter_hash"] && (key == "manager" || selected["profile"] == profile) &&
            probe["profile_hash"].isDigest && !probe["capability_key"].text.isEmpty &&
            profile["authority"].text == key.setupAuthority && profile["session"].text == key.setupMode &&
            ["provider", "model", "effort"].allSatisfy { profile[$0] == defaults[key][$0] }
    }

    private func superseded(_ probe: J, in admission: J) -> Bool {
        admissions.prefix { $0.id != admission.id }.contains { newer in
            ["authorized", "running", "awaiting_publication", "ready"].contains(newer["state"].text) &&
                newer["probes"].items.contains {
                    $0["role"] == probe["role"] && ["authorized", "running", "awaiting_resume", "evidence_recorded", "current", "published"].contains($0["state"].text)
                }
        }
    }

    private func authorize(_ admission: J, requested: Int, detail: String) {
        guard context.verifySelection(), !inspecting else { return }
        inspecting = true
        Task {
            defer { inspecting = false }
            do {
                let issue = try await RuntimeInspection.authorizationIssue(admission, model: context.model)
                guard selection == admission.id, context.verifySelection() else { return }
                if let issue {
                    inspection = nil
                    context.model.showError(issue)
                    return
                }
                context.setupAction(["action": "authorize_runtime_admission", "admission_id": admission["id"],
                                     "scope_hash": admission["scope_hash"]],
                                    "Approve \(requested) new verification sessions", detail)
            } catch is CancellationError {
                return
            } catch {
                context.model.showError("Could not check the CLIs for this group. " + error.localizedDescription)
            }
        }
    }

    private func group(_ admission: J) -> some View {
        let probes = admission["probes"].items
        let roles = probes.map { $0["role"].text }
        let count = admission["fresh_call_count"].number
        let valid = !probes.isEmpty && Set(roles).count == roles.count && probes.allSatisfy(matchesActive) &&
            admission["scope_hash"].isDigest && (count ?? -1) >= 0
        let summary = probes.map { "\($0["role"].text.roleTitle) · \($0["profile"].profileLabel) · \($0["executable_version"].text) · \($0["state"].text.words)" }.joined(separator: "\n")
        let requested = probes.filter { ["pending_approval", "authorized"].contains($0["state"].text) }.count
        let source = "Group \(admission.id)\nScope \(admission["scope_hash"].text)\nActive setup \(active["setup_operation_id"].text)\nConfiguration \(configuration.id)"
        let repairs = corrections(admission)
        return VStack(alignment: .leading, spacing: 9) {
            DisclosureGroup("Verification details") {
                Text(verbatim: source).font(.caption.monospaced()).textSelection(.enabled)
            }
            Text("Selected group · \(admission["state"].text.words) · \(count ?? 0) new sessions at preparation")
            if !valid { Text("This group does not match the active configuration. Prepare new verification for the current profiles.") }
            if !admission["failure_reason"].text.isEmpty { Text(verbatim: admission["failure_reason"].text) }
            if valid && admission["state"] == "pending_approval" && count == Int64(requested) && requested > 0 &&
                probes.allSatisfy({ ["pending_approval", "authorized", "current"].contains($0["state"].text) }) {
                if probes.contains(where: { superseded($0, in: admission) || groupIssue($0) != nil }) {
                    Text("This group cannot be approved. Check each role below and prepare only the roles that need verification.")
                } else {
                    let cost = "You’ll launch each test separately. Starting and resuming can use quota. Each session may make several model requests."
                    Text(cost)
                    Button("Approve \(requested) new verification sessions") {
                        authorize(admission, requested: requested,
                                  detail: "Allow only these tests. \(cost)\n\(summary)\n\n\(source)")
                    }.disabled(inspecting)
                }
            }
            ForEach(probes.indices, id: \.self) { index in
                let probe = probes[index]
                probeRow(probe, admission: admission, valid: valid, source: source)
            }
            ForEach(repairs.indices, id: \.self) { index in
                let action = repairs[index]
                let key = action["binding"]["role"].text
                Text(verbatim: action["reason"].text)
                Button("Prepare corrected runtime verification · \(key.isEmpty ? "All roles" : key.roleTitle)") { prepare(key) }
                    .disabled(!action["enabled"].flag || !socketValid ||
                              (key.isEmpty ? setupRoles : [key]).contains { prepareIssue($0) != nil })
            }
        }
    }

    private func corrections(_ group: J) -> [J] {
        active["continuation_actions"].items.filter { action in
            let binding = action["binding"]
            return action["operation"] == "prepare_runtime_admission" && action["kind"] == "prepare_corrected_runtime" &&
                binding["project_id"] == context.project["id"] && binding.fields["task_id"] == J.null &&
                binding["admission_id"] == group["id"] && (binding["role"].isNull || setupRoles.contains(binding["role"].text))
        }
    }

    private func groupIssue(_ probe: J) -> String? {
        let version = probe["executable_version"].text
        if version.trimmed.isEmpty { return "This group has no recorded CLI version. Update the service and prepare a new check." }
        return current?.issue(probe["profile"], expectedVersion: version)
    }

    private func probeRow(_ probe: J, admission: J, valid: Bool, source: String) -> some View {
        let key = probe["role"].text, status = probe["state"].text
        let session = active["sessions"].items.first {
            !$0.id.isEmpty && $0["id"] == probe["session_id"] && $0["role"] == probe["role"] &&
                $0["attempt_id"] == probe["attempt_id"] && $0["status"] == probe["session_status"]
        }
        let recovery = active["recoveries"].items.contains { $0["runtime_admission_id"] == admission["id"] && $0["role"] == probe["role"] }
        let conflict = conflictingRole(key, attempt: probe["attempt_id"], sessions: active["sessions"].items)
        let version = probe["executable_version"].text
        let profile = "\(key.roleTitle) · \(probe["profile"].profileLabel) · CLI \(version.isEmpty ? "unknown" : version)"
        let detail = "\(profile)\n\(source)\nProfile \(probe["profile_hash"].text)\nAttempt \(probe["attempt_id"].text)\n\(probe["workspace_path"].text)"
        return VStack(alignment: .leading, spacing: 5) {
            Divider()
            Text(verbatim: profile).font(.headline)
            Text("\(status == "current" ? "Verified at preparation" : status.words) · \(probe["qualification_contract"] == "functional-v2" ? "Functional qualification" : "Legacy or unknown qualification") · \(key.setupMode)")
            if !probe["workspace_path"].text.isEmpty { Text(verbatim: probe["workspace_path"].text).textSelection(.enabled) }
            if let session {
                Text("\(probe["session_status"].text.words) · \(probe["readiness"].text.words) · \(probe["hook_trust"].text.words)")
                context.sessionLink(session)
            }
            if !probe["failure_reason"].text.isEmpty { Text(verbatim: probe["failure_reason"].text) }
            if recovery {
                Text("Resolve this session’s recovery record before continuing.")
            } else if superseded(probe, in: admission) {
                Text("A newer verification covers this role. Select that group to continue.")
            } else if let conflict {
                Text("Wait for \(conflict) to exit before continuing.")
            } else if let issue = groupIssue(probe) {
                Text(verbatim: issue)
            } else if valid && !admission["authorized_at"].text.isEmpty && !probe["attempt_id"].text.isEmpty {
                if status == "evidence_recorded" && probe["session_status"] == "exited" && session != nil {
                    Button("Publish \(key.roleTitle) runtime proof") {
                        context.setupAction(["action": "publish_runtime_proof", "admission_id": admission["id"], "role": probe["role"]],
                                            "Publish runtime proof", "Publish this recorded evidence for the exact selected profile.\n\(detail)\nSession \(probe["session_id"].text)")
                    }
                } else if status == "authorized" && probe["session_id"].isNull && ["authorized", "running"].contains(admission["state"].text) {
                    Button("Launch \(key.roleTitle) runtime check") {
                        context.sendProbe(["kind": "runtime_probe_launch", "admission_id": admission["id"], "role": probe["role"]],
                                     "Launch runtime check", "Start one approved test for \(context.project["display_name"].text). This can use provider quota.\n\(detail)",
                                     profile: probe["profile"], expectedVersion: version, stillSelected: { selection == admission.id })
                    }
                } else if ["running", "awaiting_resume"].contains(status) && key != "final_verifier" &&
                            probe["session_status"] == "exited" && probe["has_native_session"].flag &&
                            session?["resume_count"] == 0 && ["running", "awaiting_publication"].contains(admission["state"].text) {
                    Button("Resume \(key.roleTitle) runtime check") {
                        context.sendProbe(["kind": "runtime_probe_resume", "admission_id": admission["id"], "role": probe["role"]],
                                     "Resume runtime check", "Resume this session to collect the report. This can use provider quota.\n\(detail)\nSession \(probe["session_id"].text)",
                                     profile: probe["profile"], expectedVersion: version, stillSelected: { selection == admission.id })
                    }
                }
            }
        }
    }
}
