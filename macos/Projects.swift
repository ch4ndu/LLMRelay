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
        let matches = self["selected_profiles"].items.filter { $0["role"].text == role && $0["selection_state"] == "selected" }
        return matches.count == 1 ? matches[0] : .null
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
    let taskID, sessionID: String
    let ambiguous: Bool

    init(_ model: DesktopModel) {
        self.model = model
        state = model.state
        identity = model.identity
        taskID = model.taskID
        sessionID = model.sessionID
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
    var tasks: [J] { state["tasks"].items.filter { $0["project_id"].text == project.id } }
    var execution: J {
        let rows = state["workflow_execution"].items.filter { $0["project_id"].text == project.id }
        return rows.count == 1 ? rows[0] : .null
    }
    var selectedDraft: J {
        let ticket = model.task
        return ticket["lifecycle"] == "backlog" && ticket["project_id"] == project["id"] ? ticket : .null
    }
    var projectLabel: String {
        "\(project["display_name"].text)\n\(project["repository_path"].text)"
    }
    var detectedKind: String {
        let kind = trip["detected"]["kind"].text
        return kind.isEmpty ? trip["detected_installation"].text : kind
    }
    var inspected: Bool {
        !detectedKind.isEmpty && detectedKind != "unknown" && trip["detected"]["observation_hash"].isDigest
    }
    var mutationIssue: String? {
        if model.readOnly || identity == nil || state.isNull { return "Reconnect to the service and refresh." }
        if model.busy || model.confirmation != nil { return "Finish the current request first." }
        if model.pending != nil { return "Check request status before making another change." }
        if !model.storageAvailable { return "Check local storage and refresh before making changes." }
        return nil
    }

    func verifySelection() -> Bool {
        guard model.page == .projects, model.identity == identity, model.target == target,
              model.projectID == project.id, model.state == state, model.taskID == taskID,
              model.sessionID == sessionID, !model.readOnly, !state.isNull,
              state["incarnation"].text == identity?.incarnation else {
            model.showError(DesktopError.stale.localizedDescription)
            return false
        }
        return true
    }

    func ready() -> Bool {
        guard verifySelection() else { return false }
        if let issue = mutationIssue { model.showError(issue); return false }
        return model.flushForms()
    }

    func send(_ request: J, _ title: String, _ detail: String, operation: Bool = false,
              form: DesktopForm? = nil, validate: ((J) -> Bool)? = nil,
              success: ((J) -> Void)? = nil) {
        let adding = request["kind"] == "register_project"
        guard ready(), adding || !project.isNull else { return }
        var body = request
        let id = J.string(UUID().uuidString)
        if body["kind"] == "workflow" {
            body["command"]["operation_id"] = id
        } else {
            body["operation_id"] = id
        }
        let source = adding ? "" : "\n\n" + projectLabel
        let path = operation ? "/api/operation" : "/api/command"
        if let form {
            model.submitForm(form, path: path, body: body, confirm: title, detail: detail + source,
                             validate: validate, onSuccess: success)
        } else {
            model.submit(path, body: body, confirm: title, detail: detail + source,
                         validate: validate, onSuccess: success)
        }
    }

    func sendProbe(_ request: J, _ title: String, _ detail: String, profile: J, expectedVersion: String = "",
                   stillSelected: @escaping () -> Bool = { true },
                   validate: ((J) -> Bool)? = nil) {
        guard ready(), !ambiguous else { return }
        preflightTripProbe(profile, model: model, expectedVersion: expectedVersion) {
            guard stillSelected() else { return }
            send(request, title, detail, operation: true, validate: { reply in
                reply["result"]["launch"]["provider"] == profile["provider"] && validate?(reply) != false
            })
        }
    }

    func configure(_ request: J, _ title: String, _ detail: String, form: DesktopForm? = nil,
                   success: ((J) -> Void)? = nil) {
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
        send(body, title, detail, form: form, validate: { reply in
            let result = reply["result"]
            return result["entity_kind"] == "project" && result["entity_id"] == project["id"] &&
                result["state"] == expected && result.advances(project["version"])
        }, success: success)
    }

    func setupAction(_ request: J, _ title: String, _ detail: String, form: DesktopForm? = nil,
                     validate: ((J) -> Bool)? = nil, success: ((J) -> Void)? = nil) {
        guard !ambiguous, request["setup_operation_id"].isNull || request["setup_operation_id"] == setupID,
              request["project_id"].isNull || request["project_id"] == project["id"] else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        var body = request
        body["kind"] = "trip"
        send(body, title, detail, form: form, validate: validate, success: success)
    }

    func sessionLink(_ session: J) -> some View {
        Button("Open session output") {
            guard verifySelection() else { return }
            if let row = state["active_sessions"].items.first(where: { $0.id == session.id }),
               !["attempt_id", "role", "generation", "provider"].allSatisfy({ row[$0] == session[$0] }) {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            model.navigate(.sessions)
            guard model.page == .sessions else { return }
            model.taskID = ""
            model.sessionID = session.id
        }
        .disabled(session.id.isEmpty)
        .accessibilityLabel("Open \(session["role"].text.roleTitle) session \(session.id) in Sessions")
    }
}

private struct ProjectFolder {
    let input: String
    var path: String?
    var inspection: ProjectInspection?
    var problem: String?

    func matches(_ project: J) -> Bool {
        if let path, project["repository_path"].text == path { return true }
        guard let identity = inspection?.identity, !identity.isEmpty else { return false }
        return project["repository_identity"].text == identity
    }

    static func check(_ input: String) -> Self {
        guard input.hasPrefix("/"), !input.contains("\0") else {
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
        let marker = url.appendingPathComponent(".git")
        guard files.fileExists(atPath: marker.path, isDirectory: &directory) else {
            return Self(input: input, problem: "Choose the top-level project folder that contains .git.")
        }
        let head = marker.appendingPathComponent("HEAD")
        guard files.isReadableFile(atPath: directory.boolValue ? head.path : marker.path) else {
            return Self(input: input, problem: "Git information is missing or unreadable. Check the folder and its permissions.")
        }
        return Self(input: input, path: url.path)
    }
}

@MainActor
struct ProjectsView: View {
    @ObservedObject var model: DesktopModel
    @State private var request: UUID?
    @State private var registrationEdits = UUID()
    @State private var showSheet = false
    @State private var review: ProjectContext?
    @State private var name = ""
    @State private var path = ""
    @State private var folder: ProjectFolder?
    @State private var inspectionAttempt = 0
    @State private var automaticName = ""
    @State private var search = ""
    @State private var addedID = ""
    @State private var justAdded = ""
    @State private var originalProject = ""
    @State private var originalTarget: J = .null

    init(model: DesktopModel) {
        self.model = model
    }

    var body: some View {
        let context = ProjectContext(model)
        VStack(alignment: .leading, spacing: 10) {
            if model.state.isNull {
                Text("Connect to the service to load projects.")
                Button("Retry") { model.refresh() }
            } else if let request {
                if !addedID.isEmpty {
                    Text("Project added. Loading \(name.trimmed)…").font(.headline)
                    Text(verbatim: folder?.path ?? path).textSelection(.enabled)
                    Button("Refresh projects") { model.refresh() }.disabled(model.refreshing)
                    Button("Close") { model.finishAddingProject(request, created: true) }
                } else if !showSheet {
                    Text(model.busy ? "Adding \(name.trimmed)…" : "Review \(name.trimmed)").font(.headline)
                    Text(verbatim: folder?.path ?? path).textSelection(.enabled)
                    if model.pending != nil {
                        Text("Check request status and the project list before trying again.")
                    } else if !model.busy && model.confirmation == nil {
                        Button("Continue adding project…") { showSheet = true }.desktopAction(.primary)
                    }
                    Button("Cancel") { cancel(request) }.disabled(model.busy)
                }
            } else if context.project.isNull {
                ScrollView { projectList(context) }
            } else {
                ProjectDetails(context: context, justAdded: $justAdded)
                    .id([model.state["incarnation"].text, context.project.id, model.target["kind"].text, model.taskID])
            }
        }
        .textFieldStyle(.roundedBorder)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading).padding(16)
        .onAppear { present(model.addProjectRequest) }
        .onChange(of: model.addProjectRequest) { present($0) }
        .onChange(of: model.state["projects"]) { _ in selectAddedProject() }
        .onChange(of: model.refreshing) { if !$0 { selectAddedProject() } }
        .onChange(of: addedID) { _ in selectAddedProject() }
        .onChange(of: model.projectID) { value in
            if value != justAdded { justAdded = "" }
            selectionChanged()
        }
        .onChange(of: model.target) { _ in selectionChanged() }
        .sheet(isPresented: $showSheet, onDismiss: reviewRegistration) {
            if let request {
                registration(ProjectContext(model), request: request)
                    .frame(minWidth: 460, idealWidth: 540, maxWidth: 680)
                    .padding(20).interactiveDismissDisabled()
            }
        }
        .onChange(of: request != nil && addedID.isEmpty && (!path.isEmpty || !name.isEmpty)) {
            model.trackEdits(registrationEdits, name: "new project", dirty: $0)
        }
        .onDisappear { clearRegistrationEdits() }
    }

    private func clearRegistrationEdits() {
        model.trackEdits(registrationEdits, name: "new project", dirty: false)
    }

    private func present(_ id: UUID?) {
        guard request != id else { return }
        request = id
        originalProject = model.projectID
        originalTarget = model.target
        review = nil
        name = ""
        path = ""
        folder = nil
        automaticName = ""
        addedID = ""
        showSheet = id != nil
    }

    private func selectionChanged() {
        guard let request, model.projectID != originalProject || model.target != originalTarget else { return }
        // A newer explicit selection owns navigation, even if registration just completed.
        model.finishAddingProject(request, created: true)
    }

    private func cancel(_ request: UUID) {
        guard model.addProjectRequest == request, model.canDiscardEdits() else { return }
        clearRegistrationEdits()
        showSheet = false
        model.finishAddingProject(request, created: false)
    }

    private func selectAddedProject() {
        guard let request, request == model.addProjectRequest, !addedID.isEmpty, !model.busy, !model.readOnly,
              model.projectID == originalProject, model.target == originalTarget,
              let row = model.state["projects"].items.first(where: { $0.id == addedID }) else { return }
        guard row["repository_path"].text == folder?.path, row["display_name"].text == name.trimmed,
              row["repository_identity"].text == folder?.inspection?.identity,
              row["base_revision"].text == folder?.inspection?.commit else {
            model.showError("The saved project no longer matches the name, folder or commit you reviewed. Close this view and check Project settings.")
            return
        }
        clearRegistrationEdits()
        justAdded = row.id
        model.finishAddingProject(request, created: true)
        model.openOverview(.projects, revision: model.state["revision"].text, project: row.id)
    }

    private func registration(_ context: ProjectContext, request: UUID) -> some View {
        let input = path
        let checked = folder?.input == input ? folder : nil
        let duplicate = context.state["projects"].items.first { checked?.matches($0) == true }
        let reviewable = checked?.inspection != nil && checked?.problem == nil && !name.trimmed.isEmpty
        return VStack(alignment: .leading, spacing: 12) {
            Text("Add project").font(.title2.bold()).accessibilityAddTraits(.isHeader)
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
                        guard response == .OK, let folder = panel.url, request == model.addProjectRequest else { return }
                        path = folder.path
                    }
                }
            }
            .task(id: [input, String(inspectionAttempt), model.identity?.incarnation ?? ""]) {
                folder = nil
                guard !input.isEmpty else { return }
                try? await Task.sleep(nanoseconds: 250_000_000)
                guard !Task.isCancelled else { return }
                var result = await Task.detached { ProjectFolder.check(input) }.value
                guard !Task.isCancelled, path == input, request == model.addProjectRequest else { return }
                if let canonical = result.path {
                    do {
                        let inspection = try await ProjectInspection.inspect(path: canonical, model: model)
                        result.inspection = inspection
                        result.problem = inspection.problem
                    } catch DesktopError.unsupported {
                        result.problem = "Update the LLMRelay service before adding this project. It needs to check your Git folder first."
                    } catch {
                        result.problem = error.localizedDescription
                    }
                }
                guard !Task.isCancelled, path == input, request == model.addProjectRequest else { return }
                folder = result
                if let canonical = result.path, name.trimmed.isEmpty || name == automaticName {
                    automaticName = (canonical as NSString).lastPathComponent
                    name = automaticName
                }
            }
            if let canonical = checked?.path {
                Text(verbatim: canonical).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            } else if checked == nil && !input.isEmpty {
                Text("Checking folder…")
            }
            if let duplicate {
                Text("Already added as \(duplicate["display_name"].text). Choose another folder or open this project.")
                if duplicate["repository_path"].text != checked?.path {
                    Text("These folders share one Git repository.").foregroundColor(.secondary)
                    Text(verbatim: duplicate["repository_path"].text).textSelection(.enabled)
                }
            } else {
                if let problem = checked?.problem {
                    Text(verbatim: problem).foregroundColor(.orange)
                    Button("Check folder again") { inspectionAttempt += 1 }
                } else if let inspection = checked?.inspection {
                    Text(verbatim: inspection.summary).font(.headline)
                    Text("Separate copies start from committed files. Local edits stay in this folder.")
                }
                TextField("Project name", text: $name)
                Text("Automatic start stays off. Adding a project won’t start an agent or edit files.")
                if checked?.path != nil && name.trimmed.isEmpty { Text("Enter a project name.") }
            }
            if let issue = context.mutationIssue { Text(issue).foregroundColor(.secondary) }
            Divider()
            HStack {
                Button("Cancel") { cancel(request) }.keyboardShortcut(.cancelAction)
                Spacer()
                if let duplicate {
                    Button("Open project") {
                        guard request == model.addProjectRequest, context.verifySelection(),
                              checked?.matches(duplicate) == true else { return }
                        showSheet = false
                        clearRegistrationEdits()
                        path = ""
                        name = ""
                        model.finishAddingProject(request, created: true)
                        model.openOverview(.projects, revision: context.state["revision"].text, project: duplicate.id)
                    }.desktopAction(.primary)
                } else {
                    Button("Review project…") {
                        guard request == model.addProjectRequest, reviewable,
                              context.ready() else { return }
                        review = context
                        showSheet = false
                    }.desktopAction(.primary).disabled(!reviewable || context.mutationIssue != nil)
                }
            }
        }.textFieldStyle(.roundedBorder)
    }

    // The shell owns the confirmation sheet. Present it only after the folder sheet closes.
    private func reviewRegistration() {
        guard let context = review else { return }
        review = nil
        guard let request, request == model.addProjectRequest, let folder, folder.input == path, folder.problem == nil,
              let inspection = folder.inspection, let canonical = folder.path, !name.trimmed.isEmpty, context.ready(),
              !context.state["projects"].items.contains(where: folder.matches)
        else { return }
        let label = name.trimmed
        context.send(["kind": "register_project", "display_name": .string(label), "path": .string(canonical),
                      "expected_commit": .string(inspection.commit), "expected_identity": .string(inspection.identity)],
                     "Add project", "\(label)\n\(canonical)\n\(inspection.summary)\n\nRegister this commit. Separate copies start from committed files. Local edits stay in this folder. Automatic start stays off. No agent starts or project files change.",
                     validate: { reply in
            let result = reply["result"]
            return result["entity_kind"] == "project" && result["state"] == "created" && result["version"] == 1 &&
                !result["entity_id"].text.isEmpty && !context.state["projects"].items.contains { $0["id"] == result["entity_id"] }
        }) { reply in
            guard model.addProjectRequest == request else { return }
            addedID = reply["result"]["entity_id"].text
        }
    }

    @ViewBuilder private func projectList(_ context: ProjectContext) -> some View {
        let projects = context.state["projects"].items
        let rows = projects.filter {
            search.isEmpty || $0["display_name"].text.localizedCaseInsensitiveContains(search) ||
                $0["repository_path"].text.localizedCaseInsensitiveContains(search)
        }
        if projects.isEmpty {
            Text("No projects yet. Choose Add project in the sidebar to begin.")
        } else {
            TextField("Find a project by name or folder", text: $search)
            if rows.isEmpty { Text("No matching projects.") }
            ForEach(rows, id: \.id) { row in
                Button {
                    guard context.verifySelection() else { return }
                    model.openOverview(.projects, revision: context.state["revision"].text, project: row.id)
                } label: {
                    VStack(alignment: .leading) {
                        Text(verbatim: row["display_name"].text).font(.headline)
                        Text(verbatim: row["repository_path"].text)
                        Text("TRIP · \(row["trip"]["readiness"].text.words) · \(row["queue_paused"].flag ? "Automatic start off" : "Automatic start on")")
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
    @Binding var justAdded: String
    @State private var panel = "Setup"
    private var project: J { context.project }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text(verbatim: project["display_name"].text).font(.title2.bold()).accessibilityAddTraits(.isHeader)
                Spacer()
                Text(project["queue_paused"].flag ? "Automatic start off" : "Automatic start on")
                Menu("More") {
                    Picker("Project section", selection: context.model.guardedSelection($panel)) {
                        ForEach(["Setup", "Repository & defaults", "Checks & legacy suites", "Worktrees"], id: \.self) { label in
                            Text(label).tag(label)
                        }
                    }
                    Button("Refresh project") { context.model.refresh() }
                    Button("Diagnostics") { context.model.navigate(.diagnostics) }
                }.fixedSize()
            }
            Text(verbatim: project["repository_path"].text).textSelection(.enabled)
            if let issue = context.mutationIssue { Text(issue).foregroundColor(.secondary) }
            Divider()
            if panel == "Setup" {
                ProjectGuide(context: context, justAdded: $justAdded)
                    .onDisappear { justAdded = "" }
            } else {
                HStack {
                    Button("Back to Setup") { context.model.guardedSelection($panel).wrappedValue = "Setup" }
                        .desktopAction(.navigation)
                    Text(panel).font(.headline)
                }
                ScrollView {
                    switch panel {
                    case "Repository & defaults":
                        RepositorySettings(context: context)
                    case "Checks & legacy suites":
                        ProjectSuites(context: context)
                    default:
                        ProjectWorktrees(context: context)
                    }
                }
            }
        }
    }
}

@MainActor
private struct ProjectDrafts: View {
    let context: ProjectContext
    let kind: DesktopFormKind
    let resume: (DesktopForm, J) -> Void

    var body: some View {
        let model = context.model
        let forms = model.forms(kind)
        if !forms.isEmpty {
            DisclosureGroup("Local drafts · \(forms.count)") {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(forms) { form in
                        let fields = form.fields
                        let title = fields["family"] == "trip" ? "TRIP" : fields["family"].text.words
                        let label = fields["name"].text.isEmpty ? title : fields["name"].text
                        HStack {
                            Text(verbatim: label.isEmpty ? "Untitled check suite" : label).font(.headline)
                            if !fields["manager"].isNull {
                                Text(verbatim: "Manager · " + fields["manager"].profileLabel).foregroundColor(.secondary)
                            }
                            Spacer()
                            Button("Resume") {
                                guard context.verifySelection(),
                                      let current = model.forms(kind).first(where: { $0.id == form.id && $0.scope == form.scope }),
                                      let values = model.resumeForm(current) else { return }
                                resume(current, values)
                            }.disabled(model.formStatus(form) != .saved || !model.formsAvailable)
                            Button("Discard…", role: .destructive) { _ = model.discardForm(form) }
                                .desktopAction(.destructive).disabled(model.pending?.formID == form.id)
                        }
                        DesktopFormNotice(model: model, form: form)
                        DisclosureGroup("Saved text") {
                            Text(verbatim: draftText(fields)).textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                }.padding(6)
            }
        }
    }

    private func draftText(_ fields: J) -> String {
        fields.fields.keys.sorted().map { key in
            let value = fields[key]
            switch value {
            case .object where key == "manager": return "Manager · " + value.profileLabel
            case .object:
                return value.fields.keys.sorted().map { name in
                    let text = key == "profiles" ? value[name].profileLabel : value[name].text
                    return "\(key.words) · \(name)\n\(text)"
                }.joined(separator: "\n")
            case .array: return key.words + "\n" + value.lines
            case .bool(let enabled): return enabled ? "Enabled" : "Disabled"
            default: return "\(key.words) · \(value.text)"
            }
        }.joined(separator: "\n")
    }
}

@MainActor
private struct RepositorySettings: View {
    let context: ProjectContext
    @State private var original: J
    @State private var path: String
    @State private var reminders: Bool

    init(context: ProjectContext) {
        self.context = context
        _original = State(initialValue: context.project)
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
        let changed = original["version"] != project["version"]
        VStack(alignment: .leading, spacing: 10) {
            if changed {
                Text("Project settings changed. Review your edits before reloading.")
                Button("Reload settings") {
                    guard context.model.canDiscardEdits() else { return }
                    original = project
                    path = project["repository_path"].text
                    reminders = project["settings"]["role_report_reminders"].flag
                }
            }
            DisclosureGroup("Registered commit and repository details") {
                Text("Registered commit \(project["base_revision"].text)\nPhysical repository \(project["repository_identity"].text)")
                    .textSelection(.enabled)
            }
            TextField("Absolute repository folder", text: $path)
            Text(active ? "Wait for active runs to finish before relinking." :
                "Relink the same project after moving it or committing changes. New tickets start from its current commit.")
            Button("Validate and relink") {
                context.configure(["kind": "relink_project", "path": .string(path.trimmed)],
                                  "Validate and relink", "Use the current commit in \(path.trimmed) for new tickets.") { _ in
                    original["repository_path"] = .string(path)
                }
            }.disabled(changed || active || !path.trimmed.hasPrefix("/") || context.mutationIssue != nil)
            Divider()
            if !context.execution.isNull {
                WorkflowDefault(context: context, execution: context.execution)
            } else {
                Text("The default workflow is unavailable. Refresh project settings.")
            }
            Button("Configure Single agent in Providers") { context.model.openProviders(.writers) }
            Toggle("Remind agents to submit reports", isOn: $reminders)
            Text("Reminders can spend provider quota. Each eligible generation has two reservations across all resumes. Final verification is excluded. Turning reminders off cannot recall sent prompts or reset the allowance.")
            Button("Save report reminders") {
                var settings = project["settings"]
                settings["role_report_reminders"] = .bool(reminders)
                context.configure(["kind": "update_project_settings", "settings": settings], "Save report reminders",
                                  reminders ? "Allow up to two reminder reservations per eligible agent generation. Each can use quota." : "Stop future report reminders.") { _ in
                    original["settings"]["role_report_reminders"] = .bool(reminders)
                }
            }.disabled(changed || !validSettings || reminders == project["settings"]["role_report_reminders"].flag || context.mutationIssue != nil)
        }
        .protectEdits(context.model, name: "repository settings", when:
            path != original["repository_path"].text || reminders != original["settings"]["role_report_reminders"].flag)
    }
}

@MainActor
private struct WorkflowDefault: View {
    let context: ProjectContext
    let execution: J
    @State private var family = ""
    @State private var form: DesktopForm?

    var body: some View {
        let current = execution["default_family"].text
        let preset = execution["default_preset"].text
        let retired = current == "single_agent" && !["", "single_agent"].contains(preset)
        VStack(alignment: .leading, spacing: 8) {
            Text("Default workflow for new tickets").font(.headline)
            if retired {
                Text("The saved \(preset.words) preset is retired. Choose a supported workflow to replace it.")
            } else {
                Text("Current default · \(current == "trip" ? "TRIP" : current.words.capitalized)")
            }
            Picker("New default", selection: Binding(get: { family }, set: { value in
                guard !value.isEmpty, context.verifySelection(), context.model.formsAvailable,
                      let record = form ?? context.model.makeForm(.setup) else { return }
                form = record
                family = value
                context.model.saveForm(record, fields: ["family": .string(value)])
            })) {
                Text("Choose workflow").tag("").disabled(true)
                Text("TRIP").tag("trip")
                Text("Single agent · Build with one agent").tag("single_agent")
            }.disabled(!context.model.formsAvailable || form.map { !context.editable($0) } == true)
            if let form {
                DesktopFormNotice(model: context.model, form: form)
                Button("Discard draft…", role: .destructive) {
                    if context.model.discardForm(form) { self.form = nil; family = "" }
                }
            }
            Button("Save default workflow") {
                guard let form else { return }
                context.saveDefault(family, form: form) {
                    self.form = nil
                    family = ""
                }
            }.disabled(family.isEmpty || (!retired && current == family) || execution["default_version"].number == nil ||
                       context.mutationIssue != nil || form.map { !context.editable($0) } != false)
        }
    }
}

private extension ProjectContext {
    func editable(_ form: DesktopForm) -> Bool {
        switch model.formStatus(form) {
        case .unsaved, .saving, .saved, .failed: return !model.busy && model.confirmation == nil && !model.readOnly
        case .stale, .uncertain: return false
        }
    }

    func saveDefault(_ family: String, form: DesktopForm, success: @escaping () -> Void) {
        guard ["trip", "single_agent"].contains(family), execution["default_version"].number != nil,
              model.forms(.setup).first(where: { $0.id == form.id })?.fields == ["family": .string(family)] else { return }
        let command: J = ["kind": "set_project_workflow_default", "project_id": project["id"],
                          "expected_version": execution["default_version"], "family": .string(family)]
        send(["kind": "workflow", "command": command], "Save default workflow",
             "Use \(family == "trip" ? "TRIP" : "Single agent") for new tickets. Existing tickets, recipes and schedules keep their workflow.",
             operation: true, form: form, validate: { response in
            let receipt = response["result"]
            return receipt["entity_kind"] == "project_workflow_default" && receipt["entity_id"] == command["project_id"] &&
                receipt["state"] == command["family"] && receipt.advances(command["expected_version"])
        }) { _ in success() }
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
            Text("Choose a checkout and allow main folder access in Tickets. Only one writer can use the project at a time.")
            TextField("Filter tickets by title or ID", text: $filter)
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
                Button("Open ticket") {
                    guard context.verifySelection() else { return }
                    context.model.openOverview(.tickets, revision: context.state["revision"].text, project: context.project.id, task: task.id)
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
                }.disabled(context.mutationIssue != nil)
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
                     "\(task["title"].text) · \(task.id)\nAttempt \(record["attempt_id"].text)\nWorkspace \(record["detail"]["workspace_id"].text)\n\(record["detail"]["worktree_path"].text)\nBase \(record["detail"]["base_revision"].text)\n\(effect)",
                     success: { response in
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
        })
    }
}

@MainActor
private struct ProjectSuites: View {
    let context: ProjectContext
    @State private var editing: DesktopForm?
    @State private var original: J = .null
    @State private var draft = SuiteDraft(.null)
    private var suites: [J] { context.state["check_suites"].items.filter { $0["project_id"].text == context.project.id } }

    var body: some View {
        let revision = context.trip["active_config_revision_id"]
        let checks = context.state["trip_checks"].items.filter {
            !revision.text.isEmpty && $0["project_id"].text == context.project.id && $0["config_revision_id"] == revision
        }
        VStack(alignment: .leading, spacing: 10) {
            Text("Active TRIP checks").font(.headline)
            Text("Change these commands in Setup. The Manager selects the checks. Each run needs separate permission.")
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
            Button("Open Single agent checks in Providers") { context.model.openProviders(.writers) }
                .desktopAction(.navigation)
            if editing == nil {
                ProjectDrafts(context: context, kind: .checkSuite) { form, fields in
                    let matches = suites.filter { $0["name"] == fields["name"] }
                    guard matches.count <= 1 else {
                        context.model.showError("Several suites match this name. Refresh and check the project.")
                        return
                    }
                    // The local schema has no suite ID. A name match alone cannot authorize replacement.
                    original = .null
                    draft = SuiteDraft(fields)
                    editing = form
                }
            }
            if !context.model.formsAvailable { Text("Check local draft storage and refresh before editing.") }
            if suites.isEmpty { Text("No project check suites.") }
            ForEach(suites, id: \.id) { row in
                HStack {
                    Text("\(row["name"].text) · \(row["enabled"].checked ? "Enabled" : "Disabled") · \(row["timeout_seconds"].number ?? 0)s")
                    Spacer()
                    Button("Edit") { edit(row) }.disabled(!context.model.formsAvailable)
                        .accessibilityLabel("Edit \(row["name"].text)")
                    Button("Remove", role: .destructive) {
                        context.configure(["kind": "remove_check_suite", "name": row["name"]], "Remove check suite",
                                          "\(row["name"].text) · \(row.id)\n\(row["executable"].text)\n\(row["arguments"].lines)")
                    }.accessibilityLabel("Remove \(row["name"].text)").disabled(context.mutationIssue != nil)
                }.disabled(held || editing != nil)
                Text(verbatim: row["executable"].text).textSelection(.enabled)
            }
            Button("New check suite") { edit(.null) }.disabled(held || editing != nil || !context.model.formsAvailable)
            if let editing {
                if original.isNull, let match = suites.first(where: { $0["name"].text == draft.name }) {
                    Text("A suite already has this name. Choose a different name or review an update to that suite.")
                    Button("Edit existing \(draft.name)") { original = match }.disabled(!context.editable(editing))
                }
                SuiteForm(context: context, form: editing, row: original, names: suites.map { $0["name"].text },
                          held: held, draft: Binding(get: { draft }, set: { value in
                    guard context.editable(editing) else { return }
                    draft = value
                    context.model.saveForm(editing, fields: value.fields)
                })) {
                    self.editing = nil
                }.id(editing.id)
            }
            if held { Text("Wait for active work to finish before changing suites.").foregroundColor(.secondary) }
        }
    }

    private func edit(_ row: J) {
        guard context.verifySelection(), context.model.formsAvailable,
              let form = context.model.makeForm(.checkSuite) else { return }
        original = row
        draft = SuiteDraft(row)
        editing = form
        context.model.saveForm(form, fields: draft.fields)
    }
}

private struct SuiteDraft {
    var name, executable, position, timeout: String
    var arguments: [String]
    var enabled: Bool

    init(_ row: J) {
        name = row["name"].text
        executable = row["executable"].text
        arguments = row["arguments"].items.map(\.text)
        position = row["position"].isNull ? "0" : row["position"].number.map { String($0) } ?? row["position"].text
        timeout = row["timeout"].isNull ? String(row["timeout_seconds"].number ?? 900) : row["timeout"].text
        enabled = row["enabled"].checked
    }

    var fields: J {
        ["name": .string(name), "executable": .string(executable), "arguments": .array(arguments.map(J.string)),
         "position": .string(position), "timeout": .string(timeout), "enabled": .bool(enabled)]
    }
}

@MainActor
private struct SuiteForm: View {
    let context: ProjectContext
    let form: DesktopForm
    let row: J
    let names: [String]
    let held: Bool
    @Binding var draft: SuiteDraft
    let close: () -> Void

    private var issue: String? {
        if !context.editable(form) { return "Review the local draft before continuing." }
        if held { return "Wait for active work to finish before saving." }
        if draft.name.trimmed.isEmpty || (row.isNull && (names.contains(draft.name) || names.contains(draft.name.trimmed))) {
            return "Enter a unique suite name."
        }
        if !row.isNull && row["name"].text != draft.name { return "Reopen the matching suite." }
        if !draft.executable.hasPrefix("/") { return "Enter the absolute path to an executable." }
        if Int64(draft.position) == nil || !(1...3600).contains(Int(draft.timeout) ?? 0) {
            return "Use a whole number for position and a timeout of 1 to 3600 seconds."
        }
        if draft.arguments.count > 64 || draft.arguments.contains(where: { $0.utf8.count > 4096 }) {
            return "Use up to 64 arguments of 4096 bytes each."
        }
        return nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(row.isNull ? "New check suite" : "Update existing suite · \(row["name"].text)").font(.headline)
            Text("These fields are saved locally. Keep passwords and tokens out of commands.")
            DesktopFormNotice(model: context.model, form: form)
            fields.disabled(!context.editable(form))
            if let issue { Text(issue).foregroundColor(.secondary) }
            HStack {
                Button("Discard…", role: .destructive) { if context.model.discardForm(form) { close() } }
                    .desktopAction(.destructive).disabled(context.model.pending?.formID == form.id)
                Spacer()
                Button("Finish later") { if context.model.flushForms() { close() } }
                Button(row.isNull ? "Save check suite" : "Update check suite") { save() }
                    .desktopAction(.primary).disabled(issue != nil || context.mutationIssue != nil)
            }
        }
    }

    private var fields: some View {
        VStack(alignment: .leading, spacing: 8) {
            TextField("Suite name", text: $draft.name).disabled(!row.isNull)
            TextField("Absolute executable path", text: $draft.executable)
            ForEach(draft.arguments.indices, id: \.self) { index in
                HStack {
                    TextField("Argument \(index + 1)", text: Binding(
                        get: { draft.arguments.indices.contains(index) ? draft.arguments[index] : "" },
                        set: { if draft.arguments.indices.contains(index) { draft.arguments[index] = $0 } }
                    ))
                    Button("Remove argument") {
                        if draft.arguments.indices.contains(index) { draft.arguments.remove(at: index) }
                    }.accessibilityLabel("Remove argument \(index + 1)")
                }
            }
            Button("Add argument") { draft.arguments.append("") }.disabled(draft.arguments.count >= 64)
            HStack {
                Text("Position")
                TextField("Position", text: $draft.position)
                Text("Timeout in seconds")
                TextField("Timeout in seconds", text: $draft.timeout)
                Toggle("Enabled", isOn: $draft.enabled)
            }
        }
    }

    private func save() {
        guard let order = Int64(draft.position), let seconds = Int64(draft.timeout), issue == nil,
              context.model.forms(.checkSuite).first(where: { $0.id == form.id })?.fields == draft.fields else { return }
        let args = draft.arguments.enumerated().map { "Argument \($0.offset + 1) · \($0.element)" }.joined(separator: "\n")
        let effect = row.isNull ? "Add this suite." : "Replace the existing suite with these settings."
        context.configure(["kind": "upsert_check_suite", "name": .string(draft.name), "position": .int(order),
                           "executable": .string(draft.executable), "arguments": .array(draft.arguments.map(J.string)),
                           "timeout_seconds": .int(seconds), "enabled": .bool(draft.enabled)],
                          row.isNull ? "Save check suite" : "Update check suite",
                          "\(effect) No command will run.\n\(draft.name) · \(draft.enabled ? "Enabled" : "Disabled") · Position \(order) · \(seconds)s\n\(draft.executable)\n\(args)",
                          form: form) { _ in close() }
    }
}

private struct AgentChoice: Equatable {
    var provider, model, effort, adapter: String
    var tier: String
    private let originalProvider: String
    private var clearTier: Bool?
    private var useBuiltIn: Bool?

    init(_ profile: J = .null) {
        originalProvider = profile["provider"].text
        provider = originalProvider
        model = profile["model"].text
        effort = profile["effort"].text
        adapter = profile["adapter"].text
        tier = profile["service_tier"].text
    }

    var config: J { ["provider": .string(provider), "model": .string(model), "effort": .string(effort)] }

    // Corrections belong to the inherited profile, never to a provider request.
    var localFields: J {
        var fields = config
        if let clearTier, !clearTier || provider == originalProvider { fields["clearTier"] = .bool(clearTier) }
        if let useBuiltIn, !useBuiltIn || provider == originalProvider { fields["useBuiltIn"] = .bool(useBuiltIn) }
        return fields
    }

    mutating func clearServiceTier() {
        tier = ""
        clearTier = true
    }

    mutating func useBuiltInConnection() {
        adapter = "llmrelay_" + provider
        useBuiltIn = true
    }

    mutating func selectProvider(_ value: String, original: J) {
        provider = value
        if original["provider"].text == value && !original["adapter"].text.isEmpty &&
            !(useBuiltIn == true && value == originalProvider) {
            adapter = original["adapter"].text
        } else {
            adapter = value.isEmpty ? "" : "llmrelay_" + value
        }
    }

    func restoring(_ fields: J, role: String, draft: SetupDraft) -> AgentChoice? {
        var choice = self
        choice.model = fields["model"].text
        choice.effort = fields["effort"].text
        if fields["provider"].text != provider {
            guard fields["clearTier"] != true, fields["useBuiltIn"] != true else { return nil }
            choice.provider = fields["provider"].text
            choice.adapter = setupProviders.contains(choice.provider) ? "llmrelay_" + choice.provider : ""
            choice.tier = ""
        }
        if case .bool(let clear) = fields["clearTier"] {
            guard !clear || !choice.tier.isEmpty else { return nil }
            choice.clearTier = clear
            if clear { choice.tier = "" }
        }
        if case .bool(let use) = fields["useBuiltIn"] {
            if use {
                guard !adapter.isEmpty, draft.canUseBuiltIn(choice, role: role) else { return nil }
                choice.useBuiltInConnection()
            } else {
                choice.useBuiltIn = false
            }
        }
        return choice.localFields == fields ? choice : nil
    }

    static func == (lhs: AgentChoice, rhs: AgentChoice) -> Bool {
        lhs.provider == rhs.provider && lhs.model == rhs.model && lhs.effort == rhs.effort &&
            lhs.adapter == rhs.adapter && lhs.tier == rhs.tier
    }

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
        let selectedManager = setup.selection("manager")["profile"]
        let fallbackManager = origin["host_manager"].isNull ? project["settings"]["roles"]["manager"] : origin["host_manager"]
        manager = AgentChoice(selectedManager.isNull ? fallbackManager : selectedManager)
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
            let selected = setup.selection(role)["profile"]
            let previous = selected.isNull ? project["settings"]["roles"][role] : selected
            var choice = AgentChoice(origin.isNull ? previous : origin["profiles"][id])
            if choice.adapter.isEmpty && setupProviders.contains(choice.provider) {
                choice.adapter = "llmrelay_" + choice.provider
            }
            profiles[id] = choice
        }
    }

    var managerFields: J { ["family": "trip", "manager": manager.localFields] }

    var fields: J {
        var values = managerFields
        values["name"] = .string(name)
        values["guidance"] = .string(guidance)
        values["documentation"] = .string(documentation)
        values["coverage"] = .string(coverage)
        values["cmux"] = .string(cmux)
        values["commands"] = .object(commands.mapValues(J.string))
        values["profiles"] = .object(profiles.mapValues(\.localFields))
        values["profileIDs"] = .object(profileIDs.mapValues(J.string))
        return values
    }

    // Local drafts contain choices only. Rebuild adapters, access and session rules from this revision.
    mutating func restore(_ values: J, allowManagerChange: Bool) -> Bool {
        let ids = values["profileIDs"].fields.mapValues(\.text)
        guard values["family"] == "trip", Set(ids.keys) == Set(setupRoles.dropFirst()),
              !ids.values.contains(""), Set(ids.values) == Set(values["profiles"].fields.keys),
              Set(values["commands"].fields.keys) == Set(checkCategories),
              let restoredManager = manager.restoring(values["manager"], role: "manager", draft: self),
              allowManagerChange || restoredManager == manager else { return false }
        var restoredProfiles = [String: AgentChoice]()
        for (role, id) in ids {
            let saved = values["profiles"][id]
            guard let priorID = profileIDs[role], let original = profiles[priorID],
                  let choice = original.restoring(saved, role: role, draft: self) else { return false }
            // A split may inherit its own role's correction, but cannot replace another saved profile.
            if id != priorID && (saved["clearTier"] == true || saved["useBuiltIn"] == true) {
                guard profiles[id] == nil, source["profiles"][id].isNull else { return false }
            }
            if let prior = restoredProfiles[id], prior != choice { return false }
            restoredProfiles[id] = choice
        }
        profiles = restoredProfiles
        profileIDs = ids
        manager = restoredManager
        name = values["name"].text
        guidance = values["guidance"].text
        documentation = values["documentation"].text
        coverage = values["coverage"].text
        cmux = values["cmux"].text
        commands = values["commands"].fields.mapValues(\.text)
        return fields == values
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
            guard let target = profileIDs[role], profiles[target] == AgentChoice() else { continue }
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
            guard let choice = suggestions[role], let target = profileIDs[role], profiles[target] == AgentChoice() else { continue }
            let sourceID = observed["configuration"]["roles"][role]["profile"].text
            let id = shared[sourceID] ?? target
            shared[sourceID] = id
            profileIDs[role] = id
            profiles[id] = choice
        }
        let linked = Set(profileIDs.values)
        profiles = profiles.filter { linked.contains($0.key) }
    }

    mutating func fillEmptyRoles() {
        var choice = AgentChoice(manager.config)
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

    func canUseBuiltIn(_ choice: AgentChoice, role: String) -> Bool {
        let standard = "llmrelay_" + choice.provider
        return (!supports(choice.adapter, role: role) || adapters[choice.adapter]["provider"].text != choice.provider) &&
            supports(standard, role: role) && adapters[standard]["provider"].text == choice.provider
    }

    var guidancePaths: [String] {
        var seen = Set<String>()
        let paths = guidance.components(separatedBy: "\n").map(\.trimmed).filter {
            !$0.isEmpty && $0 != "AGENTS.md" && seen.insert($0).inserted
        }
        return guidanceFile["exists"].flag ? ["AGENTS.md"] + paths : paths
    }

    var policyIssue: String? {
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
        return nil
    }

    var teamIssue: String? {
        if !manager.config.completeProfile { return "Choose a provider, model and effort for the Manager." }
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

    var issue: String? { teamIssue ?? policyIssue }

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
    @State private var checkedRevision: J = .null
    @State private var checking = false
    @State private var feedback = ""
    @State private var recommendation: J = .null
    @State private var previousSelections: [String: J] = [:]

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("\(role.roleTitle) · \(role == "implementer" ? "Can edit the isolated copy" : "Read only")").font(.headline)
            HStack {
                Picker("Provider", selection: Binding(get: { choice.provider }, set: { selectProvider($0) })) {
                    Text("Choose provider").tag("")
                    if !choice.provider.isEmpty && !setupProviders.contains(choice.provider) {
                        Text("\(choice.provider) · unsupported").tag(choice.provider)
                    }
                    ForEach(setupProviders, id: \.self) { provider in
                        let supported = draft?.supports("llmrelay_" + provider, role: role) ?? true
                        Text(provider == "agy" ? "Antigravity" : provider.capitalized).tag(provider).disabled(!supported)
                    }
                }.accessibilityLabel("\(role.roleTitle) provider")
                let efforts = ["low", "medium", "high", "xhigh", "max"] + (choice.provider == "codex" ? ["ultra"] : [])
                Picker("Effort", selection: $choice.effort) {
                    Text("Choose effort").tag("")
                    if !choice.effort.isEmpty && !efforts.contains(choice.effort) { Text(choice.effort).tag(choice.effort) }
                    ForEach(efforts, id: \.self) { effort in Text(effort).tag(effort) }
                }.frame(maxWidth: 215).accessibilityLabel("\(role.roleTitle) reasoning effort")
            }
            if !choice.provider.isEmpty {
                Text(verbatim: choice.model.isEmpty ? "Choose a model" : "Model · " + choice.model)
                    .textSelection(.enabled)
                DisclosureGroup("Advanced model settings") {
                    TextField("Exact \(role.roleTitle) model ID", text: $choice.model)
                    if choice.provider == "codex" { modelSuggestions }
                }
            }
            HStack {
                Button(checking ? "Checking…" : "Check local models") { inspect() }
                    .disabled(checking || !setupProviders.contains(choice.provider))
                Text("No model calls.").foregroundColor(.secondary)
                DesktopHelp("Local model check", "Checks this provider’s installed CLI and supported settings. Sign-in and paid verification are separate.")
            }
            if checkedProfile == choice.config && checkedRevision == context.state["revision"] {
                Text(verbatim: feedback)
                if recommendation.completeProfile && recommendation != choice.config {
                    Button("Use \(recommendation["model"].text) at \(recommendation["effort"].text) effort") {
                        choice.model = recommendation["model"].text
                        choice.effort = recommendation["effort"].text
                    }
                }
            } else if !choice.config.completeProfile {
                Text("Choose a provider and check local models. You can also enter a model in Advanced and choose an effort.")
            }
            if let draft, !choice.provider.isEmpty {
                if !draft.supports(choice.adapter, role: role) || draft.adapters[choice.adapter]["provider"].text != choice.provider {
                    Text("This setting can’t run \(role.roleTitle). Choose a supported provider.").foregroundColor(.orange)
                    if draft.canUseBuiltIn(choice, role: role) {
                        Button("Use the built-in \(choice.provider.capitalized) connection") { choice.useBuiltInConnection() }
                    }
                }
            }
            if !choice.tier.isEmpty {
                Button("Clear unsupported service tier \(choice.tier)") { choice.clearServiceTier() }
            }
        }
    }

    @ViewBuilder private var modelSuggestions: some View {
        HStack {
            Button(loading ? "Reading…" : "Refresh local suggestions") { loadModels() }.disabled(loading)
            if catalog["provider"].text == choice.provider && !catalog["models"].items.isEmpty {
                Menu("Choose model") {
                    ForEach(catalog["models"].items.map({ $0["slug"].text }), id: \.self) { slug in
                        Button(slug) { choice.model = slug }
                    }
                }.frame(maxWidth: 150)
            }
        }
        if catalog["provider"].text == choice.provider {
            if catalog["state"] == "unavailable" || catalog["models"].items.isEmpty {
                Text("Local suggestions unavailable. Enter the exact model ID.")
            } else if catalog["stale"].flag {
                Text("Local suggestions may be outdated. Confirm the exact model ID.")
            }
        }
    }

    private func selectProvider(_ value: String) {
        guard value != choice.provider else { return }
        if !choice.provider.isEmpty { previousSelections[choice.provider] = choice.config }
        var updated = choice
        if let draft {
            let id = draft.profileIDs[role] ?? ""
            updated.selectProvider(value, original: draft.source["profiles"][id])
        } else {
            updated.provider = value
        }
        let previous = previousSelections[value]
        updated.model = previous?["model"].text ?? recommendedAgentModel(value) ?? ""
        updated.effort = previous?["effort"].text ?? (updated.model.isEmpty ? "" : "high")
        choice = updated
        catalog = .null
        checkedProfile = .null
    }

    private func inspect() {
        let selection = choice.config
        guard context.verifySelection(), !checking, setupProviders.contains(choice.provider) else { return }
        let suggested = recommendedAgentModel(choice.provider).map { model -> J in
            ["provider": selection["provider"], "model": .string(model), "effort": "high"]
        } ?? .null
        guard selection.completeProfile || suggested.completeProfile else {
            context.model.showError("Enter the exact model and effort to check this provider.")
            return
        }
        checking = true
        checkedProfile = .null
        recommendation = .null
        Task { @MainActor in
            defer { checking = false }
            do {
                let result = try await RuntimeInspection.inspect([selection, suggested], model: context.model)
                guard selection == choice.config, context.verifySelection() else { return }
                let local = RuntimeInspection(preview: result, bindings: [], revision: context.state["revision"])
                let version = local.installation(selection)["executable_version"].text
                if suggested.completeProfile && local.issue(suggested) == nil { recommendation = suggested }
                let tested = selection.completeProfile ? selection : suggested
                feedback = local.issue(tested) ?? "Compatible with \(version). Check sign-in in Providers before starting."
            } catch is CancellationError {
                return
            } catch {
                feedback = "Couldn’t check this CLI. " + error.localizedDescription
            }
            checkedProfile = selection
            checkedRevision = context.state["revision"]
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
    return rows.joined(separator: "\n\n")
}

private enum ProposalPage: String, CaseIterable {
    case roles = "Roles", policy = "Instructions", checks = "Checks", review = "Review"
}

@MainActor
private struct SetupProposalForm: View {
    let context: ProjectContext
    @Binding var draft: SetupDraft
    let correction: Bool
    let page: ProposalPage
    @State private var selectedRole = "explorer"
    @State private var checkingRoles = false
    @State private var checkedProfiles: [J] = []
    @State private var checkedRevision: J = .null
    @State private var compatibility = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            switch page {
            case .roles:
                if !context.setup["proposal"].isNull && draft.source.isNull {
                    Text("This older proposal used project files. Review the saved settings and keep the roles and commands you need.")
                }
                if correction { SetupProfileFields(context: context, role: "manager", choice: $draft.manager) }
                roles
                teamCheck
                if let issue = draft.teamIssue { Text(issue).foregroundColor(.orange) }
            case .policy:
                suggestions
                guidance
                policy
                if let issue = draft.policyIssue { Text(issue).foregroundColor(.orange) }
            case .checks:
                checks
            case .review:
                review
            }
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
        }
    }

    private var checks: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Enter one command per line. Keep existing commands in place to keep their settings. Append new commands for a ticket held at Checks. Leave out passwords and tokens.")
            ForEach(checkCategories, id: \.self) { key in
                SetupText(label: "\(key.capitalized) commands", text: Binding(
                    get: { draft.commands[key] ?? "" }, set: { draft.commands[key] = $0 }
                ))
            }
            if checkCategories.allSatisfy({ (draft.commands[$0] ?? "").trimmed.isEmpty }) {
                Text("No checks proposed. Tickets that require verification may be blocked.").foregroundColor(.orange)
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
                Text("Couldn’t read AGENTS.md. Check access and refresh.").foregroundColor(.orange)
                DisclosureGroup("Details") { Text(verbatim: draft.guidanceFile["error"].text).textSelection(.enabled) }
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
            Text("Only the Implementer can edit the isolated copy. The Final Verifier starts fresh. Other roles resume to report.")
            ForEach(setupRoles, id: \.self) { role in
                let choice = role == "manager" ? draft.manager : draft.profiles[draft.profileIDs[role] ?? ""] ?? AgentChoice()
                HStack {
                    Text(role.roleTitle)
                    Text(choice.config.completeProfile ? choice.config.profileLabel : "Choose a provider, model and effort")
                        .foregroundColor(choice.config.completeProfile ? .secondary : .orange)
                    if !context.setup.receipt(role).isNull &&
                        choice == AgentChoice(context.setup.selection(role)["profile"]) {
                        Text("Checked").foregroundColor(.secondary)
                    }
                    if role != "manager" {
                        Button("Edit") { selectedRole = role }.accessibilityLabel("Edit \(role.roleTitle)")
                    }
                }
            }
            importChoices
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
                    Text("LLMRelay recognizes this built-in OpenAI CLI as Codex. Only empty roles change. Imported roles that share a profile stay linked. Check these models against your installed CLI.")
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
                    checkedRevision = context.state["revision"]
                }
            }.disabled(checkingRoles || !profiles.allSatisfy(\.completeProfile))
            if checkedProfiles == profiles && checkedRevision == context.state["revision"] { Text(verbatim: compatibility) }
        }
    }

    private var review: some View {
        let value = draft.proposal
        let removed = Set(draft.source["verification_contracts"].fields.keys).subtracting(value["verification_contracts"].fields.keys)
        let summary = proposalSummary(value)
        return VStack(alignment: .leading, spacing: 8) {
            Text("Review proposal").font(.title3.bold())
            Text("Saving records these settings in LLMRelay. It won’t run checks, activate the team or change project files.")
            Text(verbatim: summary).textSelection(.enabled)
            if !removed.isEmpty {
                Text("Changing these commands removes their previous contracts. New command lines use exact shell execution.\n\(removed.sorted().joined(separator: ", "))").foregroundColor(.orange)
            }
            if let issue = draft.issue { Text(issue).foregroundColor(.secondary) }
        }
    }
}

private enum SetupStage: Int, CaseIterable {
    case folder, workflow, manager, team, verification, finish

    var title: String {
        switch self {
        case .folder: return "Folder"
        case .workflow: return "Workflow"
        case .manager: return "Manager"
        case .team: return "Team"
        case .verification: return "Verification"
        case .finish: return "Finish"
        }
    }
}

private enum SetupEdit {
    case workflow, manager, proposal
}

@MainActor
private struct ProjectGuide: View {
    let context: ProjectContext
    @Binding var justAdded: String
    @State private var stage: SetupStage
    @State private var family: String
    @State private var useForFutureTickets = false
    @State private var selectedWriter = ""
    @State private var draft: SetupDraft
    @State private var form: DesktopForm?
    @State private var edit: SetupEdit?
    @State private var page = ProposalPage.roles
    @State private var selectedRole = ""
    @State private var changingManager = false
    @State private var visible = false
    @State private var waitingForRevision: J = .null
    @State private var cancellation: J = .null
    @State private var runtime = RuntimeSelection()

    private var model: DesktopModel { context.model }
    private var single: Bool { family == "single_agent" }
    private var familyName: String { single ? "Single agent" : "TRIP" }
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
        if context.ambiguous || !context.managesWorkflow || needsWorkspace || !setup["recoveries"].items.isEmpty { return false }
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
    private var starting: Bool { ["", "aborted", "superseded"].contains(state) }
    private var canChangeManager: Bool {
        state == "discovery" && !needsWorkspace && setup["recoveries"].items.isEmpty &&
            ["change", "launch"].contains(control["next_action"]["action"].text) && control["quiescent"].flag
    }
    private var canCancel: Bool {
        !context.ambiguous && model.canCancelPreparation(setup) && context.mutationIssue == nil && !model.refreshing &&
            !needsWorkspace && setup["recoveries"].items.isEmpty && !hasDiscoverySession
    }
    private var hasDiscoverySession: Bool {
        setup["sessions"].items.contains { $0["attempt_id"] == setup["discovery_attempt_id"] } ||
            context.state["active_sessions"].items.contains { $0["attempt_id"] == setup["discovery_attempt_id"] }
    }
    private var waiting: Bool { !waitingForRevision.isNull && waitingForRevision == context.state["revision"] }

    init(context: ProjectContext, justAdded: Binding<String>) {
        self.context = context
        _justAdded = justAdded
        let fromTicket = context.selectedDraft["workflow"]["family"]
        let preferred = fromTicket.isNull ? context.execution["default_family"] : fromTicket
        let team = !context.target.isNull || (!context.setup.isNull && fromTicket.isNull) || preferred != "single_agent"
        _family = State(initialValue: team ? "trip" : "single_agent")
        let resume = !context.target.isNull || (!context.setup.isNull && team)
        _stage = State(initialValue: resume ? Self.nextStage(context) : .workflow)
        _draft = State(initialValue: SetupDraft(project: context.project, setup: context.setup))
    }

    private static func nextStage(_ context: ProjectContext) -> SetupStage {
        let setup = context.setup
        switch setup["state"].text {
        case "discovery":
            return setup["manager_control"]["hold"].isNull && !setup.receipt("manager").isNull ? .team : .manager
        case "workspace_recovery_required": return setup["probe_attempt_id"].isNull ? .manager : .verification
        case "draft", "probing", "preflight_complete", "activated", "applying", "recovery_required",
             "finalized", "install_authorized": return .verification
        default: return .manager
        }
    }

    private var serviceStep: J {
        [context.setupID, setup["state"], setup["proposal_hash"], setup["discovery_attempt_id"],
         setup.receipt("manager")["id"], context.trip["active_config_revision_id"], context.trip["readiness"],
         context.trip["detected"]["observation_hash"], context.project["version"], context.execution["default_version"]]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            progress
            if let form, edit != .workflow || ![DesktopFormStatus.saved, .saving].contains(model.formStatus(form)) {
                HStack {
                    DesktopFormNotice(model: model, form: form)
                    Spacer()
                    Button("Close draft") { closeDraft() }
                    Button("Discard…", role: .destructive) {
                        if model.discardForm(form) { resetEditor() }
                    }.desktopAction(.destructive).disabled(model.pending?.formID == form.id)
                }
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if waiting {
                        Text("Change recorded. Refresh to see the latest setup.")
                        Button("Refresh") { model.refresh() }
                    } else if cancellationMismatch {
                        Text("Preparation ended, but the saved result differs from this project. Refresh and check Diagnostics before continuing.")
                        Button("Diagnostics") { model.navigate(.diagnostics) }
                    } else {
                        if form == nil {
                            ProjectDrafts(context: context, kind: .setup, resume: resume)
                        }
                        cancellationNotice
                        content
                    }
                }.frame(maxWidth: .infinity, alignment: .leading).padding(.vertical, 4)
            }.id([stage.title, page.rawValue, edit == .proposal ? "edit" : "view"])
            Divider()
            footer
        }
        .onAppear { visible = true }
        .onDisappear { visible = false }
        .onChange(of: stage) { _ in justAdded = "" }
        .onChange(of: serviceStep) { _ in
            guard form == nil || form.map({ model.formStatus($0) == .stale }) == true else { return }
            resetEditor()
            selectedRole = ""
            if !single && stage != .folder && stage != .workflow { stage = Self.nextStage(context) }
            if single && stage == .finish && !writerActive { stage = .verification }
        }
        .onChange(of: context.state["revision"]) { revision in
            if waitingForRevision != revision { waitingForRevision = .null }
        }
        .onChange(of: context.setupID) { _ in runtime = RuntimeSelection() }
    }

    private var progress: some View {
        HStack(alignment: .top, spacing: 6) {
            ForEach(SetupStage.allCases, id: \.self) { step in
                let skipped = single && (step == .manager || step == .team)
                let current = step == stage
                let completed = step.rawValue < stage.rawValue && !skipped && (step != .verification || verified)
                let status = skipped ? "Not needed" : current ? "Current" : completed ? summary(step) : "Pending"
                VStack(alignment: .leading, spacing: 3) {
                    Text(step.title).font(.callout.bold())
                    Text(verbatim: status).font(.caption)
                        .foregroundColor(current ? .primary : .secondary)
                        .lineLimit(2).truncationMode(.middle)
                    Capsule().fill(current || completed ? Color.accentColor : Color.secondary.opacity(0.25))
                        .frame(height: current ? 4 : 2)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityElement(children: .ignore)
                .accessibilityLabel("\(step.title), \(current || skipped || !completed ? status : "Completed, " + status)")
            }
        }
    }

    private func summary(_ step: SetupStage) -> String {
        switch step {
        case .folder: return "Added"
        case .workflow: return familyName
        case .manager: return manager["provider"].text.isEmpty ? "Reviewed" : manager["provider"].text.capitalized
        case .team: return setup["proposal"].isNull ? "Needs review" : "Proposal saved"
        case .verification: return verified ? (single ? "Writer active" : "Team checked") : "Check again"
        case .finish: return "Done"
        }
    }

    @ViewBuilder private var content: some View {
        if stage == .folder {
            Text("Registered folder").font(.title3.bold())
            Text(verbatim: context.projectLabel).textSelection(.enabled)
            Text("To move this project, use More → Repository & defaults. To register a different folder, choose Add project in the sidebar.")
        } else if stage == .workflow {
            workflow
        } else if stage == .finish {
            finish
        } else if single {
            singleAgent
        } else if context.ambiguous {
            Text("This setup no longer matches the project. Refresh and review Diagnostics.")
            Button("Open Diagnostics") { model.navigate(.diagnostics) }
        } else {
            teamContent
        }
    }

    private var workflow: some View {
        VStack(alignment: .leading, spacing: 10) {
            if justAdded == context.project.id {
                Label("Project added. No agent started or files changed.", systemImage: "checkmark.circle.fill")
                Text("Registered commit · \(context.project["base_revision"].text.prefix(12))")
                    .font(.callout).foregroundColor(.secondary)
            }
            Text("How do you want to work?").font(.title3.bold())
            Group {
                Text("Single agent").font(.headline)
                Text("One writer can edit a separate copy. You review the result. Testing and running the writer use account quota.")
                Text("TRIP · Team with separate reviews").font(.headline)
                Text("Six roles plan, edit and review. The Manager reads project files. Only the Implementer edits the copy. You approve the plan and file changes separately. Setup and later runs can each use several paid requests.")
            }
            Text("Working in the main folder needs separate permission. Choosing a workflow starts nothing.")
            Picker("Workflow", selection: Binding(get: { family }, set: { chooseFamily($0) })) {
                Text("Single agent").tag("single_agent")
                Text("TRIP").tag("trip")
            }.pickerStyle(.segmented).frame(maxWidth: 460)
            defaultChoice
            if !model.formsAvailable { Text("Check local draft storage and refresh to save your choices.") }
            if !single { coexistence }
            if !setup.isNull && state != "activated" && !starting {
                Text("A team setup is saved. Choosing Single agent leaves that setup in place.")
            }
            Text("Continue sets up \(familyName) for your first ticket. Your progress stays on this Mac. A draft won’t start work.")
        }
    }

    private var canChangeDefault: Bool {
        let current = context.execution["default_family"].text
        let preset = context.execution["default_preset"].text
        return context.execution["default_version"].number != nil && !current.isEmpty &&
            (current != family || (current == "single_agent" && !["", "single_agent"].contains(preset)))
    }

    @ViewBuilder private var defaultChoice: some View {
        let current = context.execution["default_family"].text
        let preset = context.execution["default_preset"].text
        let retired = current == "single_agent" && !["", "single_agent"].contains(preset)
        if context.execution["default_version"].number == nil || current.isEmpty {
            Text("The default workflow is unavailable. Refresh project settings.")
        } else {
            Text("New ticket in the sidebar uses \(current == "trip" ? "TRIP" : "Single agent") by default.")
            if retired { Text("The saved preset is retired. Save a supported default.") }
            if canChangeDefault && stage == .finish {
                Button("Make \(familyName) the default…") { saveDefault(advance: false) }
                    .disabled(context.mutationIssue != nil || !model.formsAvailable || (edit != nil && edit != .workflow))
            }
        }
    }

    @ViewBuilder private var coexistence: some View {
        if context.managesWorkflow {
            let version = context.trip["detected"]["manifest_version"].text
            let bundled = context.trip["bundled_version"].text
            Text("LLMRelay uses built-in TRIP \(bundled). Project files, standalone workflows and CLI preferences stay unchanged.")
            if context.inspected {
                if context.detectedKind == "absent" {
                    Label("No standalone TRIP installation needed. You can choose project instructions separately.",
                          systemImage: "checkmark.circle.fill")
                } else {
                    Text(version.isEmpty ? "This folder also has standalone workflow files." : "Standalone TRIP \(version) found in this folder.")
                    let reusable = draft.codexSuggestions
                    if !reusable.isEmpty {
                        Text("Reusable Codex settings in Team · " + setupRoles.filter { reusable[$0] != nil }
                            .map(\.roleTitle).joined(separator: ", "))
                    }
                }
            }
        } else {
            Text("Update LLMRelay and restart the service to keep team setup separate from project files.")
        }
    }

    private var writerProfiles: [String] {
        context.execution["profiles"].items.compactMap { profile in
            let writer = profile["current_revision"]
            guard writer["purpose"] == "workspace_writer", writer["authority"] == "workspace_write",
                  writer["session_contract"] == "retained", !writer.id.isEmpty else { return nil }
            return writer.id
        }
    }

    private var activeWriters: [J] {
        guard let config = context.execution["configurations"].items.first, !config.id.isEmpty else { return [] }
        let profiles = Set(writerProfiles)
        let active = Set(context.execution["admissions"].items.compactMap { admission -> String? in
            guard admission["state"] == "activated", admission["execution_config_revision_id"].text == config.id else { return nil }
            return admission["profile_revision_id"].text
        })
        return context.execution["profiles"].items.filter {
            let id = $0["current_revision"].id
            return active.contains(id) && profiles.contains(id)
        }
    }

    private var writerActive: Bool { !activeWriters.isEmpty }
    private var writerID: String {
        let writers = activeWriters.map { $0["current_revision"].id }
        if writers.count == 1 { return writers[0] }
        return writers.contains(selectedWriter) ? selectedWriter : ""
    }

    private var singleAgent: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Verify a writer").font(.title3.bold())
            Label("Project instructions and checks", systemImage: context.execution["configurations"].items.isEmpty ? "circle" : "checkmark.circle.fill")
            Label("Writer profile", systemImage: writerProfiles.isEmpty ? "circle" : "checkmark.circle.fill")
            Label("Writer tested and activated", systemImage: writerActive ? "checkmark.circle.fill" : "circle")
            Text("Set up a writer in Providers. Sign in through the provider’s CLI. A test can use quota. The service checks eligibility again before work starts.")
            Text("After activation, choose New Single agent ticket in Providers. The team setup stays in place.")
            if writerActive {
                Button("Review writer profiles") { model.openProviders(.writers) }.desktopAction(.navigation)
            }
        }
    }

    private var finish: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("\(familyName) · \(context.project["display_name"].text)").font(.title3.bold())
            if !verified {
                Text("Verification has changed. Go back and check this project again.")
            } else {
                Text(single ? "A writer is active for this project." : "The team passed the local and published checks for this project.")
                if single && context.selectedDraft.isNull {
                    Picker("Writer for this ticket", selection: Binding(get: { writerID }, set: { selectedWriter = $0 })) {
                        if activeWriters.count > 1 { Text("Choose a writer").tag("") }
                        ForEach(activeWriters, id: \.id) { writer in
                            Text(verbatim: writer["display_name"].text).tag(writer["current_revision"].id)
                        }
                    }
                }
            }
            defaultChoice
            Text(context.project["queue_paused"].flag ? "Automatic start is off. Drafts stay unqueued." :
                "Automatic start is on. Eligible queued tickets can start and spend quota. Drafts stay unqueued.")
            if context.selectedDraft.isNull {
                Text("Start a \(familyName) draft here. Review the settings before you queue it.")
                if let reason = model.newTicketBlock { Text(verbatim: reason) }
            }
        }
    }

    private var verified: Bool {
        single ? writerActive : state == "activated" && context.trip["readiness"] == "ready" &&
            runtime.verifiedRevision == context.state["revision"] && !runtime.verifiedRevision.isNull
    }
}

extension ProjectGuide {
    @ViewBuilder private var teamContent: some View {
        if !recoveringFiles { coexistence }
        if !setup["recoveries"].items.isEmpty {
            ForEach(setup["recoveries"].items.indices, id: \.self) { index in
                let record = setup["recoveries"].items[index]
                SetupRecovery(context: context, setup: setup, record: record)
                    .id([record["record_id"].text, record["session_id"].text, String(record["task_version"].number ?? -1)])
            }
        }
        if recoveringFiles {
            InstallationReview(context: context)
        } else if context.managesWorkflow {
            if stage == .manager {
                managerStep
            } else if stage == .team {
                teamStep
            } else if legacyProposal && state != "activated" && !needsWorkspace {
                Text("This older proposal would change project files. Go back to Team to save a new proposal in LLMRelay.")
            } else {
                verificationStep
            }
            if !model.formsAvailable { Text("Check local draft storage and refresh before editing.") }
        }
        details
    }

    @ViewBuilder private var managerStep: some View {
        if needsWorkspace && setup["probe_attempt_id"].isNull {
            Text("The Manager’s workspace needs recovery. Retry with \(manager.profileLabel). No agent will start.")
        } else if starting {
            Text("Choose the Manager").font(.title3.bold())
            if !context.inspected {
                Text("Check this folder for a standalone workflow. This records the local version without calling a model or changing project files.")
            } else {
                Text("Sign in through your provider’s CLI. Prepare a separate copy now. You decide when to let the Manager read project files and use quota.")
                SetupProfileFields(context: context, role: "manager", choice: managerBinding)
                    .disabled(!model.formsAvailable || !canWriteEditor)
                Button("Check project files again…") { inspectProject() }.disabled(form != nil || context.mutationIssue != nil)
            }
        } else if state == "discovery" && !canEdit {
            discovery
        } else {
            Text("Manager · \(manager.profileLabel)").font(.headline)
            Text(setup["proposal"].isNull ? "The Manager has reported. Continue to choose the team." :
                 "The saved team uses this Manager. Review the team before changing settings.")
        }
        Button("Check sign-in in Providers") { model.openProviders(.overview) }.desktopAction(.navigation)
    }

    @ViewBuilder private var teamStep: some View {
        if edit == .proposal {
            Text("Team · \(page.rawValue)").font(.title3.bold())
            Text("Changes save locally. Review all settings before sending the proposal.")
            SetupProposalForm(context: context, draft: draftBinding, correction: correction, page: page)
                .disabled(!canWriteEditor || !canEdit)
            if !canEdit { Text("Setup changed. Close the draft to review current progress.") }
        } else {
            Text("Review the team").font(.title3.bold())
            if setup["proposal"].isNull {
                Text("The Manager has reported. Choose the other five roles, review the instructions and check each command.")
            } else {
                Text(verbatim: proposalSummary(setup["proposal"])).textSelection(.enabled)
                if canEdit && !legacyProposal {
                    Button("Edit team and checks") { startProposal() }.disabled(!model.formsAvailable)
                }
            }
            if !canEdit { Text("Wait for setup sessions to stop and resolve any open recovery steps before editing.") }
        }
    }

    private var missing: [String] { setupRoles.filter { setup.receipt($0).isNull } }
    private var permits: Int64? { setup["probe_status"]["issued_permits"].number }
    private var activationReady: Bool {
        missing.isEmpty && (permits == 0 || (state == "preflight_complete" && setup["probe_attempt_id"].isNull))
    }
    private var probeRole: String { selectedRole.isEmpty ? (missing.first ?? "manager") : selectedRole }
    private var checkingAgain: Bool { (permits ?? 0) > Int64(missing.count) }
    private var probeProfiles: String {
        setupRoles.map { "\($0.roleTitle) · \(setup.selection($0)["profile"].profileLabel)" }.joined(separator: "\n")
    }
    private var canAuthorize: Bool {
        setup["proposal_hash"].isDigest && setup["recoveries"].items.isEmpty && setupRoles.allSatisfy { role in
            let selection = setup.selection(role)
            let proposal = setup["proposal"]
            let proposed = role == "manager" ? proposal["host_manager"] : proposal["profiles"][proposal["roles"][role]["profile"].text]
            return selection["profile"].completeProfile && selection["profile"] == proposed &&
                selection["profile_hash"].isDigest && selection["current_adapter_hash"].isDigest
        }
    }
    private var probeEffect: String {
        "Allow tests for these six roles in a separate workspace. Only the Implementer can edit that copy. Matching results may be reused. You start each session separately. Starts and resumes can use quota and make several paid requests. Activation is separate."
    }

    @ViewBuilder private var verificationStep: some View {
        if needsWorkspace || state == "draft" {
            Text(needsWorkspace ? "Recover the team’s workspace" : "Verify team settings").font(.title3.bold())
            Text(verbatim: probeProfiles)
            Text("\(missing.count) of 6 roles lack matching results. The service checks which results it can reuse.")
            Text(probeEffect)
            if !canAuthorize { Text("Profiles or checks need attention. Refresh and review the saved team.") }
        } else if ["probing", "preflight_complete"].contains(state) {
            if activationReady {
                InstallationReview(context: context)
            } else if !setup["probe_attempt_id"].text.isEmpty {
                Text("Setup checks · \(6 - missing.count) of 6 passed").font(.title3.bold())
                Text("Resume each role once for its report, except the Final Verifier. Starts and resumes can use quota.")
                if checkingAgain { Text("Some roles need a new check. Only roles with a pending check can start.") }
                Picker("Role to check", selection: Binding(get: { probeRole }, set: { selectedRole = $0 })) {
                    ForEach(setupRoles, id: \.self) { role in
                        Text("\(role.roleTitle) · \(setup.receipt(role).isNull ? "Needs a check" : "Result recorded")").tag(role)
                    }
                }
                SetupInvocation(context: context, role: probeRole, discovery: false, recheck: checkingAgain).id(probeRole)
            } else {
                Text("Some results are missing. Go back to Team to review the proposal.")
            }
        } else if state == "activated" {
            if context.trip["readiness"] != "ready" {
                Text("Your saved team needs review. Check the project files again or review the team.")
                Button("Check project files again…") { inspectProject() }.disabled(context.mutationIssue != nil)
            }
        } else {
            Text("This setup needs review. Refresh and check Diagnostics before continuing.")
        }
        if canEdit && correction {
            Button("Review and change team") { startProposal() }.disabled(!model.formsAvailable)
        }
        if context.trip["readiness"] == "ready" && !setup.isNull {
            if state == "activated" {
                ProjectRuntime(context: context, runtime: $runtime)
            } else {
                DisclosureGroup("Check the previously activated team") {
                    ProjectRuntime(context: context, runtime: $runtime)
                }
            }
        }
    }

    private var discovery: some View {
        let action = control["next_action"]["action"].text
        return VStack(alignment: .leading, spacing: 10) {
            if model.pending != nil || model.busy || (model.refreshing && !hasDiscoverySession) {
                Text("Checking the Manager’s status. Wait for the latest result.")
            } else if canCancel && action == "launch" && control["hold"].isNull {
                Text("Paused · The Manager hasn’t started").font(.title3.bold())
                Text("Start and resume let the Manager read selected project files. Both can use account quota and make several paid requests.")
            } else if !hasDiscoverySession {
                Text("Preparation needs review. Refresh to check whether the Manager can start.")
                if setup["can_cancel_preparation"].isNull {
                    Text("This service hasn’t confirmed that cancellation is safe. Check Diagnostics before starting again.")
                }
            } else {
                Text("Manager session").font(.title3.bold())
            }
            SetupInvocation(context: context, role: "manager", discovery: true)
            if action == "stop" || action == "retry_stop" {
                let title = action == "retry_stop" ? "Retry stopping Manager" : "Stop Manager"
                Button(title, role: .destructive) {
                    context.setupAction(["action": "stop_setup_manager", "setup_operation_id": context.setupID,
                                         "expected_project_version": context.project["version"]],
                                        title, "Request a stop for \(manager.profileLabel). Wait for confirmed exit before replacing the Manager. This keeps setup open.")
                }.desktopAction(.destructive).disabled(context.mutationIssue != nil)
            }
            if canChangeManager {
                if changingManager {
                    SetupProfileFields(context: context, role: "manager", choice: managerBinding)
                        .disabled(!model.formsAvailable || !canWriteEditor)
                    Text("Replace the current preparation. You’ll review any launch separately.")
                    if !canReplace { Text("Choose a different provider, model or effort to replace the Manager.") }
                    Button("Keep current Manager") { closeDraft() }
                } else {
                    Button("Change Manager or prepare a restart") { changingManager = true }
                }
            }
            if canCancel && !changingManager {
                Button("Cancel preparation…", role: .destructive) { cancelPreparation() }.desktopAction(.destructive)
                Text("Cancel ends this preparation. Finish later keeps it available.").foregroundColor(.secondary)
            }
            DisclosureGroup("Manager details") {
                VStack(alignment: .leading) {
                    Text(verbatim: control["next_action"]["reason"].text)
                    ForEach(["current", "requested", "effective"], id: \.self) { key in
                        Text("\(key.capitalized) · \(control[key].isNull ? "Unavailable" : control[key].profileLabel)")
                    }
                }.textSelection(.enabled)
            }
        }
    }

    private var details: some View {
        VStack(alignment: .leading, spacing: 6) {
            if !context.trip["detected"]["configuration_error"].isNull {
                Text("Couldn’t read local TRIP settings safely. Choose team settings in LLMRelay.")
            }
            if !setup["error"].text.isEmpty {
                Text("Setup needs attention. Review recovery steps or open Diagnostics.")
            }
            DisclosureGroup("Setup details") {
                VStack(alignment: .leading, spacing: 5) {
                    Text("Standalone TRIP · " + (context.detectedKind == "absent" ? "None needed" : context.detectedKind.words))
                    Text("Team · \(context.trip["readiness"].text.words)")
                    Text(verbatim: context.trip["reason"].text)
                    if !setup.isNull { Text("Setup \(context.setupID.text) · \(state.words)") }
                    if !setup["error"].text.isEmpty { Text(verbatim: setup["error"].text) }
                    if !setup["proposal"].isNull {
                        Text(verbatim: proposalSummary(setup["proposal"]))
                        Text("Proposal \(setup["proposal_hash"].text)")
                        Text("AGENTS.md · SHA-256 \(desktopDigest(setup["proposal"]["agents_file"]["approved_content"].text))")
                        Text(verbatim: setup["proposal"]["agents_file"]["approved_content"].text)
                        ForEach(setupRoles, id: \.self) { role in
                            let receipt = setup.receipt(role)
                            let selection = setup.selection(role)
                            Text("\(role.roleTitle) · \(receipt.isNull ? "No matching result" : "Checked \(receipt["created_at"].localTime)")")
                            Text("Profile \(selection["profile_hash"].text)\nAdapter \(selection["current_adapter_hash"].text)")
                            if !receipt["reused_from_receipt_id"].isNull { Text("Reused result \(receipt["reused_from_receipt_id"].text)") }
                        }
                    }
                }.textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
            }
            Button("Diagnostics") { model.navigate(.diagnostics) }.desktopAction(.navigation)
        }
    }
}

extension ProjectGuide {
    private var footer: some View {
        HStack {
            if stage != .folder {
                Button("Back") { back() }.desktopAction(.secondary)
            }
            Button("Finish later") {
                guard context.verifySelection(), model.flushForms() else { return }
                if model.returnPage != nil { model.goBack() }
                else { model.openOverview(.board, revision: context.state["revision"].text, project: context.project.id) }
            }.desktopAction(.secondary)
            DesktopHelp("Finish later", "Keep local drafts and the current service setup. Leaving this page does not stop sessions or cancel preparation.")
            Spacer()
            if cancellationMismatch {
                Button("Refresh") { model.refresh() }.desktopAction(.primary)
            } else if !waiting {
                primaryAction.desktopAction(.primary)
            }
        }
    }

    @ViewBuilder private var primaryAction: some View {
        if stage == .folder {
            Button("Continue") { stage = .workflow }
        } else if stage == .workflow {
            if canChangeDefault {
                Toggle("Use for future tickets", isOn: $useForFutureTickets)
                    .toggleStyle(.checkbox)
                    .disabled(context.mutationIssue != nil || !model.formsAvailable || (edit != nil && edit != .workflow))
                    .help("Also make \(familyName) the default for new tickets in this project. Existing tickets stay unchanged.")
            }
            Button(useForFutureTickets && canChangeDefault ? "Continue…" : "Continue") {
                guard context.verifySelection(), model.flushForms() else { return }
                if useForFutureTickets && canChangeDefault { saveDefault(advance: true); return }
                if edit == .workflow { resetEditor() }
                stage = single ? .verification : Self.nextStage(context)
            }
        } else if stage == .finish {
            if !context.selectedDraft.isNull {
                Button("Return to ticket") {
                    model.openOverview(.tickets, revision: context.state["revision"].text,
                                       project: context.project.id, task: context.selectedDraft.id)
                }
            } else if verified {
                Button("New \(familyName) ticket") {
                    guard context.verifySelection(), model.flushForms(), verified else { return }
                    let revision = context.state["revision"].text
                    if single, let config = context.execution["configurations"].items.first {
                        model.newWriterTicket(project: context.project.id, revision: revision,
                                              profile: writerID, configuration: config.id)
                    } else if !single {
                        model.newTeamTicket(project: context.project.id, revision: revision)
                    }
                }.disabled(model.newTicketBlock != nil || (single && writerID.isEmpty))
            } else {
                Button("Open project board") {
                    model.openOverview(.board, revision: context.state["revision"].text, project: context.project.id)
                }
            }
        } else if single {
            if writerActive { Button("Continue") { stage = .finish } }
            else { Button("Set up writer…") { model.openProviders(.writers) } }
        } else if context.ambiguous || (!context.managesWorkflow && !recoveringFiles) {
            Button("Refresh") { model.refresh() }
        } else if !recoveringFiles {
            switch stage {
            case .manager: managerAction
            case .team: teamAction
            case .verification: verificationAction
            default: EmptyView()
            }
        }
    }

    @ViewBuilder private var managerAction: some View {
        if needsWorkspace && setup["probe_attempt_id"].isNull {
            Button("Retry preparation…") { begin(manager, retry: true) }
                .disabled(!manager.completeProfile || setup["discovery_attempt_id"].text.isEmpty || context.mutationIssue != nil)
        } else if starting && !context.inspected {
            Button("Check project files…") { inspectProject() }.disabled(context.mutationIssue != nil)
        } else if starting {
            Button("Prepare workspace…") { begin(draft.manager.config, retry: false) }
                .disabled(!draft.manager.config.completeProfile || !canWriteEditor || !model.formsAvailable || context.mutationIssue != nil)
        } else if state == "discovery" && !canEdit {
            if changingManager && canChangeManager {
                Button(restart ? "Prepare restart…" : "Replace Manager…") { replaceManager() }
                    .disabled(!canReplace || !canWriteEditor || context.mutationIssue != nil)
            } else {
                SetupInvocation(context: context, role: "manager", discovery: true, controlsOnly: true)
                    .disabled(context.mutationIssue != nil || model.refreshing)
            }
        } else if Self.nextStage(context) != .manager {
            Button("Continue") { stage = .team }
        } else {
            Button("Refresh") { model.refresh() }
        }
    }

    @ViewBuilder private var teamAction: some View {
        if edit == .proposal {
            if page == .review {
                Button(correction ? "Save correction…" : "Save proposal…") { saveProposal() }
                    .disabled(draft.issue != nil || context.mutationIssue != nil || !canEdit || !canWriteEditor)
            } else {
                Button("Continue") {
                    guard model.flushForms() else { return }
                    switch page {
                    case .roles: page = .policy
                    case .policy: page = .checks
                    case .checks: page = .review
                    case .review: break
                    }
                }.disabled(!canEdit || !canWriteEditor || (page == .roles && draft.teamIssue != nil) ||
                           (page == .policy && draft.policyIssue != nil))
            }
        } else if setup["proposal"].isNull || (legacyProposal && state != "activated") {
            Button("Choose team") { startProposal() }.disabled(!canEdit || !model.formsAvailable)
        } else {
            Button("Continue") { stage = .verification }
        }
    }

    @ViewBuilder private var verificationAction: some View {
        if needsWorkspace || state == "draft" {
            Button(needsWorkspace ? "Retry team workspace…" : "Authorize team checks…") { authorizeProbes() }
                .disabled(!canAuthorize || context.mutationIssue != nil || legacyProposal)
        } else if !legacyProposal && ["probing", "preflight_complete"].contains(state) {
            if activationReady {
                InstallationReview(context: context, controlsOnly: true).disabled(context.mutationIssue != nil)
            } else if !setup["probe_attempt_id"].text.isEmpty {
                SetupInvocation(context: context, role: probeRole, discovery: false, recheck: checkingAgain, controlsOnly: true)
                    .id(probeRole).disabled(context.mutationIssue != nil)
            }
        } else if verified {
            Button("Continue") { stage = .finish }
        } else if state == "activated" && context.trip["readiness"] == "ready" {
            ProjectRuntime(context: context, runtime: $runtime, controlsOnly: true)
        } else {
            Button("Refresh") { model.refresh() }
        }
    }

    private func back() {
        guard context.verifySelection(), model.canDiscardEdits() else { return }
        if edit == .proposal && page != .roles {
            switch page {
            case .review: page = .checks
            case .checks: page = .policy
            default: page = .roles
            }
            return
        }
        if edit == .proposal || changingManager {
            resetEditor()
            return
        }
        if edit != nil { resetEditor() }
        switch stage {
        case .folder: break
        case .workflow: stage = .folder
        case .manager: stage = .workflow
        case .team: stage = .manager
        case .verification: stage = single ? .workflow : .team
        case .finish: stage = .verification
        }
    }
}

extension ProjectGuide {
    private var canWriteEditor: Bool { form.map { context.editable($0) } ?? true }

    private var managerBinding: Binding<AgentChoice> {
        Binding(get: { draft.manager }, set: { value in
            guard let record = editor(.manager) else { return }
            draft.manager = value
            model.saveForm(record, fields: draft.managerFields)
        })
    }

    private var draftBinding: Binding<SetupDraft> {
        Binding(get: { draft }, set: { value in
            guard let form, edit == .proposal, canWriteEditor else { return }
            draft = value
            model.saveForm(form, fields: value.fields)
        })
    }

    private func editor(_ kind: SetupEdit) -> DesktopForm? {
        guard context.verifySelection(), model.formsAvailable, canWriteEditor else { return nil }
        if let form { return edit == kind ? form : nil }
        guard let record = model.makeForm(.setup) else { return nil }
        edit = kind
        form = record
        return record
    }

    private func resetEditor() {
        form = nil
        edit = nil
        changingManager = false
        page = .roles
        draft = SetupDraft(project: context.project, setup: setup)
    }

    private func closeDraft() {
        guard model.flushForms() else { return }
        resetEditor()
    }

    private func chooseFamily(_ value: String) {
        guard value != family else { return }
        useForFutureTickets = false
        family = value
        if let record = editor(.workflow) { model.saveForm(record, fields: ["family": .string(value)]) }
    }

    private func saveDefault(advance: Bool) {
        guard context.ready(), let record = editor(.workflow) else { return }
        model.saveForm(record, fields: ["family": .string(family)])
        context.saveDefault(family, form: record) {
            recordedChange()
            useForFutureTickets = false
            if advance { stage = single ? .verification : Self.nextStage(context) }
        }
    }

    private func startProposal() {
        guard canEdit, let record = editor(.proposal) else { return }
        draft = SetupDraft(project: context.project, setup: setup)
        model.saveForm(record, fields: draft.fields)
        stage = .team
        page = .roles
    }

    private func resume(_ record: DesktopForm, _ values: J) {
        guard form == nil, !context.ambiguous, context.verifySelection() else { return }
        let choice = values["family"].text
        var restored = SetupDraft(project: context.project, setup: setup)
        if values.fields.count == 1 && ["trip", "single_agent"].contains(choice) {
            edit = .workflow
            stage = .workflow
        } else if values.fields.count == 2 && choice == "trip" && ((starting && context.inspected) || canChangeManager) {
            guard let manager = restored.manager.restoring(values["manager"], role: "manager", draft: restored) else {
                model.showError("Review the saved Manager settings first.")
                return
            }
            restored.manager = manager
            guard restored.managerFields == values else { model.showError("Review the saved Manager settings first."); return }
            edit = .manager
            changingManager = !starting
            stage = .manager
        } else if canEdit && restored.restore(values, allowManagerChange: correction) {
            edit = .proposal
            stage = .team
            page = .roles
        } else {
            model.showError("These settings can’t be applied to this setup. Review the saved text and current progress.")
            return
        }
        form = record
        draft = restored
        family = choice
    }
}

extension ProjectGuide {
    private func recordedChange() {
        waitingForRevision = context.state["revision"]
        resetEditor()
    }

    private func inspectProject() {
        guard form == nil, context.managesWorkflow, !recoveringFiles else { return }
        context.setupAction(["action": "inspect_project", "project_id": context.project["id"]],
                            "Check project files", "Check this folder and record any local TRIP version. No model calls or file changes.",
                            success: { _ in recordedChange() })
    }

    private func begin(_ profile: J, retry: Bool) {
        guard context.managesWorkflow, profile.completeProfile, context.ready() else { return }
        let request: J = ["action": "begin_setup", "project_id": context.project["id"],
                          "expected_project_version": context.project["version"], "host_manager": profile]
        let detail = "Reserve a separate workspace for \(profile.profileLabel). No model calls. You’ll decide when the Manager starts."
        if retry {
            guard needsWorkspace, setup["probe_attempt_id"].isNull, profile == manager else { return }
            context.setupAction(request, "Retry preparation", detail, success: { _ in recordedChange() })
        } else {
            guard starting, context.inspected, let record = editor(.manager) else { return }
            model.saveForm(record, fields: draft.managerFields)
            preflightTripProbe(profile, model: model) {
                guard visible, stage == .manager, form?.id == record.id, draft.manager.config == profile,
                      model.forms(.setup).first(where: { $0.id == record.id })?.fields == draft.managerFields else { return }
                context.setupAction(request, "Prepare workspace", detail, form: record, success: { _ in recordedChange() })
            }
        }
    }

    private var restart: Bool {
        manager == draft.manager.config && !control["hold"].isNull && control["next_action"]["action"] == "change"
    }
    private var canReplace: Bool {
        canChangeManager && draft.manager.config.completeProfile && (manager != draft.manager.config || restart)
    }

    private func replaceManager() {
        let profile = draft.manager.config
        guard canReplace, context.ready() else { return }
        preflightTripProbe(profile, model: model) {
            guard visible, stage == .manager, changingManager, canReplace, draft.manager.config == profile else { return }
            context.setupAction(["action": "change_setup_manager", "setup_operation_id": context.setupID,
                                 "expected_project_version": context.project["version"], "host_manager": profile],
                                restart ? "Prepare restart" : "Replace Manager",
                                "Replace \(manager.profileLabel) with \(profile.profileLabel). Prepare a new workspace without starting a session. Any local draft stays available for review.",
                                success: { _ in recordedChange() })
        }
    }

    private func saveProposal() {
        guard let form, edit == .proposal, canEdit, canWriteEditor, page == .review, draft.issue == nil,
              model.forms(.setup).first(where: { $0.id == form.id })?.fields == draft.fields else { return }
        let value = draft.proposal
        let action: J = correction ? "revise_setup_draft" : "save_setup_draft"
        let title = correction ? "Save corrected proposal" : "Save setup proposal"
        let effect = correction ? "Create a replacement proposal. The current active settings stay in place until activation." :
            "Save this proposal for separate approval."
        context.setupAction(["action": action, "setup_operation_id": context.setupID,
                             "expected_project_version": context.project["version"], "proposal": value],
                            title, "\(effect) No checks run or project files change.\n\n" + proposalSummary(value),
                            form: form, success: { _ in
            recordedChange()
            stage = .verification
        })
    }

    private func authorizeProbes() {
        guard !legacyProposal, canAuthorize, needsWorkspace || state == "draft" else { return }
        context.setupAction(["action": "authorize_setup_probes", "setup_operation_id": context.setupID,
                             "proposal_hash": setup["proposal_hash"]],
                            needsWorkspace ? "Retry team workspace" : "Authorize team checks",
                            "\(probeEffect)\n\n\(probeProfiles)", success: { _ in recordedChange() })
    }

    private func cancelPreparation() {
        guard canCancel, context.ready() else { return }
        let attempt = setup["discovery_attempt_id"]
        let request: J = ["action": "cancel_setup_preparation", "project_id": context.project["id"],
                          "expected_project_version": context.project["version"], "setup_operation_id": context.setupID,
                          "discovery_attempt_id": attempt]
        let effect = "End the unstarted preparation for \(manager.profileLabel). This can’t be undone. You can prepare again later. The checkout and any active configuration stay in place. Earlier settings may need review. No agent starts."
        context.setupAction(request, "Cancel preparation", effect, validate: { reply in
            let result = reply["result"], detail = result["detail"]
            return result["entity_kind"] == "trip_setup" && result["entity_id"] == context.setupID &&
                result["state"] == "aborted" && result.advances(context.project["version"]) &&
                detail["project_id"] == context.project["id"] && detail["setup_operation_id"] == context.setupID &&
                detail["discovery_attempt_id"] == attempt && !detail["readiness"].text.isEmpty
        }) { reply in
            cancellation = reply["result"]
            recordedChange()
        }
    }

    private var cancellationMismatch: Bool {
        guard !waiting, !cancellation.isNull, let expected = cancellation["version"].number else { return false }
        let detail = cancellation["detail"]
        let version = context.project["version"].number ?? -1
        return version < expected || (version == expected &&
            (detail["restored_setup_operation_id"] != context.trip["setup_operation_id"] ||
             detail["restored_setup_operation_id"] != context.setupID ||
             detail["readiness"] != context.trip["readiness"] || context.ambiguous))
    }

    @ViewBuilder private var cancellationNotice: some View {
        if !cancellation.isNull && cancellation["version"] == context.project["version"] {
            let detail = cancellation["detail"]
            if context.trip["readiness"] == "ready" && setup["state"] == "activated" {
                Text("Preparation cancelled. Your previously active team is selected. Check verification before starting tickets.")
            } else {
                Text("Preparation cancelled. The checkout was kept. Review the current settings before starting a new setup.")
                if !detail["reason"].text.isEmpty {
                    DisclosureGroup("Details") { Text(verbatim: detail["reason"].text).textSelection(.enabled) }
                }
            }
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
    var controlsOnly = false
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
            if !controlsOnly { summary }
            if let reason = hold {
                if !controlsOnly { Text(verbatim: reason) }
            } else {
                actions
            }
        }
        .onAppear { visible = true }
        .onDisappear { visible = false }
    }

    private var summary: some View {
        VStack(alignment: .leading, spacing: 6) {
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
            DisclosureGroup("Session details") {
                Text(verbatim: "Setup \(context.setupID.text)\nAttempt \(attempt.text)\nSession \(session.id)\nProfile \(selected["profile_hash"].text)")
                    .textSelection(.enabled)
            }
        }
    }

    private var hold: String? {
        if discovery && !setup["manager_control"]["hold"].isNull {
            return "Launch and resume are on hold until the Manager is replaced."
        }
        let receipt = setup.receipt(role)
        if !receipt.isNull && (!recheck || receipt["generation_id"] == live["role_generation_id"]) {
            return "Matching result recorded."
        }
        if !selected["compatibility"].allowsFreshCheck { return selected["compatibility"]["message"].text }
        if let other = conflictingRole(role, attempt: attempt, sessions: setup["sessions"].items) {
            return "Wait for \(other) to stop in this run."
        }
        if setup["recoveries"].items.contains(where: { $0["attempt_id"] == attempt }) {
            return "Resolve the recovery steps for this run first."
        }
        if discovery && setup["manager_control"]["next_action"]["action"].text != (session.isNull ? "launch" : "change") {
            return "Refresh after the Manager stops to see the next step."
        }
        if context.state["active_sessions"].items.contains(where: {
            $0["attempt_id"] == attempt && $0["role"].text == role &&
                !["exited", "launch_failed"].contains($0["status"].text)
        }) || (!session.isNull && !["launch_failed", "exited"].contains(session["status"].text)) {
            return "A session is pending or active. Open Sessions to check progress."
        }
        if attempt.text.isEmpty || !selected["profile"].completeProfile || !selected["profile_hash"].isDigest {
            return "This role has no complete setup profile. Refresh or review the saved team settings."
        }
        return nil
    }

    @ViewBuilder private var actions: some View {
        let fresh = setup["continuation_actions"].items.first {
            $0["binding"]["attempt_id"] == attempt && $0["binding"]["role"].text == role &&
                $0["binding"]["session_id"].text == session.id && $0["operation"] == "trip_setup_dispatch"
        }
        let compatible = selected["compatibility"].allowsCheckResume
        if let fresh {
            let binding = fresh["binding"]
            if !controlsOnly {
                Text(verbatim: fresh["reason"].text)
                Text(verbatim: fresh["accounting_note"].text)
            } else if fresh["kind"] == "fresh_accounted_retry" && fresh["enabled"].flag && !live.isNull &&
                !binding["rejection_event_id"].text.isEmpty && !binding["transcript_epoch"].text.isEmpty &&
                ["task_id", "role_generation_id", "transcript_epoch", "resume_count", "setup_permit_id", "config_revision"].allSatisfy({ binding[$0] == live[$0] }) {
                launch("Start fresh session…", rejection: binding)
            }
        } else if session.isNull {
            if controlsOnly { launch(discovery ? "Review and start…" : "Start \(role.roleTitle) check…") }
        } else if role != "final_verifier" && session["status"] == "exited" && session["has_native_session"].flag &&
                    session["resume_count"] == 0 && compatible {
            if live["transcript_epoch"].text.isEmpty || live["has_newer_generation"].checked ||
                live["launch"]["executable_version"].text.trimmed.isEmpty {
                if !controlsOnly { Text("The exact stopped session is unavailable. Refresh or review Diagnostics.") }
            } else if controlsOnly {
                Button("Resume \(role.roleTitle)…") {
                    context.sendProbe(["kind": "role_resume", "session_id": session["id"], "prompt": "",
                                  "expected_epoch": live["transcript_epoch"]], "Resume \(role.roleTitle) reporting turn",
                                 "Resume this session once to collect the report. This can use quota and make several paid requests.\n\(access)\n\(source)",
                                 profile: selected["profile"], expectedVersion: live["launch"]["executable_version"].text,
                                 stillSelected: { visible },
                                 validate: { response in
                        let result = response["result"]
                        return result["status"] == "running_resumed_unverified" && result["attempt_id"] == attempt &&
                            result["task_id"] == live["task_id"] && result["role_generation_id"] == live["role_generation_id"] &&
                            result["launch"]["role"] == session["role"] && result["launch"]["provider"] == session["provider"]
                    })
                }
            }
        } else if ["launch_failed", "exited"].contains(session["status"].text) {
            if !compatible && !controlsOnly { Text(verbatim: selected["compatibility"]["message"].text) }
            if controlsOnly { launch(discovery ? "Retry Manager…" : "Retry \(role.roleTitle)…") }
        }
    }

    private var source: String {
        "\(role.roleTitle) · \(selected["profile"].profileLabel)"
    }

    private var access: String {
        if discovery { return "The Manager can read selected project files and suggest settings." }
        return role == "implementer" ? "The Implementer can edit the separate test workspace." :
            "This role has read-only access to the separate test workspace."
    }

    private func launch(_ title: String, rejection: J = .null) -> some View {
        Button(title) {
            var body: J = ["kind": "trip_setup_dispatch", "attempt_id": attempt, "role": .string(role)]
            if !rejection.isNull { body["fresh_resume_rejection"] = rejection }
            let cost = "A new session can use account quota and make several paid requests."
            let resume = role == "final_verifier" ? "This role starts fresh." : "A later resume can also use quota."
            let confirm = discovery && session.isNull ? "Start Manager" : "Start \(role.roleTitle) session"
            context.sendProbe(body, confirm, "\(cost) \(resume)\n\(access)\n\(source)",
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
                Text("Session · \(record["session_status"].text.words)")
                DisclosureGroup("Details") {
                    Text("Attempt \(record["attempt_id"].text) · Session \(record["session_id"].text)").textSelection(.enabled)
                }
                if matches {
                    SetupText(label: "Describe what happened before checking for stopped processes", text: $evidence)
                    Text("Cancelling ends this check and keeps setup open. It won’t cancel preparation.")
                    if evidence.trimmed.isEmpty { Text("Enter what happened before continuing.") }
                    if evidence.utf8.count > 65536 { Text("Shorten this note to 65,536 bytes or fewer.") }
                    HStack {
                        Button("Check recovery and continue") { resolve(cancel: false) }
                        Button("Verify and cancel", role: .destructive) { resolve(cancel: true) }
                    }.disabled(evidence.trimmed.isEmpty || evidence.utf8.count > 65536 || context.mutationIssue != nil)
                } else {
                    Text("The exact recovery source is missing. Refresh and review Diagnostics.")
                }
            }.padding(6)
        }
        .protectEdits(context.model, name: "recovery note", when: !evidence.isEmpty)
    }

    private func resolve(cancel: Bool) {
        guard matches, !evidence.trimmed.isEmpty, evidence.utf8.count <= 65536 else { return }
        let effect = cancel ? "Check that processes stopped and cancel this validation run. Setup stays open." :
            "Check that the recorded processes stopped. Resuming requires another decision."
        context.send(["kind": "resolve_recovery", "task_id": record["task_id"], "attempt_id": record["attempt_id"],
                      "recovery_id": record["record_id"], "session_id": record["session_id"], "expected_version": record["task_version"],
                      "decision": cancel ? "cancel" : "confirm_quiescent", "evidence": .string(evidence)],
                     cancel ? "Verify and cancel" : "Check recovery and continue",
                     "\(effect)\nSetup \(setup["setup_operation_id"].text)\nTask \(record["task_id"].text) · Attempt \(record["attempt_id"].text)\nSession \(record["session_id"].text)\nRecord \(record["record_id"].text)\n\n\(evidence)",
                     success: { reply in
            let result = reply["result"]
            let states = cancel ? ["recovery_cancelled"] : ["recovery_quiescence_confirmed", "recovery_identity_confirmed_more_pending"]
            guard result["entity_kind"] == "attempt", result["entity_id"] == record["attempt_id"],
                  states.contains(result["state"].text), result.advances(record["task_version"]) else {
                context.model.showError("The recovery decision was not confirmed. Check this record before continuing.")
                return
            }
        })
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
    var controlsOnly = false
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
        if !controlsOnly { Text("Activate the team").font(.title3.bold()) }
        if !stopped || !setup["recoveries"].items.isEmpty {
            if !controlsOnly { Text("Wait for all setup sessions to finish and resolve any recovery steps above.") }
        } else if !context.managesWorkflow || !hash.isDigest || setupRoles.contains(where: { setup.receipt($0).isNull }) {
            if !controlsOnly { Text("Some setup details are missing. Refresh and check the saved proposal.") }
        } else if !controlsOnly {
            Text("All six roles passed their checks. Activate the saved team in LLMRelay, then verify it for tickets.")
        } else {
            Button("Activate team in LLMRelay") {
                context.setupAction(["action": "adopt_installation", "project_id": context.project["id"],
                                     "expected_project_version": context.project["version"], "configuration": setup["proposal"]],
                                    "Activate team in LLMRelay",
                                    "Use the reviewed settings for \(context.project["display_name"].text). No project files will change.\n\n" +
                                    proposalSummary(setup["proposal"]))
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

private struct RuntimeSelection {
    var group = ""
    var role = ""
    var socket = ""
    var probe = ""
    var inspection: RuntimeInspection?
    var verifiedRevision: J = .null
    var inspecting = false
    var error = ""
}

@MainActor
private struct ProjectRuntime: View {
    let context: ProjectContext
    @Binding var runtime: RuntimeSelection
    var controlsOnly = false
    @State private var visible = false

    private var selection: String { runtime.group }
    private var role: String { runtime.role }
    private var socket: String { runtime.socket }

    private var current: RuntimeInspection? {
        runtime.inspection?.revision == context.state["revision"] ? runtime.inspection : nil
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

    private var bound: Bool {
        !active.isNull && !configuration.id.isEmpty && configuration["id"] == context.trip["active_config_revision_id"] &&
            configuration["id"] == context.project["settings"]["trip_config_revision_id"]
    }

    private var anchored: Bool {
        context.setup["state"] == "activated" && runtime.verifiedRevision != context.state["revision"]
    }

    private var selectedAdmission: J? { admissions.first { $0.id == selection } }

    var body: some View {
        Group {
            if controlsOnly {
                if bound { nextAction }
            } else {
                review
            }
        }
        .onAppear {
            visible = true
            if !controlsOnly && selection.isEmpty { selectInitialGroup() }
        }
        .onDisappear { visible = false }
    }

    private var review: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Verify the team for tickets").font(.title3.bold())
            Text("Check installed CLIs first. If a role needs a test, prepare it, approve the sessions, run the checks and publish the results. Tests use empty workspaces. Working in your main folder needs separate approval.")
            if bound {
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
                if current != nil || !anchored || reviewingGroup { inspectButton }
                Text("Local checks use no model calls. Check again after a CLI update. Sign-in, folder trust and quota may still need attention.")
                    .font(.caption).foregroundColor(.secondary)
                if !runtime.error.isEmpty { Text(verbatim: runtime.error) }
                if current != nil {
                    DisclosureGroup("Installed versions and results") {
                        ForEach(setupRoles, id: \.self) { key in runtimeRole(key) }
                    }
                    prepareControls
                }
                if admissions.isEmpty {
                    Text("No project verification group has been prepared.")
                } else {
                    Picker("Verification group", selection: Binding(get: { selection }, set: { value in
                        runtime.group = value
                        runtime.probe = ""
                    })) {
                        Text("Prepare another group").tag("")
                        ForEach(admissions, id: \.id) { group in
                            Text("\(group["created_at"].localTime) · \(group["state"].text.words)").tag(group.id)
                        }
                    }
                    if let admission = selectedAdmission {
                        group(admission)
                    } else if !selection.isEmpty {
                        Text("The selected group is unavailable. Refresh or select a group explicitly.")
                    }
                }
            } else {
                Text("The active setup and project defaults cannot be matched. Refresh and check Diagnostics.")
            }
        }
    }

    private func selectInitialGroup() {
        let correction = active["continuation_actions"].items.first {
            $0["kind"] == "prepare_corrected_runtime" && $0["operation"] == "prepare_runtime_admission" && $0["enabled"].flag &&
                $0["binding"]["project_id"].text == context.project.id && $0["binding"].fields["task_id"] == J.null
        }
        runtime.group = correction?["binding"]["admission_id"].text ?? admissions.first?.id ?? ""
    }

    private var inspectButton: some View {
        Button(runtime.inspecting ? "Checking…" : "Check installed tools and results") { inspect() }
            .disabled(runtime.inspecting)
    }

    private var reviewingGroup: Bool {
        guard let admission = selectedAdmission else { return false }
        return ["pending_approval", "authorized", "running", "awaiting_publication"].contains(admission["state"].text)
    }

    @ViewBuilder private var nextAction: some View {
        if reviewingGroup, let admission = selectedAdmission {
            group(admission).disabled(context.mutationIssue != nil)
        } else if current == nil {
            inspectButton
        } else {
            prepareButton
        }
    }

    private func inspect() {
        guard context.verifySelection(), !runtime.inspecting else { return }
        runtime.inspection = nil
        runtime.verifiedRevision = .null
        runtime.error = ""
        runtime.inspecting = true
        Task {
            defer { runtime.inspecting = false }
            do {
                let preview = try await RuntimeInspection.inspect(setupRoles.map { defaults[$0] }, model: context.model)
                let reply = try await context.model.read("/api/diagnostics/runtime-bindings")
                guard case let .array(bindings) = reply["bindings"] else { throw DesktopError.invalid }
                guard visible, context.verifySelection() else { return }
                runtime.inspection = RuntimeInspection(preview: preview, bindings: bindings, revision: context.state["revision"])
                if setupRoles.allSatisfy({ prepareIssue($0) == nil && !verifiedCapability($0).isNull }) &&
                    active["recoveries"].items.isEmpty && active["setup_operation_id"] == context.setupID {
                    runtime.verifiedRevision = context.state["revision"]
                }
            } catch is CancellationError {
                return
            } catch {
                runtime.error = "Could not check CLI versions and proofs. " + error.localizedDescription
            }
        }
    }

    private func publications(_ key: String) -> [J] {
        admissions.flatMap { $0["probes"].items }.filter {
            $0["role"].text == key && $0["state"] == "published" && matchesActive($0)
        }
    }

    private func verifiedCapability(_ key: String) -> J {
        let selected = active.selection(key)
        let installed = current?.installation(defaults[key])["executable_version"].text ?? ""
        let capability = ProfileEvidence(project: context.project, setup: active, selection: selected)
            .currentCapability(current?.bindings ?? [], capabilities: context.state["capabilities"].items)
        guard !installed.isEmpty, !capability.id.isEmpty, capability["version"].text == installed,
              selected["profile_hash"].isDigest, publications(key).contains(where: { probe in
                  probe["executable_version"].text == installed && probe["capability_id"].text == capability.id &&
                      probe["capability_key"] == capability["config_hash"]
              }) else { return .null }
        return capability
    }

    private func runtimeRole(_ key: String) -> some View {
        let profile = defaults[key]
        let selected = active.selection(key)
        let publications = publications(key)
        let version = publications.first?["executable_version"].text ?? ""
        let setupVersion = selected["compatibility"]["observed_version"].text
        let installed = current?.installation(profile)["executable_version"].text ?? ""
        let installedLabel = current == nil ? "Unchecked" : (installed.isEmpty ? "Unknown" : installed)
        let recordedLabel = publications.isEmpty ? "No proof" : (version.isEmpty ? "Unknown" : version)
        let capability = verifiedCapability(key)
        let proven = !capability.isNull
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
        VStack(alignment: .leading, spacing: 8) {
            Picker("Profiles to verify", selection: $runtime.role) {
                Text("All six defaults").tag("")
                ForEach(setupRoles, id: \.self) { key in Text(key.roleTitle).tag(key) }
            }
            if let issue = (role.isEmpty ? setupRoles : [role]).compactMap({ prepareIssue($0) }).first {
                Text(verbatim: issue).foregroundColor(.orange)
            }
            if setupRoles.contains(where: { defaults[$0]["provider"] == "claude" }) {
                TextField("Confirmed absolute cmux socket path for legacy Claude checks only", text: $runtime.socket)
                if !socketValid { Text("Use an absolute socket path or leave it blank for functional verification.") }
            }
            if !anchored || reviewingGroup { prepareButton }
        }
    }

    private var prepareButton: some View {
        let requested = role.isEmpty ? setupRoles : [role]
        return Button("Prepare verification…") { prepare(role) }
            .disabled(context.mutationIssue != nil || !socketValid || requested.contains { prepareIssue($0) != nil })
    }

    private func prepare(_ role: String) {
        let roles = role.isEmpty ? setupRoles : [role]
        guard bound, socketValid, roles.allSatisfy({ prepareIssue($0) == nil }) else { return }
        var body: J = ["action": "prepare_runtime_admission", "project_id": context.project["id"],
                       "expected_version": context.project["version"]]
        if !role.isEmpty { body["role"] = .string(role) }
        let profiles = roles.map { "\($0.roleTitle) · \(defaults[$0].profileLabel)" }.joined(separator: "\n")
        let useSocket = !socket.isEmpty && roles.contains { defaults[$0]["provider"] == "claude" }
        if useSocket { body["cmux_socket_path"] = .string(socket) }
        let detail = "Prepare checks for these active settings. No sessions start. The service may reuse matching results.\n\(profiles)" +
            (useSocket ? "\nLegacy cmux socket \(socket)" : "")
        context.setupAction(body, "Prepare runtime verification", detail, success: { result in
            runtime.group = result["result"]["entity_id"].text
            runtime.probe = ""
        })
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
        guard context.ready(), visible, bound, selection == admission.id, !runtime.inspecting else { return }
        runtime.inspecting = true
        Task {
            defer { runtime.inspecting = false }
            do {
                let issue = try await RuntimeInspection.authorizationIssue(admission, model: context.model)
                guard visible, selection == admission.id, context.verifySelection() else { return }
                if let issue {
                    runtime.inspection = nil
                    runtime.verifiedRevision = .null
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
        let requested = probes.filter { ["pending_approval", "authorized"].contains($0["state"].text) }.count
        let pending = admission["state"] == "pending_approval"
        let approvable = valid && pending && count == Int64(requested) && requested > 0 &&
            probes.allSatisfy { ["pending_approval", "authorized", "current"].contains($0["state"].text) &&
                !superseded($0, in: admission) && groupIssue($0) == nil }
        let key = chosenRole(in: admission)
        let summary = probes.map {
            "\($0["role"].text.roleTitle) · \($0["profile"].profileLabel) · \($0["executable_version"].text) · \($0["state"].text.words)"
        }.joined(separator: "\n")
        let cost = "Start each test separately. Starts and resumes can use quota and make several paid requests. Only the Implementer may edit the empty test workspace. Your project stays unchanged."
        return VStack(alignment: .leading, spacing: 9) {
            if !controlsOnly {
                groupSummary(admission, valid: valid)
                if pending {
                    Text(verbatim: summary)
                    if approvable {
                        Text(cost)
                    } else {
                        Text("This group can’t be approved. Check each role and prepare verification for the affected profiles.")
                    }
                }
                if !probes.isEmpty && Set(roles).count == roles.count {
                    Picker("Review a role", selection: Binding(get: { key }, set: { runtime.probe = $0 })) {
                        ForEach(probes.indices, id: \.self) { index in
                            let probe = probes[index]
                            Text("\(probe["role"].text.roleTitle) · \(probe["state"].text.words)").tag(probe["role"].text)
                        }
                    }
                }
            }
            if approvable && (controlsOnly || !anchored) {
                Button("Approve \(requested) verification sessions…") {
                    authorize(admission, requested: requested, detail: "Allow only these tests. \(cost)\n\(summary)")
                }.disabled(runtime.inspecting || context.mutationIssue != nil)
            }
            if let probe = probes.first(where: { $0["role"].text == key }) {
                probeRow(probe, admission: admission, valid: valid)
            }
        }
    }

    private func chosenRole(in admission: J) -> String {
        let probes = admission["probes"].items
        if probes.contains(where: { $0["role"].text == runtime.probe }) { return runtime.probe }
        let next = probes.first { !["current", "published"].contains($0["state"].text) }
        return next?["role"].text ?? probes.first?["role"].text ?? ""
    }

    private func groupSummary(_ admission: J, valid: Bool) -> some View {
        let repairs = corrections(admission)
        let source = "Group \(admission.id)\nScope \(admission["scope_hash"].text)\nActive setup \(active["setup_operation_id"].text)\nConfiguration \(configuration.id)"
        let count = admission["fresh_call_count"].number.map { String($0) } ?? "Unknown"
        return VStack(alignment: .leading, spacing: 6) {
            Text("Selected group · \(admission["state"].text.words) · New sessions at preparation · \(count)")
            if !valid { Text("This group no longer matches. Prepare verification for the current profiles.") }
            if !admission["failure_reason"].text.isEmpty { Text("Verification stopped. Review the affected role below.") }
            DisclosureGroup("Verification details") {
                Text(verbatim: source + "\n" + admission["failure_reason"].text).font(.caption.monospaced()).textSelection(.enabled)
            }
            ForEach(repairs.indices, id: \.self) { index in
                let action = repairs[index]
                let key = action["binding"]["role"].text
                Text(verbatim: action["reason"].text)
                Button("Prepare corrected verification · \(key.isEmpty ? "All roles" : key.roleTitle)") { prepare(key) }
                    .disabled(!action["enabled"].flag || !socketValid || context.mutationIssue != nil ||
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

    private func probeRow(_ probe: J, admission: J, valid: Bool) -> some View {
        let key = probe["role"].text, status = probe["state"].text
        let session = active["sessions"].items.first {
            !$0.id.isEmpty && $0["id"] == probe["session_id"] && $0["role"] == probe["role"] &&
                $0["attempt_id"] == probe["attempt_id"] && $0["status"] == probe["session_status"]
        }
        let recovery = active["recoveries"].items.contains { $0["runtime_admission_id"] == admission["id"] && $0["role"] == probe["role"] }
        let conflict = conflictingRole(key, attempt: probe["attempt_id"], sessions: active["sessions"].items)
        let version = probe["executable_version"].text
        let profile = "\(key.roleTitle) · \(probe["profile"].profileLabel) · CLI \(version.isEmpty ? "unknown" : version)"
        let access = key == "implementer" ? "This role can edit the separate test workspace." : "This role has read-only access to the separate test workspace."
        let detail = "\(profile)\n\(access)\n\(probe["workspace_path"].text)"
        let stillSelected = { visible && selection == admission.id && chosenRole(in: admission) == key }
        return VStack(alignment: .leading, spacing: 5) {
            if !controlsOnly {
                Text(verbatim: profile).font(.headline)
                Text("\(status == "current" ? "Verified at preparation" : status.words) · \(key.setupMode)")
                Text(access)
                if !probe["workspace_path"].text.isEmpty { Text(verbatim: probe["workspace_path"].text).textSelection(.enabled) }
                if let session {
                    Text("\(probe["session_status"].text.words) · \(probe["readiness"].text.words) · \(probe["hook_trust"].text.words)")
                    context.sessionLink(session)
                }
                if !probe["failure_reason"].text.isEmpty { Text("Check the failure details and prepare a corrected test.") }
                DisclosureGroup("Role details") {
                    Text(verbatim: "Profile \(probe["profile_hash"].text)\nAttempt \(probe["attempt_id"].text)\nSession \(probe["session_id"].text)\n\(probe["qualification_contract"].text)\n\(probe["failure_reason"].text)")
                        .textSelection(.enabled)
                }
            }
            if recovery {
                if !controlsOnly { Text("Resolve this session’s recovery record before continuing.") }
            } else if superseded(probe, in: admission) {
                if !controlsOnly { Text("A newer verification covers this role. Select that group to continue.") }
            } else if let conflict {
                if !controlsOnly { Text("Wait for \(conflict) to exit before continuing.") }
            } else if let issue = groupIssue(probe) {
                if !controlsOnly { Text(verbatim: issue) }
            } else if valid && (controlsOnly || !anchored) && !admission["authorized_at"].text.isEmpty &&
                        !probe["attempt_id"].text.isEmpty && admission["state"] != "pending_approval" {
                if status == "evidence_recorded" && probe["session_status"] == "exited" && session != nil {
                    Button("Publish \(key.roleTitle) result…") {
                        context.setupAction(["action": "publish_runtime_proof", "admission_id": admission["id"], "role": probe["role"]],
                                            "Publish result", "Record this result for the selected profile. No session starts.\n\(detail)")
                    }
                } else if status == "authorized" && probe["session_id"].isNull && ["authorized", "running"].contains(admission["state"].text) {
                    Button("Start \(key.roleTitle) test…") {
                        context.sendProbe(["kind": "runtime_probe_launch", "admission_id": admission["id"], "role": probe["role"]],
                                     "Start test", "Start one approved test. It can use quota and make several paid requests.\n\(detail)",
                                     profile: probe["profile"], expectedVersion: version, stillSelected: stillSelected,
                                     validate: { $0["result"]["attempt_id"] == probe["attempt_id"] })
                    }
                } else if ["running", "awaiting_resume"].contains(status) && key != "final_verifier" &&
                            probe["session_status"] == "exited" && probe["has_native_session"].flag &&
                            session?["resume_count"] == 0 && ["running", "awaiting_publication"].contains(admission["state"].text) {
                    Button("Resume \(key.roleTitle) test…") {
                        context.sendProbe(["kind": "runtime_probe_resume", "admission_id": admission["id"], "role": probe["role"]],
                                     "Resume test", "Resume this session once to collect the report. This can use quota and make several paid requests.\n\(detail)",
                                     profile: probe["profile"], expectedVersion: version, stillSelected: stillSelected,
                                     validate: { $0["result"]["attempt_id"] == probe["attempt_id"] &&
                                         $0["result"]["session_id"] == probe["session_id"] })
                    }
                }
            }
        }
    }
}
