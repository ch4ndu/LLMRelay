import AppKit
import Darwin
import Foundation
import SwiftUI

let setupRoles = RunRole.tripOrder
private let setupProviders = providerIDs
private let checkCategories = ["focused", "broad", "cleanup"]

extension String {
    var roleTitle: String { words.capitalized }
}

private extension String {
    var trimmed: String { trimmingCharacters(in: .whitespacesAndNewlines) }
    var words: String { desktopWords(self) }
    var setupAuthority: String { self == "implementer" ? "workspace-write" : "read-only" }
    var setupMode: String { self == "final_verifier" ? "fresh" : "retained" }
}

private extension J {
    var checked: Bool { flag || number == 1 }
    var lines: String { items.map(\.text).joined(separator: "\n") }
    var isDigest: Bool { text.utf8.count == 64 && text.allSatisfy(\.isHexDigit) }
    var completeProfile: Bool {
        setupProviders.contains(self["provider"].text) && !self["model"].text.trimmed.isEmpty &&
            !self["effort"].text.trimmed.isEmpty
    }
}

extension J {
    // Match the host’s runtime_fixture_scope. The selected setup may be a
    // draft that supersedes the team still serving tasks in this project.
    func activeTripSetup(for project: J) -> J {
        let trip = project["trip"]
        guard !project.id.isEmpty, trip["readiness"] == "ready", trip["setup_operation_id"].present else { return .null }
        let rows = self["trip_setups"].items.filter { $0["project_id"] == project["id"] }
        let selected = rows.filter { $0["setup_operation_id"] == trip["setup_operation_id"] }
        guard selected.count == 1, let current = selected.first else { return .null }
        if current["state"] == "activated" { return current }
        let previous = current["supersedes_setup_operation_id"]
        guard previous.present else { return .null }
        let active = rows.filter { $0["state"] == "activated" && $0["setup_operation_id"] == previous }
        return active.count == 1 ? active[0] : .null
    }

    var inspectedForTeam: Bool {
        let kind = self["detected"]["kind"].text
        let current = kind.isEmpty ? self["detected_installation"].text : kind
        return !current.isEmpty && current != "unknown" && self["detected"]["observation_hash"].isDigest
    }
    func matchesSetupProfile(_ profile: J) -> Bool {
        profile.completeProfile && self["profile"] == profile &&
            self["profile_hash"].isDigest && self["current_adapter_hash"].isDigest
    }
    var canCheckTeam: Bool {
        let proposal = self["proposal"]
        return self["proposal_hash"].isDigest && self["recoveries"].items.isEmpty && setupRoles.allSatisfy { role in
            let proposed = role == "manager" ? proposal["host_manager"] : proposal["profiles"][proposal["roles"][role]["profile"].text]
            return selection(role).matchesSetupProfile(proposed)
        }
    }
    var includesOptionalTeamGuides: Bool {
        self["guidance"].items.contains { $0 != "AGENTS.md" }
    }
    var applicationTeamProposal: Bool {
        self["workflow_storage"] == "application" && self["canonical_migration"].isNull
    }
    func matchesTeamRoot(_ file: J) -> Bool {
        guard file["error"].isNull, case .bool(let exists) = file["exists"],
              case .string(let content) = file["content"], case .array(let paths) = self["guidance"],
              case .string(let approved) = self["agents_file"]["approved_content"] else { return false }
        return paths.contains("AGENTS.md") == exists && approved.utf8.elementsEqual(content.utf8)
    }
    var rootGuideChange: String? {
        let file = self["agents_file"], proposal = self["proposal"]
        let required = proposal["guidance"].items.contains("AGENTS.md")
        if file["exists"] == false && required {
            return "AGENTS.md was removed. Saving removes it from the team’s instructions. No project files will change."
        }
        guard file["exists"] == true else { return nil }
        if proposal.isNull { return nil }
        if !required { return "AGENTS.md was added. Review the required instructions before saving." }
        return proposal.matchesTeamRoot(file) ? nil : "AGENTS.md changed. Review the current contents before saving."
    }
    func hasStaleOptionalGuides(in project: J) -> Bool {
        let proposal = self["proposal"]
        guard proposal.applicationTeamProposal, proposal.includesOptionalTeamGuides else { return false }
        guard case .string(let revision) = self["guidance_base_revision"],
              revision.utf8.count == 40 || revision.utf8.count == 64, revision.allSatisfy(\.isHexDigit) else { return true }
        return project["base_revision"] != self["guidance_base_revision"]
    }
    func hasStaleTeamGuides(in project: J) -> Bool {
        let proposal = self["proposal"]
        return proposal.applicationTeamProposal &&
            (!proposal.matchesTeamRoot(self["agents_file"]) || hasStaleOptionalGuides(in: project))
    }
    func teamInstructions(in project: J, rootChange: String? = nil) -> String {
        let paths = self["guidance"].items.map(\.text)
        var detail = paths.isEmpty ? "No project instruction files selected." :
            "Project instructions shared with the team\n" + paths.joined(separator: "\n")
        if includesOptionalTeamGuides {
            detail += "\nOptional files from commit " + project["base_revision"].text
        }
        if let rootChange { detail += "\n\n" + rootChange }
        if paths.contains("AGENTS.md") {
            let content = self["agents_file"]["approved_content"].text
            detail += "\n\nRequired root AGENTS.md\n" + (content.isEmpty ? "(Empty file)" : content)
        }
        return detail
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

/// A saved setup does not imply that its roles have permission to run tickets.
/// This checks recorded project results only. The service still checks the installed tools at queue time.
struct TeamAccess {
    private(set) var folderIssue: String?
    private var originalIssue: String?
    let saved: Bool
    private(set) var missing: [String]
    var folderChanged: Bool { folderIssue != nil }
    var blocked: Bool { folderChanged || !saved || !missing.isEmpty }

    init(state: J, project: J) {
        let trip = project["trip"]
        let setup = state.activeTripSetup(for: project)
        saved = trip["readiness"] == "ready" && !setup.isNull
        guard saved else { missing = []; return }
        let probes = setup["runtime_admissions"].items.filter {
            $0["project_id"].text == project.id && $0.fields["task_id"] == J.null
        }.flatMap { $0["probes"].items }.filter {
            $0["state"] == "published" && Self.matches($0, project: project, setup: setup)
        }
        let capabilities = state["capabilities"].items
        missing = setupRoles.filter { role in
            let evidence = ProfileEvidence(project: project, setup: setup, selection: setup.selection(role))
            return !probes.contains { probe in
                guard probe["role"].text == role else { return false }
                let record = evidence.latestRecord(probe, capabilities: capabilities)
                return !record.isNull && record["version"] == probe["executable_version"]
            }
        }
    }

    fileprivate func observed(folder: String?, original: String?, pending: String?) -> Self {
        var result = self
        result.folderIssue = folder
        result.originalIssue = original
        if saved, let pending, setupRoles.contains(pending) {
            result.missing = [pending] + missing.filter { $0 != pending }
        }
        return result
    }

    var hint: String {
        if let folderIssue { return folderIssue }
        if blocked { return "Review team access in Project setup." }
        return "Access is checked before queueing."
    }

    func forTicket(_ task: J, project: J) -> Self {
        guard !task.isNull, task["project_id"].text == project.id else { return self }
        var result = self
        if task["workspace_mode"] == "main_checkout" { result.folderIssue = originalIssue }
        guard !missing.isEmpty else { return result }
        // Check task overrides separately from inherited defaults.
        let settings = Dictionary(grouping: task["role_settings"].items, by: { $0["role"].text })
        result.missing = missing.filter { key in
            guard let row = settings[key]?.max(by: { ($0["revision"].number ?? -1) < ($1["revision"].number ?? -1) })
            else { return true }
            return ["provider", "model", "effort"].allSatisfy { row["config"][$0] == project["settings"]["roles"][key][$0] }
        }
        return result
    }

    func applies(to task: J, project: J) -> Bool {
        let access = forTicket(task, project: project)
        return access.folderChanged || (task["workflow"]["family"] != "single_agent" && access.blocked)
    }

    static func matches(_ probe: J, project: J, setup active: J) -> Bool {
        let configuration = project["trip"]["configuration"], defaults = project["settings"]["roles"]
        let key = probe["role"].text, selected = active.selection(key)
        guard !configuration.id.isEmpty, configuration["configuration_hash"].isDigest,
              configuration["id"] == project["trip"]["active_config_revision_id"],
              configuration["id"] == project["settings"]["trip_config_revision_id"] else { return false }
        var profile = probe["profile"]
        if probe["project_config_revision_id"] != configuration["id"] {
            // Keep the original tested profile intact. Only the host can bind a
            // published project probe to a later, reviewed effort selection.
            let target = probe["carried_to"]
            guard probe["qualification_contract"] == "functional-v2",
                  target["setup_operation_id"].present, target["setup_operation_id"] == active["setup_operation_id"],
                  target["revision"] == configuration["id"],
                  target["configuration_hash"] == configuration["configuration_hash"],
                  target["effort"].present, profile.completeProfile else { return false }
            profile["effort"] = target["effort"]
        } else if probe["project_configuration_hash"] != configuration["configuration_hash"] {
            return false
        }
        return setupRoles.contains(key) && probe["settings_revision"].isNull && profile.completeProfile &&
            probe["project_configuration_hash"].isDigest &&
            probe["adapter_hash"].isDigest && probe["adapter"] == profile["adapter"] &&
            probe["adapter_hash"] == selected["current_adapter_hash"] && (key == "manager" || selected["profile"] == profile) &&
            probe["profile_hash"].isDigest && !probe["capability_key"].text.isEmpty &&
            profile["authority"].text == key.setupAuthority && profile["session"].text == key.setupMode &&
            ["provider", "model", "effort"].allSatisfy { profile[$0] == defaults[key][$0] }
    }
}

@MainActor
extension DesktopModel {
    func teamAccess(_ project: J, ticket: J = .null, original: Bool = false) -> TeamAccess {
        let review = folderReview?.key == TicketFolderReview.binding(project, identity) ? folderReview : nil
        let pending = pendingTeamRole
        let same = pending?.project == project.id && pending?.configuration == project["trip"]["active_config_revision_id"]
        let recorded = workspaceIndex.access[project.id] ?? TeamAccess(state: state, project: project)
        return recorded.observed(folder: review?.change(in: project, isolated: !original), original: review?.change(in: project),
                                 pending: same ? pending?.role : nil).forTicket(ticket, project: project)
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
    var setupID: J { setup["setup_operation_id"] }
    var tasks: [J] { state["tasks"].items.filter { $0["project_id"].text == project.id } }
    var execution: J {
        let rows = state["workflow_execution"].items.filter { $0["project_id"].text == project.id }
        return rows.count == 1 ? rows[0] : .null
    }

    var projectLabel: String {
        "\(project["display_name"].text)\n\(project["repository_path"].text)"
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
              validate: ((J) -> Bool)? = nil,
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
        model.submit(path, body: body, confirm: title, detail: detail + source,
                     validate: validate, onSuccess: success)
    }

    func configure(_ request: J, _ title: String, _ detail: String,
                   success: ((J) -> Void)? = nil) {
        var body = request
        body["project_id"] = project["id"]
        body["expected_version"] = project["version"]
        let expected: J
        switch request["kind"].text {
        case "relink_project": expected = "relinked"
        case "update_project_settings": expected = "settings_updated"
        default:
            model.showError(DesktopError.invalid.localizedDescription)
            return
        }
        send(body, title, detail, validate: { reply in
            let result = reply["result"]
            return result["entity_kind"] == "project" && result["entity_id"] == project["id"] &&
                result["state"] == expected && result["version"].follows(project["version"])
        }, success: success)
    }

    func setupAction(_ request: J, _ title: String, _ detail: String,
                     validate: ((J) -> Bool)? = nil, success: ((J) -> Void)? = nil) {
        guard !ambiguous, request["setup_operation_id"].isNull || request["setup_operation_id"] == setupID,
              request["project_id"].isNull || request["project_id"] == project["id"] else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        var body = request
        body["kind"] = "trip"
        send(body, title, detail, validate: validate, success: success)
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
        // Foundation can shorten /private/tmp and /private/var after resolving links.
        guard let resolved = realpath(input, nil) else {
            return Self(input: input, problem: "Can’t resolve this folder. Check its location and permissions.")
        }
        defer { free(resolved) }
        guard let canonical = String(validatingCString: resolved) else {
            return Self(input: input, problem: "Choose a folder with a valid UTF-8 path.")
        }
        let url = URL(fileURLWithPath: canonical, isDirectory: true)
        var directory: ObjCBool = false
        let files = FileManager.default
        guard files.fileExists(atPath: url.path, isDirectory: &directory), directory.boolValue else {
            return Self(input: input, problem: "Folder not found. Choose an existing project folder.")
        }
        guard files.isReadableFile(atPath: url.path) else {
            return Self(input: input, problem: "Argus Prime can’t read this folder. Check access in Finder.")
        }
        let marker = url.appendingPathComponent(".git")
        guard files.fileExists(atPath: marker.path, isDirectory: &directory) else {
            return Self(input: input, problem: "Choose the top-level project folder that contains .git.")
        }
        let head = marker.appendingPathComponent("HEAD")
        guard files.isReadableFile(atPath: directory.boolValue ? head.path : marker.path) else {
            return Self(input: input, problem: "Git information is missing or unreadable. Check the folder and its permissions.")
        }
        return Self(input: input, path: canonical)
    }
}

struct LibrarySplit<ListContent: View, Detail: View>: View {
    @Environment(\.studio) private var studio
    var minimumListWidth: CGFloat = 290
    var minimumDetailWidth: CGFloat = 600
    @ViewBuilder let list: () -> ListContent
    @ViewBuilder let detail: () -> Detail

    var body: some View {
        GeometryReader { geometry in
            let width = geometry.size.width
            let listWidth = max(minimumListWidth, min(width * 0.38, width - minimumDetailWidth - 1))
            HStack(spacing: 0) {
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap, content: list)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(studio.inset)
                }
                .frame(width: listWidth).background(studio.colors.canvas)
                Divider()
                // Keep the same editor mounted when the sidebar opens or the window shrinks.
                ScrollView(.horizontal) {
                    VStack(alignment: .leading, spacing: studio.gap, content: detail)
                        .padding(studio.inset)
                        .frame(width: max(minimumDetailWidth, width - listWidth - 1),
                               height: geometry.size.height, alignment: .topLeading)
                }
            }
        }.foregroundColor(studio.colors.text).background(studio.colors.paper)
    }
}

struct LibraryRow: View {
    @Environment(\.studio) private var studio
    let title: String
    var subtitle = ""
    let selected: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Text(verbatim: title).font(studio.body.weight(.semibold)).lineLimit(2)
                if !subtitle.isEmpty {
                    Text(verbatim: subtitle).font(studio.secondary).foregroundColor(studio.muted).lineLimit(3)
                }
            }
            .multilineTextAlignment(.leading).fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, studio.controlInset).padding(.vertical, studio.rowGap)
            .frame(maxWidth: .infinity, minHeight: subtitle.isEmpty ? studio.row : studio.metrics.taskRowHeight, alignment: .leading)
            .background(selected ? studio.colors.paper : Color.clear)
            .overlay(alignment: .leading) { if selected { studio.colors.selection.frame(width: 5) } }
            .clipShape(RoundedRectangle(cornerRadius: studio.radius, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(Text(verbatim: subtitle.isEmpty ? title : title + ", " + subtitle))
        .accessibilityAddTraits(selected ? .isSelected : [])
        .help(subtitle.isEmpty ? title : title + "\n" + subtitle)
    }
}

@MainActor
struct ProjectsView: View {
    @Environment(\.studio) private var studio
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
    @State private var originalProject = ""
    @State private var originalTarget: J = .null

    init(model: DesktopModel) {
        self.model = model
    }

    var body: some View {
        let context = ProjectContext(model)
        VStack(alignment: .leading, spacing: studio.gap) {
            if model.state.isNull {
                Text("Connect to the service to load projects.")
                Button("Retry") { model.refresh() }
            } else if let request {
                if !addedID.isEmpty {
                    Text("Project added. Loading \(name.trimmed)…").font(.headline)
                    Text(verbatim: folder?.path ?? path).textSelection(.enabled)
                    Button("Refresh projects") { model.refresh() }.disabled(model.busy || model.showingRefresh)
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
                LibrarySplit {
                    Text("Projects").font(.headline).accessibilityAddTraits(.isHeader)
                    projectList(context)
                } detail: {
                    ScrollView {
                        VStack(alignment: .leading, spacing: studio.gap) {
                            Text("Project settings").font(studio.title).accessibilityAddTraits(.isHeader)
                            Text(context.state["projects"].items.isEmpty
                                 ? "Add a project to set up its workflow."
                                 : "Choose a project to review its repository, tests and workspaces.")
                                .foregroundColor(studio.muted)
                            Button("Add project…") { model.addProject() }.desktopAction(.primary)
                                .disabled(model.pending != nil || model.busy || model.readOnly || model.confirmation != nil)
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            } else {
                ProjectDetails(model: model, context: context)
                    .id([model.identity?.instanceKey ?? "", model.state["incarnation"].text,
                         context.project.id, model.target["kind"].text, model.taskID])
            }
        }
        .textFieldStyle(.roundedBorder)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .padding(model.state.isNull || request != nil ? studio.inset : 0)
        .reviewTicketFolder(model, project: context.project)
        .onAppear { present(model.addProjectRequest) }
        .onChange(of: model.addProjectRequest) { present($0) }
        .onChange(of: model.state["projects"]) { _ in selectAddedProject() }
        .onChange(of: model.refreshing) { if !$0 { selectAddedProject() } }
        .onChange(of: model.busy) { if !$0 { selectAddedProject() } }
        .onChange(of: addedID) { _ in selectAddedProject() }
        .onChange(of: model.projectID) { _ in selectionChanged() }
        .onChange(of: model.target) { _ in selectionChanged() }
        .sheet(isPresented: $showSheet, onDismiss: reviewRegistration) {
            if let request {
                registration(ProjectContext(model), request: request)
                    .frame(minWidth: 460, idealWidth: 540, maxWidth: 680)
                    .padding(studio.inset).interactiveDismissDisabled().desktopDialog()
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
        openProject(row.id, request: request)
    }

    private func openProject(_ id: String, request: UUID) {
        model.finishAddingProject(request, created: true)
        model.openOverview(.board, revision: model.state["revision"].text, project: id)
    }

    private func registration(_ context: ProjectContext, request: UUID) -> some View {
        let input = path
        let checked = folder?.input == input ? folder : nil
        let duplicate = context.state["projects"].items.first { checked?.matches($0) == true }
        let reviewable = checked?.inspection != nil && checked?.problem == nil && !name.trimmed.isEmpty
        return VStack(alignment: .leading, spacing: studio.gap) {
            Label("Add project", systemImage: "folder.badge.plus").font(studio.title).accessibilityAddTraits(.isHeader)
            ScrollView {
                VStack(alignment: .leading, spacing: studio.gap) {
                    Text("Choose a local Git project with at least one commit and no submodules.")
                    Text("Project folder").font(.headline)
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
                                result.problem = "Update the Argus Prime service before adding this project. It needs to check your Git folder first."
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
                            Text(verbatim: problem).foregroundColor(studio.colors.warning)
                            Button("Check folder again") { inspectionAttempt += 1 }
                        } else if let inspection = checked?.inspection {
                            Label(inspection.summary, systemImage: "checkmark.circle").font(.headline)
                            Text("Copies start from committed files. Include local edits only by selecting versions in Workspace setup.")
                        }
                        Text("Project name").font(.headline)
                        TextField("Project name", text: $name)
                        Text("You’ll decide when queued tasks start. Adding a project won’t start an agent or edit files.")
                        if checked?.path != nil && name.trimmed.isEmpty { Text("Enter a project name.") }
                    }
                    if let issue = context.mutationIssue { Text(issue).foregroundColor(.secondary) }
                }.padding(3)
            }.frame(minHeight: studio.row * 3, idealHeight: 320, maxHeight: 320)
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
                        openProject(duplicate.id, request: request)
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
        }.textFieldStyle(.roundedBorder).studioCard()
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
                     "Add project", "\(label)\n\(canonical)\n\(inspection.summary)\n\nRegister this commit. Copies use committed files by default. You’ll decide when queued tasks start. Adding this project won’t run an agent or edit files.",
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
            Text("No projects yet.").foregroundColor(studio.muted)
        } else {
            TextField("Find a project by name or folder", text: $search).desktopFind()
            if rows.isEmpty { Text("No matching projects.") }
            ForEach(rows, id: \.id) { row in
                let mode = row["queue_paused"].flag ? "Manual queue" : "Automatic queue"
                let status = row["archived"].flag ? "Archived · " + mode : mode
                LibraryRow(title: row["display_name"].text, subtitle: status + "\n" + row["repository_path"].text,
                           selected: false) {
                    guard context.verifySelection() else { return }
                    model.openOverview(.projects, revision: context.state["revision"].text, project: row.id)
                }
            }
        }
    }
}

@MainActor
private struct ProjectDetails: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let context: ProjectContext
    @State private var panel = "Setup"
    private var project: J { context.project }

    private var activeSetup: TaskPreparation? {
        guard let run = model.preparation, run.projectSetup, run.projectID == project.id else { return nil }
        return run
    }

    private func requestedPanel() {
        guard let target = model.projectSetupPanel else { return }
        model.projectSetupPanel = nil
        if activeSetup == nil && target != panel && model.canDiscardEdits() { panel = target }
    }

    var body: some View {
        LibrarySplit(minimumListWidth: 190, minimumDetailWidth: 745) {
            Text(verbatim: project["display_name"].text).font(.headline).accessibilityAddTraits(.isHeader)
                .fixedSize(horizontal: false, vertical: true)
            if activeSetup == nil {
                let selection = model.guardedSelection($panel)
                VStack(spacing: studio.rowGap) {
                    ForEach(["Setup", "Repository", "Tests", "Workspaces", "History"], id: \.self) { label in
                        LibraryRow(title: label, selected: panel == label) { selection.wrappedValue = label }
                    }
                }.accessibilityElement(children: .contain).accessibilityLabel("Project section")
            }
            Button("Refresh") { model.refresh() }.desktopAction(.secondary).disabled(model.busy || model.showingRefresh)
            ApplicationReadsButton(model: model, project: project)
                .id([model.generation.uuidString, project.id])
            if model.task["project_id"] == project["id"] {
                Button("Return to task") {
                    model.openOverview(.inbox, revision: context.state["revision"].text, project: project.id, task: model.taskID)
                }.desktopAction(.navigation)
            }
        } detail: {
            Text(panel).font(studio.title).accessibilityAddTraits(.isHeader)
            if let run = activeSetup {
                ProjectSetupProgress(model: model, run: run, setup: context.setup)
            } else if panel == "Setup" {
                ProjectSetupWizard(model: model, setup: context.setup, blocked: context.ambiguous || context.mutationIssue != nil)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        if context.ambiguous {
                            Text("Project settings disagree. Refresh or open Diagnostics.").foregroundColor(studio.colors.bad)
                        } else if let issue = context.mutationIssue { Text(issue).foregroundColor(studio.muted) }
                        switch panel {
                        case "Tests":
                            ProjectChecks(context: context).studioCard()
                            SingleAgentProjectTests(execution: context.execution)
                        case "Workspaces": ProjectWorktrees(context: context)
                        case "History": ProjectVerificationHistory(model: model)
                        case "Repository":
                            ProjectBranchSettings(model: model, blocked: context.ambiguous || context.mutationIssue != nil)
                                .id(context.project.id)
                            DeliveryRepositorySettings(model: model, blocked: context.ambiguous || context.mutationIssue != nil)
                                .id([model.generation.uuidString, context.project.id])
                            RepositorySettings(context: context)
                            Button("Saved permission rules") {
                                let id = context.project.id
                                model.openOverview(.sessions, revision: context.state["revision"].text, project: id)
                                if model.page == .sessions && model.projectID == id && model.sessionID.isEmpty {
                                    model.sessionTab = 2
                                }
                            }.desktopAction(.secondary)
                                .help("Open Needs you for this project, then expand Saved rules to review or revoke permissions.")
                            Button("Notes, lessons and ledger") {
                                model.openOverview(.ledger, revision: context.state["revision"].text, project: context.project.id)
                            }.desktopAction(.secondary)
                            Button("Diagnostics") { model.navigate(.diagnostics) }.desktopAction(.secondary)
                        default: EmptyView()
                        }
                    }.frame(maxWidth: 860, alignment: .leading).padding(.vertical, studio.gap)
                        .frame(maxWidth: .infinity, alignment: .center)
                }.id(panel)
            }
        }
        .onAppear { requestedPanel(); model.currentProjectPanel = panel }
        .onChange(of: panel) { model.currentProjectPanel = $0 }
        .onChange(of: model.projectSetupPanel) { _ in requestedPanel() }
        .onChange(of: activeSetup != nil) { if $0 { panel = "Setup" } }
    }
}

@MainActor
private struct RepositorySettings: View {
    @Environment(\.studio) private var studio
    let context: ProjectContext
    @State private var original: J
    @State private var path: String
    @State private var reminders: Bool
    @State private var folder: ProjectFolder?
    @State private var retry = 0

    private func reviewFolder(changed: Bool, active: Bool) -> some View {
        let input = path
        let candidate = folder?.input == input ? folder : nil
        let project = context.project
        let savedPath = project["repository_path"].text
        let saved = project["base_revision"].text
        let guides = context.trip["configuration"]["config"]["guidance"].lines
        return VStack(alignment: .leading, spacing: studio.gap) {
            Label("Project folder", systemImage: "folder").font(.title3.bold())
            Text("Project setup commit · \(saved.prefix(10))").textSelection(.enabled)
            HStack {
                TextField("Project folder", text: $path)
                Button("Choose folder…") {
                    let panel = NSOpenPanel()
                    panel.canChooseFiles = false
                    panel.canChooseDirectories = true
                    panel.canCreateDirectories = false
                    guard let window = NSApp.keyWindow else { return }
                    panel.beginSheetModal(for: window) { response in
                        guard response == .OK, let folder = panel.url, context.verifySelection() else { return }
                        path = folder.path
                    }
                }
                Button("Check again") { retry += 1 }
            }
            .task(id: [input, savedPath, saved, String(retry)]) {
                folder = nil
                try? await Task.sleep(nanoseconds: 250_000_000)
                guard !Task.isCancelled else { return }
                var checked = await Task.detached { ProjectFolder.check(input) }.value
                if let canonical = checked.path {
                    do {
                        let result = try await ProjectInspection.inspect(path: canonical, model: context.model)
                        checked.inspection = result
                        checked.problem = result.problem
                        if result.problem == nil && !result.supportsRelink {
                            checked.problem = "Update the service so it can confirm the exact commit you review."
                        }
                    } catch { checked.problem = "Couldn’t check this folder. " + error.localizedDescription }
                }
                guard !Task.isCancelled, path == input else { return }
                folder = checked
                if checked.path == savedPath, let inspection = checked.inspection {
                    context.model.folderReview = TicketFolderReview(
                        key: TicketFolderReview.binding(project, context.identity), inspection: inspection)
                }
            }
            if let issue = candidate?.problem {
                Text(verbatim: issue).foregroundColor(studio.colors.warning)
            } else if let inspected = candidate?.inspection, let canonical = candidate?.path {
                Text("Open checkout · \(inspected.summary)").textSelection(.enabled)
                if inspected.identity != project["repository_identity"].text {
                    Text("Argus Prime can’t match this folder to the saved project. Restore its original location or add this folder as a separate project.").foregroundColor(studio.colors.warning)
                } else if saved == inspected.commit && canonical == savedPath {
                    StudioBadge("Folder and commit match", .success)
                } else {
                    let detail = "Use \(canonical) at \(inspected.commit.prefix(10)) instead of \(savedPath) at \(saved.prefix(10))."
                    Text(canonical == savedPath ? "The commit changed." : "The project location changed.")
                    Text("Relinking changes the project’s setup reference. To start a separate task on another local branch, choose its starting branch in Workspace setup. You can review different guidance there without relinking.")
                    if active { Text("Wait for active runs to finish before relinking.") }
                    Button("Review folder change…") {
                        guard path == input, context.verifySelection() else { return }
                        context.configure(["kind": "relink_project", "path": .string(canonical), "expected_head": .string(inspected.commit)],
                                          "Relink project", detail + "\n\nReview the starting point for existing drafts and queued tasks. No files will be changed.") { reply in
                            original["repository_path"] = .string(canonical)
                            original["base_revision"] = .string(inspected.commit)
                            original["version"] = reply["result"]["version"]
                            path = canonical
                        }
                    }.disabled(changed || active || context.mutationIssue != nil)
                }
            } else {
                Text("Checking the folder…").foregroundColor(.secondary)
            }
            StudioDisclosure("Saved folder and instructions") {
                Text(verbatim: "Saved folder · \(savedPath)\nCommit · \(saved)\nRepository · \(project["repository_identity"].text)\nInstructions · \(guides.isEmpty ? "No instruction files saved." : guides)")
                    .textSelection(.enabled)
            }
        }
    }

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
            reviewFolder(changed: changed, active: active).studioCard()
            if context.execution.singleAgentReady && context.execution.tripReady {
                WorkflowDefault(context: context, execution: context.execution).studioCard()
            }
            ForEach(["trip", "single_agent"], id: \.self) { family in
                TaskPermissionDefault(context: context, family: family, blocked: changed || !validSettings) { reply in
                    original["version"] = reply["result"]["version"]
                }.studioCard()
            }
            VStack(alignment: .leading, spacing: studio.gap) {
                Label("Report reminders", systemImage: "bell").font(.title3.bold())
                Toggle("Remind agents to submit reports", isOn: $reminders)
                Text("Each agent can receive up to two reminders. These can make paid requests. The Final Verifier receives none.")
                Button("Save report reminders") {
                    var settings = project["settings"]
                    settings["role_report_reminders"] = .bool(reminders)
                    context.configure(["kind": "update_project_settings", "settings": settings], "Save report reminders",
                                      reminders ? "Allow up to two reminders per agent. Each can make paid requests." : "Stop future report reminders.") { _ in
                        original["settings"]["role_report_reminders"] = .bool(reminders)
                    }
                }.desktopAction(.secondary).disabled(changed || !validSettings || reminders == project["settings"]["role_report_reminders"].flag || context.mutationIssue != nil)
            }.studioCard()
            ProjectMemorySettings(context: context).studioCard()
        }
        .protectEdits(context.model, name: "repository settings", when:
            path != original["repository_path"].text || reminders != original["settings"]["role_report_reminders"].flag)
    }
}

@MainActor
private struct ProjectMemorySettings: View {
    let context: ProjectContext
    private enum LoadState {
        case loading
        case failed(String)
        case ready(UUID, J)
    }

    @State private var state = LoadState.loading
    @State private var retry = UUID()
    @State private var clearedRevision: J = .null

    private var model: DesktopModel { context.model }
    private var projectID: String { context.project.id }

    var body: some View {
        let generation = model.lessonGeneration
        let key = [projectID, generation.uuidString, context.state["revision"].text,
                   String(model.readOnly), retry.uuidString]
        VStack(alignment: .leading, spacing: 8) {
            Label("Project memory", systemImage: "book").font(.title3.bold()).accessibilityAddTraits(.isHeader)
            if model.readOnly {
                Text("Reconnect and refresh this project to check Automatic memory.")
            } else {
                switch state {
                case .ready(let loaded, let controls) where loaded == generation:
                    actions(controls, generation: loaded)
                case .failed(let reason):
                    Text(verbatim: "Couldn’t load memory settings. " + reason)
                    Button("Retry") { retry = UUID() }
                        .accessibilityLabel("Retry loading project memory settings")
                case .loading, .ready:
                    ProgressView("Loading memory settings…").controlSize(.small)
                }
            }
        }
        .task(id: key) {
            state = .loading
            guard !model.readOnly else { return }
            let result: LoadState
            do {
                let reply = try await model.read("/api/ledger/lessons", body: [
                    "project_id": .string(projectID), "view": "settings"
                ])
                result = .ready(generation, reply["controls"])
            } catch {
                result = .failed((error as? DesktopError ?? .stale).localizedDescription)
            }
            guard !Task.isCancelled, generation == model.lessonGeneration, model.projectID == projectID else { return }
            state = result
        }
    }

    @ViewBuilder private func actions(_ controls: J, generation: UUID) -> some View {
        let enabled = controls["enabled"].flag
        let revision = controls["revision"]
        let name = context.project["display_name"].text
        Toggle("Automatic memory", isOn: Binding(get: { enabled }, set: { value in
            guard generation == model.lessonGeneration, context.ready() else { return }
            let detail = value
                ? "Resume collecting and checking lessons for this project. New attempts can use eligible saved lessons. Previously selected hints stay inactive. Withdrawn lessons stay withdrawn."
                : "Stop collecting lessons, checking pending lessons and sending automatic hints for this project. Saved lessons remain available to manage. Explicit notes and citations still work. Hints already sent or in transit cannot be recalled."
            model.submitMemory(projectID: projectID, revision: revision,
                               change: ["action": "set_enabled", "enabled": .bool(value)],
                               confirm: value ? "Turn on automatic memory" : "Turn off automatic memory",
                               detail: detail)
        }))
        .toggleStyle(.switch)
        .accessibilityLabel(Text("Automatic memory for \(name)"))
        .accessibilityHint("Review the change before saving.")
        .disabled(context.mutationIssue != nil)
        Text(enabled
             ? "Argus Prime saves lessons and suggests relevant hints for this project. Turn off to pause both and keep saved lessons."
             : "Automatic learning and hints are off for this project. You can still manage or clear saved lessons and use approved notes.")
            .font(.callout).foregroundColor(.secondary)
        Button("Manage lessons") {
            guard generation == model.lessonGeneration, context.verifySelection() else { return }
            model.openLessons(projectID: projectID)
        }
        .desktopAction(.navigation)
        .accessibilityLabel(Text("Manage lessons for \(name)"))
        .disabled(model.busy || model.confirmation != nil)
        Text("Clearing withdraws lessons and blocks identical repeats on the same path. It keeps history and approved notes. Automatic memory stays \(enabled ? "on" : "off").")
            .font(.callout).foregroundColor(.secondary)
        Button("Withdraw all lessons…", role: .destructive) {
            guard generation == model.lessonGeneration, context.ready() else { return }
            model.submitMemory(projectID: projectID, revision: revision, change: ["action": "clear"],
                               confirm: "Withdraw all lessons", detail: """
                Withdraw all lessons in this project, including pending and archived items. Agents lose access to linked reports through search and citations. Identical repeats on the same path stay blocked. Automatic memory stays \(enabled ? "on" : "off"). New lessons can qualify when it is on.

                Approved notes remain saved. Linked sources become unavailable. Review linked notes again before use. Queued tasks and rework may pause. Affected schedules need new authorization. Independent notes and frozen attempts stay unchanged.

                Task history and delivery records remain. This does not securely erase data or recall anything sent to providers or already in transit.
                """) { reply in
                clearedRevision = reply["result"]["revision"]
            }
        }
        .desktopAction(.destructive)
        .accessibilityLabel(Text("Withdraw all lessons for \(name)"))
        .accessibilityHint("Review what will be withdrawn before confirming.")
        .disabled(context.mutationIssue != nil)
        if clearedRevision == revision {
            Label("Previous lessons withdrawn.", systemImage: "checkmark.circle")
        }
    }
}

@MainActor
private struct WorkflowDefault: View {
    let context: ProjectContext
    let execution: J

    var body: some View {
        let current = execution["default_family"].text
        let retired = current == "single_agent" && !["", "single_agent"].contains(execution["default_preset"].text)
        VStack(alignment: .leading, spacing: 6) {
            Picker("Default workflow for new tasks", selection: Binding(
                get: { retired ? "" : current }, set: { save($0) }
            )) {
                if retired { Text("Choose a workflow").tag("").disabled(true) }
                Text("TRIP").tag("trip")
                Text("Single agent").tag("single_agent")
            }.fixedSize().disabled(context.mutationIssue != nil || execution["default_version"].number == nil)
            Text("You can choose a different workflow on each task.").foregroundColor(.secondary)
        }
    }

    private func save(_ family: String) {
        guard ["trip", "single_agent"].contains(family), execution["default_version"].number != nil else { return }
        let command: J = ["kind": "set_project_workflow_default", "project_id": context.project["id"],
                          "expected_version": execution["default_version"], "family": .string(family)]
        context.send(["kind": "workflow", "command": command], "Save default workflow",
                     "Start new tasks with \(family == "trip" ? "TRIP" : "Single agent") selected. Existing tasks and schedules stay unchanged.",
                     operation: true, validate: { response in
            let receipt = response["result"]
            return receipt["entity_kind"] == "project_workflow_default" && receipt["entity_id"] == command["project_id"] &&
                receipt["state"] == command["family"] && receipt["version"].follows(command["expected_version"])
        })
    }
}

@MainActor
private struct TaskPermissionDefault: View {
    @Environment(\.studio) private var studio
    let context: ProjectContext
    let family: String
    let blocked: Bool
    let saved: (J) -> Void
    @State private var edited: TaskChoices?

    private var single: Bool { family == "single_agent" }
    private var workflow: String { single ? "Single agent" : "TRIP" }

    var body: some View {
        let current = context.project.defaultChoices(single: single)
        let choices = edited ?? current
        VStack(alignment: .leading, spacing: studio.gap) {
            Label("\(workflow) permissions for new tasks", systemImage: "lock.shield").font(.title3.bold())
            TaskPermissionPicker(choices: Binding(get: { choices }, set: { edited = $0 }), single: single, allowsFullAccess: false)
            Text("New drafts in a separate workspace copy these choices. Existing tasks stay unchanged. You review and authorize each task separately.")
                .font(studio.secondary).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
            HStack {
                Button("Save \(workflow) permissions") { save(choices) }
                    .desktopAction(.secondary).disabled(blocked || choices == current || context.mutationIssue != nil)
                if choices != current { Button("Discard changes") { edited = nil }.desktopAction(.secondary) }
            }
        }
        .protectEdits(context.model, name: "\(workflow) task permissions", when: choices != current)
    }

    private func save(_ choices: TaskChoices) {
        guard choices.allowed(single: single), !choices.includesFullAccess else {
            context.model.showError("Choose Full access with a separate local decision on each task.")
            return
        }
        var settings = context.project["settings"]
        settings["task_permissions"] = [family: choices.value]
        context.configure(["kind": "update_project_settings", "settings": settings], "Save \(workflow) permissions",
                          choices.summary(single: single) + "\n\nNew drafts copy these choices. Saving authorizes nothing and starts no work.") { reply in
            edited = nil
            saved(reply)
        }
    }
}

@MainActor
private struct ProjectWorktrees: View {
    @Environment(\.studio) private var studio
    let context: ProjectContext
    @State private var filter = ""

    var body: some View {
        let tasks = context.tasks.filter {
            filter.isEmpty || $0["title"].text.localizedCaseInsensitiveContains(filter) || $0.id.localizedCaseInsensitiveContains(filter)
        }
        VStack(alignment: .leading, spacing: studio.gap) {
            Label("Task workspaces", systemImage: "folder").font(.title3.bold())
            Text("Choose ignored files and setup commands for a saved task before queueing it. Each task has its own approval.")
            Text("Each task uses a separate Git worktree. Run alone waits for other work in this repository and keeps other tasks from starting while it runs.")
            TextField("Filter tasks by title or ID", text: $filter).desktopFind()
            if tasks.isEmpty {
                Text(filter.isEmpty ? "No tasks yet. Create a task to choose a starting branch." : "No tasks match this filter.")
            }
            ForEach(tasks, id: \.id) { task in
                let attempt = task["active_attempt"]
                VStack(alignment: .leading, spacing: studio.gap) {
                    Text(verbatim: task["title"].text).font(.headline)
                    let end = context.state.taskEnd(for: task)
                    let status = end.flatMap { $0.hasIntent ? $0.phase.label : nil } ?? task["lifecycle"].text.words
                    Text("\(task.id) · \(task.mainCheckout ? "Original folder · Legacy" : "Separate workspace") · \(status)")
                    WorkspacePlanSummary(model: context.model, task: task)
                    if !attempt.id.isEmpty {
                        Text("Attempt \(attempt.id) · \(attempt["status"].text.words)\nBase \(attempt["base_revision"].text)").textSelection(.enabled)
                        reservations(task, attempt)
                    }
                    Button("Open task") {
                        guard context.verifySelection() else { return }
                        context.model.openOverview(.inbox, revision: context.state["revision"].text, project: context.project.id, task: task.id)
                    }.desktopAction(.navigation).accessibilityLabel("Open \(task["title"].text) in Tasks")
                }.studioCard()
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
                    Button("Check and retry workspace setup") { resolve(task, record, cancel: false) }
                    Button("Cancel task and workspace setup", role: .destructive) { resolve(task, record, cancel: true) }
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
            context.state.workspaceRetryEffect(for: task, ordinary: "Check the reserved path and base. The service can recreate a missing worktree.")
        context.send(["kind": kind, "task_id": task["id"], "attempt_id": record["attempt_id"],
                      "workspace_id": record["detail"]["workspace_id"], "expected_version": task["version"]],
                     cancel ? "Cancel task and workspace setup" : "Check and retry workspace setup",
                     "\(task["title"].text) · \(task.id)\nAttempt \(record["attempt_id"].text)\nWorkspace \(record["detail"]["workspace_id"].text)\n\(record["detail"]["worktree_path"].text)\nBase \(record["detail"]["base_revision"].text)\n\(effect)",
                     success: { response in
            let result = response["result"]
            let expected: J = cancel ? "workspace_reservation_cancelled" : "workspace_reservation_recovered"
            guard result["entity_kind"] == "workspace", result["entity_id"] == record["detail"]["workspace_id"],
                  result["state"] == expected, result["detail"]["attempt_id"] == record["attempt_id"],
                  result["detail"]["workspace_path"] == record["detail"]["worktree_path"],
                  !cancel || (result["version"].follows(task["version"]) && result["detail"]["worktree_deleted"] == false) else {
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
private struct ProjectChecks: View {
    @Environment(\.studio) private var studio
    let context: ProjectContext
    @State private var additions = ""

    private var setup: J { context.setup }
    private var project: J { context.project }
    private var hasActiveWork: Bool {
        context.tasks.contains {
            let attempt = $0["active_attempt"]
            return attempt["id"].present && !attempt["status"].oneOf("done", "cancelled", "failed")
        }
    }
    private var current: [J] {
        let revision = context.trip["active_config_revision_id"]
        return context.state["trip_checks"].items.filter {
            revision.present && $0["project_id"] == project["id"] && $0["config_revision_id"] == revision
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Label("TRIP tests", systemImage: "checkmark.square").font(.title3.bold())
            Text("The Manager selects tests for each task. Saving a command won’t run it.").foregroundColor(studio.muted)
            if current.isEmpty {
                Text("Add your first test in Project setup before using TRIP.")
                Button("Open setup") { context.model.openProjectSetup() }
            }
            ForEach(current, id: \.id) { check in
                Text(verbatim: check["original_text"].text)
                    .font(studio.code).textSelection(.enabled)
                Text(check["enabled"].checked ? check["category"].text.words.capitalized : "Disabled")
                    .font(.caption).foregroundColor(.secondary)
            }
            if !context.ambiguous, setup["proposal"]["workflow_storage"] == "application",
               setup["proposal_hash"].isDigest, setup["recoveries"].items.isEmpty {
                if hasActiveWork {
                    Text("Finish or cancel active tasks before changing project checks. Use the task page to review a plan or ask for changes.")
                        .foregroundColor(.secondary)
                } else if setup.hasStaleTeamGuides(in: project) {
                    Text("Review project instructions for the current commit before changing tests.")
                    Button("Review in Project setup") { context.model.openProjectSetup() }
                } else if setup["state"] == "activated" {
                    addChecks
                } else if let pending = pendingAdditions {
                    checkUpdate(pending)
                } else {
                    Text("Finish checking the team in Project setup before changing these commands.")
                    Button("Continue setup") { context.model.openProjectSetup() }
                }
            }
        }.protectEdits(context.model, name: "project checks", when: !additions.isEmpty)
    }

    private var savedInstructions: String {
        let saved = setup["proposal"]
        return saved["guidance"].items.isEmpty ? "" : "\n\n" + saved.teamInstructions(in: project)
    }

    private var addChecks: some View {
        let saved = setup["proposal"]
        let commands = additions.components(separatedBy: .newlines).filter { !$0.trimmed.isEmpty }
        let issue = teamCheckIssue(teamCommands(saved["verification"]) + commands)
        return VStack(alignment: .leading, spacing: 8) {
            Divider()
            Text("Add test commands").font(.headline)
            ProjectTestSuggestions(model: context.model, managerCommands: [], text: $additions)
            Text("Enter one trusted command per line. Leave out passwords and tokens.")
            TextEditor(text: $additions).font(studio.code).frame(minHeight: 4 * studio.codeLineHeight)
                .border(Color.secondary.opacity(0.4)).accessibilityLabel("New test commands")
            if !commands.isEmpty, let issue { Text(issue).foregroundColor(studio.colors.warning) }
            Button("Review new tests…") {
                guard issue == nil, !commands.isEmpty else { return }
                var proposal = saved
                proposal["verification"]["focused"] = .array(saved["verification"]["focused"].items + commands.map(J.string))
                context.setupAction(["action": "revise_setup_draft", "setup_operation_id": context.setupID,
                                     "expected_project_version": project["version"], "proposal": proposal],
                                    "Add project checks",
                                    "Keep existing checks and add the commands below. The current team stays available until you activate the changes. No agents or tests will start.\n\n" +
                                    commands.joined(separator: "\n") + savedInstructions, validate: { response in
                    let result = response["result"], detail = result["detail"]
                    return result["version"] == project["version"] && detail["proposal_hash"].isDigest &&
                        result.matchesSetupRevision(context.setupID, projectID: project.id, in: context.state)
                }, success: { _ in additions = "" })
            }.desktopAction(.primary).disabled(commands.isEmpty || issue != nil || context.mutationIssue != nil)
        }
    }

    // This path can finish a checks-only correction. Any change to the team,
    // instructions, earlier commands or permissions belongs to task preparation.
    private var pendingAdditions: [J]? {
        guard setup["supersedes_setup_operation_id"].present,
              let prior = context.state["trip_setups"].items.first(where: {
                  $0["project_id"] == project["id"] && $0["state"] == "activated" &&
                      $0["setup_operation_id"] == setup["supersedes_setup_operation_id"]
              }), !prior.hasStaleTeamGuides(in: project) else { return nil }
        var old = prior["proposal"]
        let before = old["verification"]["focused"].items
        let after = setup["proposal"]["verification"]["focused"].items
        guard after.count > before.count, after.starts(with: before) else { return nil }
        old["verification"]["focused"] = .array(after)
        guard old == setup["proposal"], teamCheckIssue(teamCommands(old["verification"])) == nil else { return nil }
        return Array(after.dropFirst(before.count))
    }

    @ViewBuilder private func checkUpdate(_ additions: [J]) -> some View {
        let commands = additions.map(\.text).joined(separator: "\n")
        Divider()
        Text("Tests waiting for approval").font(.headline)
        Text(verbatim: commands).font(studio.code).textSelection(.enabled)
        if setup["state"] == "draft", setup.canCheckTeam {
            Text("Check whether Argus Prime can reuse the team’s access. No agent will start.")
            Button("Check saved access…") {
                context.setupAction(["action": "authorize_setup_probes", "setup_operation_id": context.setupID,
                                     "proposal_hash": setup["proposal_hash"]],
                                    "Check team access",
                                    "Allow Argus Prime to check saved results and prepare any missing tests. Starting agents requires separate approval.\n\n" + commands)
            }.disabled(context.mutationIssue != nil)
        } else if setup.canCheckTeam, setup["state"].oneOf("preflight_complete", "probing"),
                  setup["probe_status"]["issued_permits"] == 0 ||
                    (setup["state"] == "preflight_complete" && setup["probe_attempt_id"].isNull),
                  setupRoles.allSatisfy({ !setup.receipt($0).isNull }),
                  setup["sessions"].items.allSatisfy({ $0["status"].oneOf("exited", "launch_failed") }) {
            Button("Use these tests…") {
                context.setupAction(["action": "adopt_installation", "project_id": project["id"],
                                     "expected_project_version": project["version"], "configuration": setup["proposal"]],
                                    "Use these tests",
                                    "Add these commands to this project. New TRIP tasks will wait until work access is verified again. No command will run.\n\n" +
                                    commands + savedInstructions,
                                    validate: { response in
                    let result = response["result"]
                    return result["entity_id"] == project["id"] && result["version"].follows(project["version"]) &&
                        result["detail"]["config_revision_id"].present
                })
            }.disabled(context.mutationIssue != nil)
        } else {
            Text("Access has changed. Review the remaining checks in Project setup.")
            Button("Continue setup") { context.model.openProjectSetup() }
        }
    }
}

@MainActor
struct PreparationRecovery: View {
    @Environment(\.studio) private var studio
    private let context: ProjectContext

    init(model: DesktopModel) {
        context = ProjectContext(model)
    }

    private var setup: J { context.setup }
    private var manager: J { setup["manager_control"] }
    private var action: J { manager["next_action"]["action"] }
    private var discovery: Bool { setup["state"] == "discovery" }
    private var canCancel: Bool {
        context.model.canCancelPreparation(setup) && !context.model.refreshing &&
            setup["discovery_status"]["workspace_state"] == "ready" &&
            !setup["sessions"].items.contains { $0["attempt_id"] == setup["discovery_attempt_id"] } &&
            !context.state["active_sessions"].items.contains { $0["attempt_id"] == setup["discovery_attempt_id"] }
    }

    @ViewBuilder var body: some View {
        if context.ambiguous {
            Text("The project changed. Refresh and reopen Project setup before continuing.").foregroundColor(studio.colors.warning)
        } else {
            if let issue = context.mutationIssue {
                Label(issue, systemImage: "exclamationmark.triangle")
            }
        }
        if !context.ambiguous && !setup.isNull {
            ForEach(setup["recoveries"].items.indices, id: \.self) { index in
                let record = setup["recoveries"].items[index]
                CheckRecovery(context: context, setup: setup, record: record).id(record["record_id"].text)
            }
            if setup["recoveries"].items.isEmpty {
                if setup["state"].oneOf("applying", "recovery_required") {
                    InterruptedFileUpdate(context: context).studioCard()
                } else if discovery && canCancel {
                    Text("The test folder is ready. Continue setup or cancel the unused folder.")
                    Button("Cancel unused preparation…", role: .destructive, action: cancel)
                        .disabled(context.mutationIssue != nil)
                } else if discovery && action.oneOf("stop", "retry_stop") {
                    Text("A project check is running. Open the session to review any request before stopping it.")
                    HStack {
                        Button("Open sessions") { context.model.navigate(.sessions) }
                        Button(action == "stop" ? "Stop check…" : "Retry stop…", role: .destructive) {
                            context.setupAction(["action": "stop_setup_manager", "setup_operation_id": context.setupID,
                                                 "expected_project_version": context.project["version"]],
                                                "Stop the project check", "Stop this check. Review the team before starting again.")
                        }.disabled(context.mutationIssue != nil)
                    }
                } else if discovery && action == "waiting" {
                    Text("Waiting for the project check to stop. Refresh before continuing.")
                } else if setup["state"] == "workspace_recovery_required" ||
                            !setup["error"].text.isEmpty || !manager["hold"].isNull {
                    Text("Setup paused. Check the project folder and continue setup.")
                    if !setup["error"].text.isEmpty {
                        StudioDisclosure("Technical details") { Text(verbatim: setup["error"].text).textSelection(.enabled) }
                    }
                }
            }
        }
    }

    private func cancel() {
        guard canCancel else { return }
        context.setupAction(["action": "cancel_setup_preparation", "project_id": context.project["id"],
                             "expected_project_version": context.project["version"], "setup_operation_id": context.setupID,
                             "discovery_attempt_id": setup["discovery_attempt_id"]],
                            "Cancel unused preparation",
                            "Keep all tasks and project files. You can restart setup later. No agent will start.")
    }
}

@MainActor
private struct CheckRecovery: View {
    @Environment(\.studio) private var studio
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
        VStack(alignment: .leading, spacing: studio.gap) {
            Label("Interrupted check · \(record["role"].text.roleTitle)", systemImage: "pause.circle").font(.headline)
            VStack(alignment: .leading, spacing: studio.gap) {
                Text("Session · \(record["session_status"].text.words)")
                StudioDisclosure("Details") {
                    Text("Attempt \(record["attempt_id"].text) · Session \(record["session_id"].text)").textSelection(.enabled)
                }
                if matches {
                    Text("Describe what happened before checking that the agent stopped.")
                    TextEditor(text: $evidence).frame(minHeight: studio.bodySize * 5).border(Color.secondary.opacity(0.4))
                        .accessibilityLabel("Recovery note")
                    Text("Cancelling ends this check and keeps the task.")
                    if evidence.trimmed.isEmpty { Text("Enter what happened before continuing.") }
                    if evidence.utf8.count > 65536 { Text("Shorten this note to 65,536 bytes or fewer.") }
                    HStack {
                        Button("Check whether the agent stopped") { resolve(cancel: false) }
                        Button("Check and cancel test", role: .destructive) { resolve(cancel: true) }
                    }.disabled(evidence.trimmed.isEmpty || evidence.utf8.count > 65536 || context.mutationIssue != nil)
                } else {
                    Text("The exact recovery source is missing. Refresh and review Diagnostics.")
                }
            }
        }.studioCard()
        .protectEdits(context.model, name: "recovery note", when: !evidence.isEmpty)
    }

    private func resolve(cancel: Bool) {
        guard matches, !evidence.trimmed.isEmpty, evidence.utf8.count <= 65536 else { return }
        let effect = cancel ? "Check that the agent stopped and cancel this check. Your task stays saved." :
            "Check that the recorded processes stopped. Resuming requires another decision."
        context.send(["kind": "resolve_recovery", "task_id": record["task_id"], "attempt_id": record["attempt_id"],
                      "recovery_id": record["record_id"], "session_id": record["session_id"], "expected_version": record["task_version"],
                      "decision": cancel ? "cancel" : "confirm_quiescent", "evidence": .string(evidence)],
                     cancel ? "Check and cancel test" : "Check whether the agent stopped",
                     "\(effect)\nSetup \(setup["setup_operation_id"].text)\nTask \(record["task_id"].text) · Attempt \(record["attempt_id"].text)\nSession \(record["session_id"].text)\nRecord \(record["record_id"].text)\n\n\(evidence)",
                     success: { reply in
            let result = reply["result"]
            let states = cancel ? ["recovery_cancelled"] : ["recovery_quiescence_confirmed", "recovery_identity_confirmed_more_pending"]
            guard result["entity_kind"] == "attempt", result["entity_id"] == record["attempt_id"],
                  states.contains(result["state"].text), result["version"].follows(record["task_version"]) else {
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
    @Environment(\.studio) private var studio
    let file: J
    @State private var expanded = false

    var body: some View {
        let path = file["relative_path"].text
        let title = path + (file["preimage_content"].isNull ? " · New file" : " · Replace existing file")
        StudioDisclosure(title, isExpanded: $expanded) {
            if expanded {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Before · \(file["preimage_sha256"].isNull ? "File absent" : file["preimage_sha256"].text)").font(.headline)
                    if !file["preimage_content"].isNull { contents(file["preimage_content"].text, path: path) }
                    Text("After · \(file["source_sha256"].text)").font(.headline)
                    contents(file["content"].text, path: path)
                }.frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
            }
        }
    }

    @ViewBuilder private func contents(_ source: String, path: String) -> some View {
        if path.hasSuffix(".json") {
            if let document = try? JSONDecoder().decode(J.self, from: Data(source.utf8)) {
                Text(verbatim: outline(document, indent: "")).font(studio.code)
            } else {
                Text("This file could not be read as structured settings. Check the file in the repository before continuing.")
            }
        } else {
            Text(verbatim: source).font(studio.code)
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
private struct InterruptedFileUpdate: View {
    @Environment(\.studio) private var studio
    let context: ProjectContext
    private var setup: J { context.setup }
    private var hash: J { setup["proposal_hash"] }
    private var identity: String {
        "Proposal \(hash.text)\nDestination set \(setup["approved_preimages_hash"].text)\nSource set \(setup["final_source_set_hash"].text)"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 9) {
            Label("A project file update stopped early. Review the remaining changes before continuing.", systemImage: "exclamationmark.triangle").foregroundColor(studio.colors.warning)
            ForEach(setup["final_files"].items.indices, id: \.self) { index in
                InstallationFile(file: setup["final_files"].items[index])
            }
            if matchesInstallation(setup) {
                recovery
            } else {
                Text("Argus Prime couldn’t verify these files. Refresh and check Diagnostics.")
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
            Text("Argus Prime is checking which files changed. Refresh and check Diagnostics.")
        }
    }
}

func teamCommands(_ verification: J) -> [String] {
    checkCategories.flatMap { verification[$0].items.map(\.text) }
}

func teamCheckIssue(_ commands: [String]) -> String? {
    if commands.isEmpty { return "Add a command that tests this project. TRIP needs a check to verify the result." }
    if commands.count > 64 { return "Keep up to 64 check commands." }
    if Set(commands).count != commands.count { return "Remove duplicate commands." }
    for command in commands {
        if command.trimmed.isEmpty || command.contains(where: \.isNewline) || command.utf8.contains(0) {
            return "Enter one command per line."
        }
        if command.utf8.count > 8192 { return "Each command can use up to 8 KB." }
    }
    return nil
}

func teamGuidePaths(_ setup: J, guides: [String]? = nil) -> [String]? {
    let instructions = setup["agents_file"]
    guard instructions["error"].isNull, case .bool(let required) = instructions["exists"],
          case .string = instructions["content"] else { return nil }
    var paths: [String]
    if let guides {
        paths = guides
    } else if setup["proposal"].isNull {
        paths = []
    } else {
        guard case .array(let saved) = setup["proposal"]["guidance"] else { return nil }
        paths = saved.map(\.text)
        if !required && setup["proposal"].applicationTeamProposal {
            paths.removeAll { $0 == "AGENTS.md" }
        }
    }
    if required && !paths.contains("AGENTS.md") { paths.insert("AGENTS.md", at: 0) }
    guard required || !paths.contains("AGENTS.md"), paths.allSatisfy(containedGuidePath),
          Set(paths).count == paths.count else { return nil }
    return paths
}

// A missing selection preserves a saved draft. An explicit empty selection removes optional files.
func taskTeamProposal(project: J, setup: J, roles: [String: TicketRole], checks: [String], guides: [String]? = nil) -> J? {
    let name = project["display_name"].text.trimmingCharacters(in: .whitespacesAndNewlines)
    let instructions = setup["agents_file"]
    guard !name.isEmpty, guides != nil || !setup.hasStaleTeamGuides(in: project),
          let paths = teamGuidePaths(setup, guides: guides), paths.count <= 32,
          let manager = roles["manager"], manager.config.completeProfile, teamCheckIssue(checks) == nil else { return nil }

    let prior = setup["proposal"]
    if prior.applicationTeamProposal, setup.canCheckTeam, teamCommands(prior["verification"]) == checks,
       setupRoles.allSatisfy({ TicketRole(setup.selection($0)["profile"]) == roles[$0] }) {
        var retained = J.object(prior.fields.filter { $0.key != "canonical_migration" })
        retained["guidance"] = .array(paths.map(J.string))
        retained["agents_file"]["approved_content"] = instructions["content"]
        return retained
    }

    var proposal: J = [
        "workflow_storage": "application", "project_name": .string(name), "host_manager": manager.config,
        "guidance": .array(paths.map(J.string)),
        "documentation": ["no_change_text": "Explain why documentation stays current when no update is needed."],
        "testing": ["coverage": "moderate"], "observability": ["cmux": "off"],
        "agents_file": ["relative_path": "AGENTS.md", "approved_content": .string(instructions["content"].text)],
        "local_exclude": ["pattern": "/.local/trip-explorer/", "approved": false],
        "verification_contracts": [:]
    ]
    // A later Manager check can return different suggestions. Keep the grouping
    // of commands that have already been reviewed and saved for this project.
    let saved = setup["proposal"]["verification"]
    let suggested = saved.isNull ? setup.receipt("manager")["evidence"]["setup_proposal_summary"]["verification"] : saved
    let groups = Dictionary(grouping: checks) { command in
        checkCategories.first { suggested[$0].items.contains(.string(command)) } ?? "focused"
    }
    for category in checkCategories {
        proposal["verification"][category] = .array((groups[category] ?? []).map(J.string))
    }
    if !saved.isNull, teamCommands(saved) == checks {
        proposal["verification"] = saved
        if let contracts = prior.fields["verification_contracts"] { proposal["verification_contracts"] = contracts }
    }
    for role in setupRoles.dropFirst() {
        guard let choice = roles[role], choice.config.completeProfile else { return nil }
        let adapter = "agentpane_" + choice.provider
        var profile = choice.config
        profile["adapter"] = .string(adapter)
        profile["authority"] = .string(role.setupAuthority)
        profile["session"] = .string(role.setupMode)
        profile["service_tier"] = .null
        proposal["roles"][role]["profile"] = .string(role)
        proposal["profiles"][role] = profile
        proposal["adapters"]["adapters"][adapter] = [
            "provider": .string(choice.provider), "kind": "native-agent",
            "capabilities": ["read_only": true, "workspace_write": true, "resume": true, "fresh_session": true]
        ]
    }
    return proposal
}

extension RuntimeInspection {
    @MainActor
    static func inspect(_ profiles: [J], model: DesktopModel, single: Bool = false) async throws -> RuntimeInspection {
        var selections: [J] = []
        for profile in profiles {
            guard profile.completeProfile else { throw DesktopError.invalid }
            let selection: J = ["provider": profile["provider"], "model": profile["model"], "effort": profile["effort"]]
            if !selections.contains(selection) { selections.append(selection) }
        }
        guard !selections.isEmpty else { throw DesktopError.invalid }
        let preview = try await inspectSelections(selections, model: model, trip: !single)
        var status = J.null
        if !single && selections.contains(where: { $0["provider"] == "agy" }) {
            status = try await model.read("/api/providers/agy/installation")
            try Task.checkCancellation()
        }
        return RuntimeInspection(preview: preview, agyStatus: status)
    }

    func writerIssue(_ profile: J) throws -> String? {
        guard let tool = preview["installations"].items.first, tool["provider"] == profile["provider"],
              let check = preview["checks"].items.first, check.matches(profile, "provider", "model", "effort")
        else { throw DesktopError.invalid }
        return try writerProbeIssue(tool, check: check)
    }

    var writerAccessIssue: String? {
        taskAccessProfileIssue(preview["installations"].items.first ?? .null, single: true)
    }

    @MainActor
    static func authorizationIssue(_ admission: J, model: DesktopModel, fullAccess: Bool) async throws -> String? {
        let probes = admission["probes"].items
        let requested = probes.filter { ["pending_approval", "authorized"].contains($0["state"].text) }
        guard !requested.isEmpty, admission["fresh_call_count"].number == Int64(requested.count),
              Set(probes.map { $0["role"].text }).count == probes.count,
              probes.allSatisfy({ setupRoles.contains($0["role"].text) && $0["profile"].completeProfile &&
                  !$0["executable_version"].text.trimmed.isEmpty &&
                  ["pending_approval", "authorized", "current"].contains($0["state"].text) }) else {
            return "The task checks changed. Refresh and reopen the task."
        }
        let local = try await inspect(probes.map { $0["profile"] }, model: model)
        for probe in probes {
            let role = probe["role"].text
            if let issue = local.issue(probe["profile"], role: role, expectedVersion: probe["executable_version"].text,
                                       fullAccess: fullAccess) {
                return role.roleTitle + " · " + issue
            }
        }
        return nil
    }
}
