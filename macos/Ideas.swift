import SwiftUI

extension DesktopForm.Scope {
    static func ideas(_ identity: DesktopIdentity) -> Self {
        Self(identity: identity, kind: .idea, projectID: "", repository: "", path: "", baseRevision: "",
             projectVersion: 0, taskID: "", taskVersion: nil, setupID: "", setupRevision: "")
    }
}

extension DesktopForm {
    func containsIdea(_ id: String) -> Bool {
        scope.kind == .idea && fields["rows"].items.contains { $0.id.caseInsensitiveCompare(id) == .orderedSame }
    }
}

enum IdeaAction {
    case save, convert, queue, reviewAccess, reviewFullAccess, start
}

extension J {
    var draftTitle: String { self["title"].text.trimmingCharacters(in: .whitespacesAndNewlines) }

    var finishLine: String {
        self["description"].present ? self["description"].text : draftTitle
    }

    static func validDraftContent(description: String, criteria: [String]) -> Bool {
        guard description.utf8.count <= 16_384, criteria.count <= 32 else { return false }
        return criteria.allSatisfy { line in
            !line.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
                (line.utf8.count <= 2_000 || (criteria.count == 1 && line.utf8.elementsEqual(description.utf8)))
        }
    }

    var hasValidDraftContent: Bool {
        guard case .string(let description) = self["description"],
              case .array(let criteria) = self["acceptance_criteria"] else { return false }
        return Self.validDraftContent(description: description, criteria: criteria.map(\.text))
    }

    func editedCriteria(_ text: String, title: String, description: String, single: Bool) -> [String] {
        let blank = text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        if single && blank {
            let request: J = ["title": .string(title), "description": .string(description)]
            return [request.finishLine]
        }
        // A saved result can contain newlines. Preserve the service's item boundaries until edited.
        let saved = self["acceptance_criteria"].items.map(\.text)
        if text.utf8.elementsEqual(saved.joined(separator: "\n").utf8) { return saved }
        if !blank && text.utf8.elementsEqual(description.utf8) { return [description] }
        return text.components(separatedBy: .newlines).filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    }

    // The service omits the default workspace. Explicit null is invalid.
    private var ideaWorkspace: J { fields["workspace_mode"] ?? "isolated_worktree" }

    var ideaSelection: J {
        guard !isNull, validIdeaSelection else { return self }
        var value: J = ["family": self["family"], "workspace_mode": ideaWorkspace]
        if self["allow_parallel"].flag { value["allow_parallel"] = true }
        if self["family"] == "single_agent" {
            value["execution_config_revision_id"] = self["execution_config_revision_id"]
            value["profile_revision_id"] = self["profile_revision_id"]
            value["check_ids"] = fields["check_ids"] ?? []
        } else if !self["trip_team"].isNull {
            var team: J = [:]
            if let roles = self["trip_team"].fields["roles"] { team["roles"] = roles }
            if !self["trip_team"]["preset"].isNull { team["preset"] = self["trip_team"]["preset"] }
            value["trip_team"] = team
        }
        return value
    }

    var validIdeaSelection: Bool {
        if isNull { return true }
        let keys: Set<String> = ["family", "workspace_mode", "allow_parallel", "execution_config_revision_id",
                                 "profile_revision_id", "reviewer_profile_revision_id", "check_ids", "trip_team"]
        guard keys.isSuperset(of: fields.keys), ideaWorkspace.oneOf("isolated_worktree", "main_checkout"),
              fields["allow_parallel"] == nil || self["allow_parallel"] == true || self["allow_parallel"] == false,
              !self["allow_parallel"].flag || ideaWorkspace == "isolated_worktree",
              self["reviewer_profile_revision_id"].isNull else { return false }
        if self["family"] == "single_agent" {
            let configuration = self["execution_config_revision_id"], profile = self["profile_revision_id"]
            guard self["trip_team"].isNull, configuration.isNull || configuration.present,
                  profile.isNull || profile.present,
                  fields["check_ids"] != nil || configuration.isNull || profile.isNull,
                  case .array(let checks) = fields["check_ids"] ?? [],
                  checks.isEmpty || configuration.present else { return false }
            return checks.count <= 32 && checks.allSatisfy(\.present) && Set(checks.map(\.text)).count == checks.count
        }
        guard self["family"] == "trip", self["execution_config_revision_id"].isNull,
              self["profile_revision_id"].isNull, fields["check_ids"] == nil || self["check_ids"] == [] else { return false }
        let team = self["trip_team"], preset = team["preset"]
        if team.isNull { return true }
        guard case .object = team, team.fields.keys.allSatisfy({ $0 == "roles" || $0 == "preset" }),
              case .object(let roles) = team.fields["roles"] ?? [:],
              roles.allSatisfy({ role, config in
                  guard RunRole.tripOrder.contains(role) else { return false }
                  if config.isNull { return true }
                  guard case .object(let fields) = config else { return false }
                  return fields.allSatisfy { key, value in
                      ["provider", "model", "effort"].contains(key) && (value.isNull || value.isString)
                  }
              }) else { return false }
        return preset.isNull || (preset.fields.count == 3 && UUID(uuidString: preset.id) != nil &&
            preset["name"].present && preset["name"].text.unicodeScalars.count <= 100 &&
            (1...Int64(UInt32.max)).contains(preset["revision"].number ?? 0))
    }

    func validIdea(input: Bool) -> Bool {
        let key = input ? "expected_version" : "version"
        guard UUID(uuidString: id) != nil, let version = self[key].number, version >= (input ? 0 : 1),
              !input || version < Int64.max, self["priority"].number != nil, !draftTitle.isEmpty,
              draftTitle.unicodeScalars.count <= 200, hasValidDraftContent,
              fields["project_id"] != nil, self["project_id"].isNull || self["project_id"].present,
              fields["selection"] != nil, self["selection"].validIdeaSelection else { return false }
        return !input || (fields.count == 8 && self["selection"] == self["selection"].ideaSelection)
    }

    private func matchesIdeaContent(_ input: J) -> Bool {
        guard matches(input, "project_id", "priority"), hasValidDraftContent, input.hasValidDraftContent,
              self["title"].text.utf8.elementsEqual(input.draftTitle.utf8),
              self["description"].text.utf8.elementsEqual(input["description"].text.utf8) else { return false }
        let submitted = input["acceptance_criteria"].items
        let expected = submitted.isEmpty && input["selection"]["family"] == "single_agent"
            ? [J.string(input.finishLine)] : submitted
        return self["acceptance_criteria"].items.elementsEqual(expected) { $0.text.utf8.elementsEqual($1.text.utf8) }
    }

    func matchesSavedIdea(_ input: J) -> Bool {
        validIdea(input: false) && input.validIdea(input: true) && self["id"] == input["id"] &&
            self["version"].follows(input["expected_version"]) && matchesIdeaContent(input) &&
            self["selection"].ideaSelection == input["selection"]
    }

    func matchesConvertedIdea(_ idea: J) -> Bool {
        let selection = idea["selection"].ideaSelection, workflow = self["workflow"]
        guard !selection.isNull, idea["selection"].validIdeaSelection,
              matchesIdeaContent(idea),
              self["workspace_mode"] == selection["workspace_mode"], self["lifecycle"] == "backlog",
              self["archived"] == false, fields["active_attempt"] == J.null,
              !self["task_access"]["state"].oneOf("active", "blocked"), self["task_access"]["grant_id"].isNull,
              !workflow["checkout_authorized"].flag, !workflow["agent_check"].flag,
              workflow["allow_parallel"].flag == selection["allow_parallel"].flag else { return false }
        if selection["family"] == "single_agent" {
            return selection.has("execution_config_revision_id", "profile_revision_id") &&
                workflow.matches(selection, "family", "execution_config_revision_id", "profile_revision_id", "check_ids")
        }
        let team = selection["trip_team"]
        guard (workflow.isNull || workflow["family"] == "trip"),
              self["role_overrides"]["_preset"] == team["preset"],
              let roles = TeamPreset.choices(team["roles"]) else { return false }
        return RunRole.tripOrder.allSatisfy { TicketRole(setting($0)["config"]) == roles[$0] }
    }

    func ideaChoiceIssue(in state: J) -> String? {
        let owner = state.row("projects", self["project_id"].text)
        guard !owner.isNull, !owner["archived"].flag else { return "Choose an active project to create a task." }
        guard owner.has("repository_identity", "base_revision"), owner["repository_path"].text.hasPrefix("/"),
              owner["repository_path"] != "/", owner["version"].number != nil,
              owner["queue_paused"] == true || owner["queue_paused"] == false else {
            return "Review the project folder and settings before creating a task."
        }
        let execution = state.workflowForProject(owner.id)
        let choice = self["selection"].ideaSelection
        guard !choice.isNull, self["selection"].validIdeaSelection else { return "Choose an agent or team in Run with." }
        guard choice["workspace_mode"] == "isolated_worktree" else { return "Choose a separate workspace for this idea." }
        if choice["family"] == "single_agent" {
            guard choice.has("execution_config_revision_id", "profile_revision_id"),
                  WriterScope.validatedExecution(state, projectID: owner.id) != nil,
                  execution["admissions"].items.filter({
                      $0["state"] == "activated" && $0.matches(choice, "profile_revision_id", "execution_config_revision_id")
                  }).count == 1 else { return "Choose a current agent or recheck it in Project setup." }
            let workflow = TicketWorkflow(task: ["workflow": choice], execution: execution)
            return workflow.issue(execution)
        }
        let trip = owner["trip"]
        guard execution.tripReady, !state.activeTripSetup(for: owner).isNull,
              trip["active_config_revision_id"].present, trip["configuration"]["id"] == trip["active_config_revision_id"],
              owner["settings"]["trip_config_revision_id"] == trip["active_config_revision_id"],
              TeamPreset.choices(choice["trip_team"]["roles"]) != nil else {
            return "Review the six roles and finish TRIP setup for this project."
        }
        return nil
    }

    func ideaProjectReview(_ id: String) -> J {
        let project = row("projects", id)
        let setup = activeTripSetup(for: project)
        return [project["id"], project["version"], project["repository_identity"], project["repository_path"],
                project["base_revision"], project["settings"], project["archived"], project["queue_paused"],
                project["trip"], setup["setup_operation_id"], setup["proposal_hash"], setup["selected_profiles"],
                workflowForProject(id), .array(self["check_suites"].items.filter { $0["project_id"].text == id })]
    }
}

extension DesktopRequest {
    var ideaCommand: J? {
        guard path == "/api/operation", kind == "workflow", let command = body?["command"],
              command["kind"].oneOf("save_ideas", "convert_idea", "convert_chat_idea", "delete_idea") else { return nil }
        return command
    }

    func linkedEditSource(in state: J) -> J? {
        guard let command = ideaCommand, command["kind"].oneOf("save_ideas", "delete_idea") else { return nil }
        let id = command["ideas"].items.first?.id ?? command["idea_id"].text
        return state.planOrigin(idea: id).fields["source"]
    }

    var validIdeaCommand: Bool {
        guard let command = ideaCommand, body?.fields.count == 2, UUID(uuidString: operationID) != nil else { return false }
        if command["kind"] == "save_ideas" {
            let entries = command["ideas"].items
            return command.fields.count == 3 && (1...100).contains(entries.count) &&
                entries.allSatisfy { $0.validIdea(input: true) } &&
                Set(entries.compactMap { UUID(uuidString: $0.id) }).count == entries.count
        }
        guard let version = command["expected_version"].number else { return false }
        let branch = command.fields["starting_branch"]
        if command["kind"] == "convert_chat_idea" {
            return command.fields.count == (branch == nil ? 7 : 8) && (branch == nil || command["starting_branch"].validStartingBranch) &&
                command["operation_id"].planUUID && command["idea_id"].planUUID && command["source"].validPlanSource &&
                (command["project_version"].number ?? 0) > 0 && version > 0 && version < Int64.max &&
                command.fields["prerequisite"] != nil && (command["prerequisite"].isNull || command["prerequisite"].validPlanPin)
        }
        return (branch == nil || (command["kind"] == "convert_idea" && command["starting_branch"].validStartingBranch)) &&
            command.fields.count == (branch == nil ? 4 : 5) && UUID(uuidString: command["idea_id"].text) != nil &&
            version > 0 && version < Int64.max
    }

    func ideaReview(in state: J, projectID: String) -> [J]? {
        guard let command = ideaCommand, validIdeaCommand, case .array = state["ideas"] else { return nil }
        let saving = command["kind"] == "save_ideas"
        let entries = saving ? command["ideas"].items : [command]
        var pins = [command]
        var projects = Set<String>()
        for entry in entries {
            if saving && entry["selection"].mainCheckout { return nil }
            let id = saving ? entry.id : entry["idea_id"].text
            let saved = state.ideaRow(id), origin = state.planOrigin(idea: id)
            if saved.isNull {
                guard saving, entry["expected_version"] == 0 else { return nil }
            } else {
                guard saved.validIdea(input: false), entry["expected_version"] == saved["version"] else { return nil }
            }
            if !saving && saved["project_id"].text != projectID { return nil }
            if !saved.isNull && state.invalidPlanOrigins { return nil }
            if !origin.isNull {
                guard entries.count == 1, !saved.isNull, origin["task_id"].isNull,
                      command["kind"] != "convert_idea", !saving || entry["project_id"] == saved["project_id"],
                      !WorkspaceIndex(state).restoreHeld else { return nil }
                pins.append(origin)
            }
            if command["kind"] == "convert_chat_idea" {
                let pin = command["prerequisite"], task = state.row("tasks", pin["task_id"].text)
                guard origin["source"] == command["source"], command["project_version"] == state.row("projects", projectID)["version"],
                      pin.isNull || (task["version"] == pin["version"] && task["project_id"].text == projectID &&
                        !task["archived"].flag && !state.endBlocksWork(task) && task["lifecycle"] != "cancelled")
                else { return nil }
            }
            if command["kind"].oneOf("convert_idea", "convert_chat_idea") {
                guard saved.ideaChoiceIssue(in: state) == nil, command["starting_branch"].validStartingBranch else { return nil }
            }
            if saving && entry["project_id"].present {
                let project = state.row("projects", entry["project_id"].text)
                guard !project.isNull, !project["archived"].flag else { return nil }
                projects.insert(project.id)
            }
            if saved["project_id"].present { projects.insert(saved["project_id"].text) }
            var reviewed = saved
            if !saved.isNull { reviewed["selection"] = saved["selection"].ideaSelection }
            pins.append(reviewed)
        }
        return pins + projects.sorted().map { state.ideaProjectReview($0) }
    }

    func ideaOutcomeVisible(in state: J) -> Bool {
        guard let command = ideaCommand, case .array = state["ideas"] else { return false }
        if command["kind"] == "save_ideas" {
            return command["ideas"].items.allSatisfy { state.ideaRow($0.id).matchesSavedIdea($0) }
        }
        return state.ideaRow(command["idea_id"].text).isNull
    }
}

// Local rows retain unchecked lines and incomplete text. Only selected, validated rows go on the wire.
extension J {
    static func ideaEdit(_ saved: J = .null, projectID: String = "", copy: Bool = false) -> J {
        let fresh = saved.isNull || copy
        return ["id": fresh ? .string(UUID().uuidString) : saved["id"],
                "expected_version": fresh ? 0 : saved["version"],
                "project_id": saved.isNull ? (projectID.isEmpty ? .null : .string(projectID)) : saved["project_id"],
                "title": .string(saved["title"].text), "description": .string(saved["description"].text),
                "criteria": .array(saved["acceptance_criteria"].items),
                "priority": saved.isNull ? 0 : saved["priority"], "selection": saved["selection"].ideaSelection, "selected": true]
    }

    var ideaInput: J {
        let lines = self["criteria"].items.filter(\.present)
        return ["id": self["id"], "expected_version": self["expected_version"], "project_id": self["project_id"],
                "title": self["title"], "description": self["description"], "priority": self["priority"],
                "acceptance_criteria": .array(lines), "selection": self["selection"].ideaSelection]
    }

    var ideaCriteria: String { self["criteria"].items.map(\.text).joined(separator: "\n") }

    var selectedIdeas: [J] { self["rows"].items.filter { $0["selected"].flag }.map(\.ideaInput) }

    func unchangedIdea(in state: J) -> J? {
        guard self["rows"].items.count == 1, let row = self["rows"].items.first,
              row["expected_version"] != 0 else { return nil }
        let saved = state.ideaRow(row.id)
        var content = row.fields
        content["startingBranch"] = nil
        return !saved.isNull && J.object(content) == J.ideaEdit(saved) ? saved : nil
    }

    var validIdeaForm: Bool {
        if case .string = self["paste"] {
            return fields.count == 2 && fields["project_id"] != nil &&
                (self["project_id"].isNull || self["project_id"].present)
        }
        let rows = self["rows"].items
        guard fields.count == 1, (1...100).contains(rows.count),
              Set(rows.compactMap { UUID(uuidString: $0.id) }).count == rows.count else { return false }
        return rows.allSatisfy { row in
            let branch = row.fields["startingBranch"]
            guard row.fields.count == (branch == nil ? 9 : 10),
                  branch == nil || (rows.count == 1 && row["project_id"].present && row["startingBranch"].validStartingBranch),
                  case .string = row["title"], case .string = row["description"],
                  case .array(let lines) = row["criteria"], lines.allSatisfy(\.isString),
                  let version = row["expected_version"].number, version >= 0,
                  row["priority"].number != nil, row["selected"] == true || row["selected"] == false,
                  row.fields["project_id"] != nil, row["project_id"].isNull || row["project_id"].present,
                  row.fields["selection"] != nil, row["selection"].validIdeaSelection else { return false }
            return rows.count == 1 || version == 0
        }
    }
}

@MainActor
extension DesktopModel {
    func quickAdd(paste: Bool = false) {
        let project = state.row("projects", visibleProjectID)
        let owner = project["archived"].flag ? "" : project.id
        openIdea(paste ? ["paste": "", "project_id": owner.isEmpty ? .null : .string(owner)]
                       : ["rows": [.ideaEdit(projectID: owner)]], newRow: !paste)
    }

    func saveIdeas(_ form: DesktopForm, action: IdeaAction, review: String, origin: DesktopBinding,
                   plan: PlanIdeaCheck? = nil, choices: TaskChoices? = nil) {
        let items = form.fields.selectedIdeas
        guard origin == binding, editingIdea == form, let first = items.first,
              items.allSatisfy({ $0.validIdea(input: true) && !$0["selection"].mainCheckout }),
              action == .save || (items.count == 1 && first.ideaChoiceIssue(in: state) == nil),
              action == .save || action == .convert || preparation == nil
        else { showError(DesktopError.stale.localizedDescription); return }
        let project = first["project_id"].text
        let link = state.planOrigin(idea: first.id)
        var conversion: J = .null
        if !link.isNull {
            guard items.count == 1, first["project_id"] == link["source"]["thread"]["project_id"],
                  visibleProjectID.isEmpty || visibleProjectID == project, planClient != nil, !workspaceIndex.restoreHeld,
                  action == .save || action == .convert else { showError(DesktopError.stale.localizedDescription); return }
            if action == .convert {
                guard let checked = plan?.conversion(for: first, model: self) else {
                    showError("Review the linked draft and its prerequisite again.")
                    return
                }
                conversion = checked
            }
        } else if plan != nil || (first["expected_version"] != 0 && state.invalidPlanOrigins) {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        let branch = action == .save ? nil : form.fields["rows"].items.first?["startingBranch"]
        guard action == .save || branch?.validStartingBranch == true else {
            showError("Choose an available starting branch before creating this task.")
            return
        }
        let pins = state.ideaProjectReview(project)
        if action != .save, let saved = form.fields.unchangedIdea(in: state) {
            closeIdea(form.id, converting: true)
            guard editingIdeaID == nil else { return }
            convertIdea(saved, action: action, review: review, pins: pins, branch: branch, conversion: conversion, choices: choices)
            return
        }
        let command: J = ["kind": "save_ideas", "ideas": .array(items)]
        let title = items.count == 1 ? "Save idea" : "Save \(items.count) ideas"
        let names = items.map { $0["title"].text }.joined(separator: "\n")
        submitIdea(command, title: title, detail: names + "\nSaving leaves work unstarted.", form: form) { [weak self] _ in
            guard let self else { return }
            if !link.isNull {
                guard self.page == .board, self.visibleProjectID.isEmpty || self.visibleProjectID == project,
                      self.state.planOrigin(idea: first.id) == link else { return }
            }
            self.ticketFilters.draftSearch = ""
            if !self.workspaceProjectID.isEmpty && self.workspaceProjectID != project {
                self.filterWorkspace(project, section: .ideas)
            }
            guard action != .save else { return }
            let saved = self.state.ideaRow(first.id)
            guard saved.matchesSavedIdea(first), pins == self.state.ideaProjectReview(project),
                  link == self.state.planOrigin(idea: first.id), link.isNull || action == .convert,
                  saved.ideaChoiceIssue(in: self.state) == nil, self.quickAddBlock == nil else {
                self.showError("Idea saved. Review the current project and Run with choices before creating a task.")
                return
            }
            self.convertIdea(saved, action: action, review: review, pins: pins, branch: branch, conversion: conversion, choices: choices)
        }
    }

    private func convertIdea(_ saved: J, action: IdeaAction, review: String, pins: J, branch: J?, conversion: J,
                             choices: TaskChoices?) {
        let project = saved["project_id"].text
        let link = state.planOrigin(idea: saved.id)
        guard saved.ideaChoiceIssue(in: state) == nil, let branch, branch.validStartingBranch,
              !state.invalidPlanOrigins, link.isNull == conversion.isNull,
              link.isNull || (action == .convert && link["source"] == conversion["source"] &&
                conversion["project_version"] == state.row("projects", project)["version"]) else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        var convert: J = conversion.isNull ? ["kind": "convert_idea"] : conversion
        convert["idea_id"] = saved["id"]
        convert["expected_version"] = saved["version"]
        convert["starting_branch"] = branch
        submitIdea(convert, title: "Create task draft", detail: saved["title"].text + "\n" + review) { [weak self] response in
            guard let self else { return }
            let result = response["result"]
            let created = self.state.row("tasks", result["entity_id"].text)
            if !link.isNull {
                guard action == .convert, self.page == .board, self.visibleProjectID.isEmpty || self.visibleProjectID == project,
                      self.state.planOrigin(task: created.id)["source"] == link["source"] else { return }
            }
            guard created["version"] == result["version"], created.isolatedTask, created.matchesConvertedIdea(saved),
                  branch.sameBranch(self.state.workspacePlan(for: created)["branch"]) else {
                self.showError("Review the converted task in Drafts. Nothing else was requested.")
                return
            }
            self.openOverview(link.isNull ? .inbox : .tickets, revision: self.state["revision"].text,
                              project: project, task: created.id)
            guard link.isNull, conversion.isNull, action != .convert || choices != nil, !self.state.invalidPlanOrigins,
                  self.state.planOrigin(task: created.id).isNull else { return }
            guard self.page == .inbox, self.task == created, self.projectID == project,
                  self.state.ideaProjectReview(project) == pins, self.quickAddBlock == nil else {
                self.showError("Task saved in Drafts. Review the current settings before starting or queuing it.")
                return
            }
            switch action {
            case .start:
                if let issue = created.startIssue(in: self.state, project: self.project) {
                    self.showError("Saved in Drafts. " + issue)
                } else {
                    self.submitTaskStart(.start, detail: review + "\n" + self.state.workspacePlan(for: created).workspaceRunSummary)
                }
            case .queue: self.beginTaskPreparation()
            case .reviewFullAccess: self.beginTaskPreparation(fullAccess: true)
            case .reviewAccess:
                guard let choices else { self.showError(DesktopError.stale.localizedDescription); return }
                self.beginTaskPreparation(choices: choices)
            case .convert:
                if let choices { self.saveTaskChoices(choices) }
            case .save: break
            }
        }
        if !busy && pending == nil { keepConversionChoice(convert) }
    }

    // Saving the idea and converting it are separate requests. Only the second carries the branch.
    func keepConversionChoice(_ command: J) {
        let saved = state.ideaRow(command["idea_id"].text)
        guard command["kind"].oneOf("convert_idea", "convert_chat_idea"), command["starting_branch"].validStartingBranch,
              saved["version"] == command["expected_version"], saved.validIdea(input: false),
              saved["selection"].ideaSelection["workspace_mode"] == "isolated_worktree",
              !busy, !readOnly, pending == nil, editingIdeaID == nil, formsAvailable, storageAvailable,
              !ideaForms.contains(where: { $0.containsIdea(saved.id) }) else { return }
        var row = J.ideaEdit(saved)
        row["startingBranch"] = command["starting_branch"]
        let fields: J = ["rows": [row]]
        guard fields.validIdeaForm, let local = makeForm(.idea) else { return }
        saveForm(local, fields: fields)
    }
}

private extension DesktopForm {
    var ideaTitle: String {
        if let row = fields["rows"].items.first(where: { !$0.draftTitle.isEmpty }) { return row.draftTitle }
        if let line = fields["paste"].text.split(whereSeparator: \.isNewline)
            .first(where: { !$0.trimmingCharacters(in: .whitespaces).isEmpty }) {
            return line.trimmingCharacters(in: .whitespaces)
        }
        return fields["paste"].isNull ? "Unfinished idea" : "Pasted list"
    }
}

@MainActor
struct IdeaList: View {
    private enum Source: String, CaseIterable {
        case all = "All ideas and drafts", local = "Unsent on this Mac", saved = "Saved ideas", drafts = "Project drafts"
    }

    private enum Selection: Hashable {
        case local(UUID), saved(String), draft(String)
    }

    @ObservedObject var model: DesktopModel
    let projects: [J]
    let drafts: [String: Int]
    @Environment(\.studio) private var studio
    @FocusState private var searching: Bool
    @State private var source = Source.all
    @State private var selected: Selection?

    private var query: String { model.ticketFilters.draftSearch.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var editing: Bool { model.editingIdeaID != nil }

    private func projectName(_ row: J) -> String {
        if row["project_id"].isNull { return "No project" }
        let project = model.state.row("projects", row["project_id"].text)
        return project.isNull ? "Project unavailable" : project["display_name"].text
    }

    private func matches(_ row: J) -> Bool {
        let scope = model.workspaceProjectID
        guard scope.isEmpty || row["project_id"].text == scope else { return false }
        return query.isEmpty || [row["title"].text, row["description"].text, row["paste"].text, projectName(row)]
            .contains { $0.localizedCaseInsensitiveContains(query) }
    }

    var body: some View {
        let forms = model.ideaForms.filter { form in
            if form.id == model.editingIdeaID { return true }
            guard source == .all || source == .local else { return false }
            return form.fields["paste"].isNull ? form.fields["rows"].items.contains(where: matches) : matches(form.fields)
        }
        let ideas = model.state["ideas"].items.filter { (source == .all || source == .saved) && matches($0) }
        let linkedIDs = Set(model.state["chat_plan_origins"].items.map { $0["idea_id"].text.lowercased() })
        let tickets = model.workspaceTickets.filter {
            (source == .all || source == .drafts) && $0.task["lifecycle"] == "backlog" && $0.matches(query)
        }
        let localProjects = projects.filter {
            source != .saved && (drafts[$0.id] ?? 0) > 0 &&
                (query.isEmpty || $0["display_name"].text.localizedCaseInsensitiveContains(query))
        }
        let revision = model.state["revision"].text
        let empty = forms.isEmpty && ideas.isEmpty && tickets.isEmpty && localProjects.isEmpty
        TaskListSplit(editing: editing) {
            tools
            if !forms.isEmpty {
                heading(.local, forms.count)
                ForEach(Array(forms.enumerated()), id: \.element.id) { index, form in
                    let rows = form.fields["rows"].items
                    let name = projectName(rows.first ?? form.fields)
                    let priority = rows.count == 1 ? " · " + rows[0].prioritySummary : ""
                    row(.local(form.id), form.ideaTitle, "\(index + 1) · \(localStatus(form)) · \(name)" + priority)
                }
            }
            if !ideas.isEmpty {
                heading(.saved, ideas.count)
                ForEach(ideas, id: \.id) { idea in
                    let source = linkedIDs.contains(idea.id.lowercased()) ? " · Chat plan" : ""
                    row(.saved(idea.id), idea["title"].text, projectName(idea) + " · " + idea.prioritySummary + source)
                }
            }
            if !tickets.isEmpty {
                heading(.drafts, tickets.count)
                ForEach(tickets) { ticket in
                    row(.draft(ticket.id), ticket.task["title"].text,
                        projectName(ticket.task) + " · " + ticket.teamLabel + " · " + ticket.task.prioritySummary)
                }
            }
            if empty {
                Text(query.isEmpty && source == .all ? "No ideas or project drafts here." : "No matching ideas or drafts.")
                    .foregroundColor(studio.muted)
            }
            if !editing {
                LocalDraftLinks(model: model, projects: localProjects, revision: revision, drafts: drafts)
                if projects.isEmpty {
                    Button("Add project…") { model.addProject() }.disabled(model.pending != nil)
                } else if !model.canCreateHere {
                    Button("Project settings") {
                        model.openOverview(.projects, revision: revision, project: model.workspaceProjectID)
                    }.desktopAction(.navigation)
                }
            }
        } detail: {
            if let form = model.editingIdea {
                IdeaEditor(model: model, form: form).id(form.id)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        if case .local(let id)? = selected, let form = forms.first(where: { $0.id == id }) {
                            localDetail(form)
                        } else if case .saved(let id)? = selected, let idea = ideas.first(where: { $0.id == id }) {
                            savedDetail(idea)
                        } else if case .draft(let id)? = selected, let ticket = tickets.first(where: { $0.id == id }) {
                            draftDetail(ticket, revision: revision)
                        } else if empty && (!query.isEmpty || source != .all) {
                            Text("No matches").font(studio.title)
                            Button("Clear search and filters") {
                                model.ticketFilters.draftSearch = ""
                                source = .all
                            }.desktopAction(.secondary)
                        } else {
                            Text(empty ? "Capture an idea" : "Choose an idea or draft").font(studio.title)
                            Text("Use Quick add or paste a list. Save for later keeps ideas here, with or without a project. Nothing starts.")
                                .foregroundColor(studio.muted)
                        }
                    }.padding(studio.inset).frame(maxWidth: .infinity, alignment: .leading)
                }.id(selected)
            }
        }
        .onChange(of: model.editingIdeaID) { _ in selected = nil }
        .onChange(of: query) { _ in selected = nil }
        .onChange(of: source) { _ in selected = nil }
    }

    @ViewBuilder private var tools: some View {
        Text("Ideas").font(studio.title).accessibilityAddTraits(.isHeader)
        if editing {
            Text("Choose Finish later to keep your edits on this Mac and switch ideas.").foregroundColor(studio.muted)
        } else {
            HStack {
                TextField("Find ideas and drafts", text: $model.ticketFilters.draftSearch)
                    .textFieldStyle(.roundedBorder).desktopFind($searching)
                if !query.isEmpty {
                    Button("Clear") { model.ticketFilters.draftSearch = "" }.desktopAction(.navigation)
                }
            }
            Picker("Show", selection: $source) {
                ForEach(Source.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }
            HStack {
                Button("Quick add") { model.quickAdd() }.desktopAction(.secondary)
                Button("Paste a list") { model.quickAdd(paste: true) }.desktopAction(.navigation)
            }.disabled(model.quickAddBlock != nil)
            if let issue = model.quickAddBlock { Text(verbatim: issue).foregroundColor(studio.muted) }
            if !model.formsAvailable { Button("Refresh local drafts") { model.refresh() } }
        }
    }

    private func heading(_ group: Source, _ count: Int) -> some View {
        Text("\(group.rawValue)  \(count)").font(studio.body.weight(.semibold)).foregroundColor(studio.muted)
            .padding(.top, studio.gap).accessibilityAddTraits(.isHeader)
    }

    private func localStatus(_ form: DesktopForm) -> String {
        let count = form.fields["rows"].items.count
        if form.id == model.editingIdeaID { return "Editing" }
        switch model.formStatus(form) {
        case .failed: return "Couldn’t save locally"
        case .uncertain: return "Check request status"
        case .stale: return "Older selection"
        case .unsaved, .saving, .saved:
            if count == 0 { return "Pasted list" }
            return count == 1 ? "Unsent" : "\(count) ideas"
        }
    }

    private func row(_ key: Selection, _ title: String, _ subtitle: String) -> some View {
        let active = model.editingIdeaID.map(Selection.local) ?? selected
        return TaskListRow(title: title, subtitle: subtitle, selected: key == active) {
            guard !editing else { return }
            selected = key
        }.disabled(editing || !model.terminalOwner.isEmpty)
    }

    @ViewBuilder private func localDetail(_ form: DesktopForm) -> some View {
        let origin = model.binding
        Text(verbatim: form.ideaTitle).font(studio.title).accessibilityAddTraits(.isHeader)
        DesktopFormNotice(model: model, form: form)
        HStack {
            Button("Resume") {
                guard selected == .local(form.id), origin == model.binding else {
                    model.showError(DesktopError.stale.localizedDescription)
                    return
                }
                model.openIdea(form.fields, resuming: form)
            }.desktopAction(.primary).disabled(model.quickAddBlock != nil).accessibilityLabel("Resume \(form.ideaTitle)")
            Button("Discard…", role: .destructive) {
                guard selected == .local(form.id), origin == model.binding, model.ideaForms.contains(form), !editing else {
                    model.showError(DesktopError.stale.localizedDescription)
                    return
                }
                _ = model.discardForm(form)
            }.disabled(model.pending != nil || model.busy || model.readOnly).accessibilityLabel("Discard \(form.ideaTitle)")
        }
        if !form.fields["paste"].isNull {
            Text(verbatim: form.fields["paste"].text).textSelection(.enabled)
        }
        let rows = form.fields["rows"].items
        ForEach(rows, id: \.id) { row in
            if rows.count > 1 { Text(verbatim: row["title"].text).font(studio.body.weight(.semibold)) }
            if !row["selected"].flag { Text("Unchecked · Stays on this Mac").foregroundColor(studio.muted) }
            if row["startingBranch"].present && row["selection"]["workspace_mode"] == "isolated_worktree" {
                Text(verbatim: "Starting branch · " + row["startingBranch"].text)
            }
            request(row.ideaInput)
        }
    }

    @ViewBuilder private func savedDetail(_ idea: J) -> some View {
        let local = model.ideaForms.first { $0.containsIdea(idea.id) }
        let link = model.state.planOrigin(idea: idea.id)
        let supportsLinks = model.state.planSupported
        let invalidLinks = model.state.invalidPlanOrigins
        let title = idea["title"].text
        let origin = model.binding
        let current = {
            guard selected == .saved(idea.id), origin == model.binding, model.state.ideaRow(idea.id) == idea,
                  model.ideaForms.first(where: { $0.containsIdea(idea.id) }) == local, model.state.planOrigin(idea: idea.id) == link,
                  model.state.planSupported == supportsLinks, model.state.invalidPlanOrigins == invalidLinks,
                  model.quickAddBlock == nil else {
                model.showError(model.quickAddBlock ?? DesktopError.stale.localizedDescription)
                return false
            }
            return true
        }
        Text(verbatim: title).font(studio.title).accessibilityAddTraits(.isHeader).textSelection(.enabled)
        if !link.isNull {
            LinkedIdeaReview(model: model, link: link)
            Text("Duplicate makes an independent idea without this source or prerequisite.").font(studio.secondary)
        } else if invalidLinks {
            Text("Couldn’t verify draft links. Refresh before copying or changing this idea.")
        } else if !supportsLinks {
            Text("This service doesn’t show draft links. Duplicate makes an independent idea and drops any Chat source or prerequisite.")
                .font(studio.secondary)
        }
        if local != nil { Text("Resume or discard your local edits before deleting this idea.") }
        HStack {
            Button(local == nil ? "Open and edit" : "Resume edits") {
                guard current() else { return }
                model.openIdea(local?.fields ?? ["rows": [.ideaEdit(idea)]], resuming: local)
            }.desktopAction(.primary).accessibilityLabel((local == nil ? "Edit " : "Resume edits to ") + title)
            Button("Duplicate") {
                guard current(), !invalidLinks else { return }
                model.openIdea(["rows": [.ideaEdit(idea, copy: true)]])
            }.disabled(invalidLinks).accessibilityLabel("Duplicate \(title)")
            Button(link.isNull ? "Delete…" : "Reject draft…", role: .destructive) {
                guard current(), local == nil else { return }
                model.submitIdea(["kind": "delete_idea", "idea_id": idea["id"], "expected_version": idea["version"]],
                                 title: link.isNull ? "Delete idea?" : "Reject draft?",
                                 detail: link.isNull ? "Permanently delete “\(title)” from Ideas?" :
                                    "Reject “\(title)” at version \(idea["version"].number ?? 0)? This removes the draft permanently. No task is created. Dependent drafts stay held and later versions cannot recreate this draft.")
            }.disabled(local != nil || invalidLinks)
                .accessibilityLabel((link.isNull ? "Delete " : "Reject draft ") + title)
        }.disabled(model.quickAddBlock != nil)
        request(idea)
    }

    @ViewBuilder private func request(_ idea: J) -> some View {
        Text(verbatim: projectName(idea) + " · " + idea.prioritySummary)
            .foregroundColor(studio.muted)
        if idea["description"].present { Text(verbatim: idea["description"].text).textSelection(.enabled) }
        if !idea["acceptance_criteria"].items.isEmpty {
            Text(verbatim: "Finish line · " + idea["acceptance_criteria"].items.map(\.text).joined(separator: "\n"))
                .textSelection(.enabled)
        }
        let selection = idea["selection"].ideaSelection
        if !selection.isNull {
            let execution = model.state.workflowForProject(idea["project_id"].text)
            let workflow = TicketWorkflow(task: ["workflow": selection], execution: execution)
            Text(verbatim: workflow.summary(execution))
            let preset = selection["trip_team"]["preset"]
            if preset["name"].present { Text(verbatim: preset["name"].text) }
        }
    }

    @ViewBuilder private func draftDetail(_ ticket: WorkspaceTicket, revision: String) -> some View {
        Text(verbatim: ticket.task["title"].text).font(studio.title).accessibilityAddTraits(.isHeader)
        Text(verbatim: projectName(ticket.task) + " · " + ticket.teamLabel + " · " + ticket.location)
        Text(verbatim: ticket.task.prioritySummary)
        WorkspacePlanSummary(model: model, task: ticket.task)
        Button("Open task") { model.openBoardTicket(ticket, revision: revision) }.desktopAction(.primary)
        if ticket.task["description"].present { Text(verbatim: ticket.task["description"].text).textSelection(.enabled) }
    }
}

@MainActor
struct IdeaEditor: View {
    @ObservedObject var model: DesktopModel
    let form: DesktopForm
    @Environment(\.studio) private var studio
    @FocusState private var writing: Bool
    @State private var editedTitle = false
    @State private var branches = LocalBranches()
    @State private var expanded = false
    @State private var fullAccess = false
    @State private var permissions: TaskChoices?
    @State private var inspected: J = .null
    @State private var issue: String?
    @State private var accessIssue: String?
    @State private var retry = 0
    @State private var planCheck: PlanIdeaCheck?

    private var rows: [J] { form.fields["rows"].items }
    private var first: J { rows.first ?? .null }
    private var link: J { model.state.planOrigin(idea: first.id) }
    private var linked: Bool { !link.isNull || (first["expected_version"] != 0 && model.state.invalidPlanOrigins) }
    private var selection: J { first["selection"].ideaSelection }
    private var owner: J { model.state.row("projects", first["project_id"].text) }
    private var execution: J { model.state.workflowForProject(owner.id) }
    private var single: Bool { selection["family"] == "single_agent" }
    private var defaultChoices: TaskChoices { owner.defaultChoices(single: single) }
    private var choices: TaskChoices { (permissions ?? defaultChoices).applicable(single: single) }
    private var offersChoices: Bool {
        !linked && !main && !fullAccess && !owner.isNull && !selection.isNull && accessIssue == nil &&
            inspected == inspectionKey && issue == nil
    }
    private var reviewedChoices: TaskChoices? { offersChoices && choices.needsReview ? choices : nil }
    private var choicesOverride: TaskChoices? { offersChoices && choices != defaultChoices ? choices : nil }
    private var reviewsAccess: Bool { fullAccess || reviewedChoices != nil }
    private var main: Bool { selection.mainCheckout }
    private var workflow: TicketWorkflow { TicketWorkflow(task: ["workflow": selection], execution: execution) }
    private var locked: Bool {
        model.busy || model.readOnly || model.pending != nil || model.confirmation != nil ||
            !model.terminalOwner.isEmpty || !model.formsAvailable || !model.storageAvailable ||
            model.formStatus(form) == .uncertain || model.formStatus(form) == .stale
    }
    private var saveIssue: String? {
        let selected = form.fields.selectedIdeas
        if selected.isEmpty { return "Select at least one idea." }
        for item in selected {
            if item.draftTitle.isEmpty || item.draftTitle.unicodeScalars.count > 200 {
                return "Give every selected idea a title of up to 200 characters."
            }
            if item["selection"].mainCheckout { return "Choose a separate workspace before saving this idea." }
            if !item.validIdea(input: true) {
                return "Check the selection and request (up to 16 KB). Use up to 32 results of 2,000 bytes each, or the full description as the only result."
            }
            let saved = model.state.ideaRow(item.id)
            if !saved.isNull && model.state.invalidPlanOrigins { return "Refresh to verify this draft’s source." }
            if !link.isNull && item["project_id"] != link["source"]["thread"]["project_id"] {
                return "A linked draft must stay in its original project."
            }
            if saved.isNull ? item["expected_version"] != 0 : saved["version"] != item["expected_version"] {
                return "This idea changed or was removed. Your edits are on this Mac. Copy them or save as a new idea."
            }
            if item["project_id"].present {
                let project = model.state.row("projects", item["project_id"].text)
                if project.isNull || project["archived"].flag { return "Choose an active project or No project." }
            }
        }
        return nil
    }

    // TextEditor can read its binding again before the next SwiftUI render.
    private var activeForm: DesktopForm? {
        guard let current = model.editingIdea, current.id == form.id, current.scope == form.scope,
              current.fields["paste"].isNull == form.fields["paste"].isNull else { return nil }
        return current
    }

    private func activeRow(_ index: Int) -> J {
        guard let current = activeForm?.fields["rows"].items, current.indices.contains(index),
              rows.indices.contains(index), current[index].id == rows[index].id else { return .null }
        return current[index]
    }

    private func change(_ fields: J) {
        guard !locked, let current = activeForm else { return }
        model.saveForm(current, fields: fields)
    }

    private func update(_ index: Int, _ edit: (inout J) -> Void) {
        guard var current = activeForm?.fields["rows"].items, current.indices.contains(index),
              rows.indices.contains(index), current[index].id == rows[index].id else { return }
        edit(&current[index])
        change(["rows": .array(current)])
    }

    private func text(_ key: String, _ index: Int = 0) -> Binding<String> {
        Binding(get: { activeRow(index)[key].text },
                set: { value in update(index) { $0[key] = .string(value) } })
    }

    private var heading: String {
        if !form.fields["paste"].isNull { return "Paste a list" }
        if rows.count > 1 { return "Review ideas" }
        if !first["selected"].flag { return "Review idea" }
        return first["expected_version"] == 0 ? "Add task" : "Edit idea"
    }

    private var emptyTitle: Bool {
        rows.count == 1 && first["expected_version"] == 0 && first["selected"].flag &&
            first["title"].text.isEmpty && first["description"].text.isEmpty && first.ideaCriteria.isEmpty && !editedTitle
    }

    var body: some View {
        GeometryReader { bounds in
            let simple = rows.count == 1 && !expanded && selection.isNull && !locked &&
                first["description"].text.isEmpty && first.ideaCriteria.isEmpty
            VStack(alignment: .leading, spacing: studio.gap) {
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        HStack {
                            Text(heading).font(studio.title).accessibilityAddTraits(.isHeader)
                            Spacer()
                            Button("Finish later") { model.closeIdea(form.id) }
                                .keyboardShortcut(.cancelAction).disabled(model.busy || model.confirmation != nil)
                            Button("Cancel…", role: .destructive) { model.closeIdea(form.id, discard: true) }
                                .disabled(model.busy || model.pending != nil || model.readOnly)
                        }
                        DesktopFormNotice(model: model, form: form)
                        if locked {
                            Text("Sending is unavailable. Check pending requests and local storage. Copy any text you need.")
                            Text(verbatim: recoveryText).textSelection(.enabled)
                        } else if !form.fields["paste"].isNull {
                            paste
                        } else if rows.count == 1 { details } else { preview }
                    }.frame(maxWidth: .infinity, alignment: .leading).padding(3)
                }
                if !locked && form.fields["paste"].isNull && (rows.count != 1 || first["selected"].flag) {
                    Divider()
                    actions(narrow: bounds.size.width < 550)
                }
            }
            .studioCard().frame(maxWidth: 720, maxHeight: simple ? 424 : .infinity)
            .padding(studio.gap)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }.background(studio.colors.canvas)
        .onAppear { writing = true }
        .task(id: locked || linked ? J.null : inspectionKey) { if !locked && !linked { await inspect() } }
    }

    private var recoveryText: String {
        if !form.fields["paste"].isNull { return form.fields["paste"].text }
        return rows.map { row in
            var lines = [row["title"].text, row.prioritySummary, row["description"].text, row.ideaCriteria]
            if row["startingBranch"].present { lines.append("Starting branch · " + row["startingBranch"].text) }
            return lines.joined(separator: "\n")
        }
            .joined(separator: "\n\n")
    }

    private var paste: some View {
        let lines = form.fields["paste"].text.components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        return VStack(alignment: .leading, spacing: studio.gap) {
            Text("One idea per line. Preview up to 100 at a time.")
            TextEditor(text: Binding(get: { activeForm?.fields["paste"].text ?? "" }, set: { value in
                guard var fields = activeForm?.fields else { return }
                fields["paste"] = .string(value)
                change(fields)
            }))
                .focused($writing).frame(minHeight: 200).border(studio.border).accessibilityLabel("List of ideas")
            Button(lines.count == 1 ? "Preview 1 idea" : "Preview \(lines.count) ideas") {
                guard model.editingIdea == form, (1...100).contains(lines.count) else { return }
                let entries = lines.map { line -> J in
                    var row = J.ideaEdit(projectID: form.fields["project_id"].text)
                    row["title"] = .string(line)
                    return row
                }
                change(["rows": .array(entries)])
            }.desktopAction(.primary).disabled(!(1...100).contains(lines.count))
        }
    }

    private var preview: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Each selected line becomes an idea. Unchecked lines stay on this Mac.")
            if first["project_id"].present {
                Button("Move this list to No project") {
                    guard model.editingIdea == form else { return }
                    var entries = rows
                    for index in entries.indices {
                        entries[index]["project_id"] = .null
                        entries[index]["selection"] = .null
                    }
                    change(["rows": .array(entries)])
                }
            }
            ForEach(rows.indices, id: \.self) { index in
                let row = rows[index]
                HStack {
                    Toggle("Save line \(index + 1)", isOn: Binding(get: { row["selected"].flag }, set: { value in
                        update(index) { $0["selected"] = .bool(value) }
                    })).labelsHidden().toggleStyle(.checkbox)
                    TextField("Idea \(index + 1)", text: text("title", index)).textFieldStyle(.roundedBorder)
                    Text(row["project_id"].isNull ? "No project" : model.state.row("projects", row["project_id"].text)["display_name"].text)
                        .foregroundColor(studio.muted)
                }
            }
            Button("Add a line") {
                guard model.editingIdea == form, rows.count < 100 else { return }
                change(["rows": .array(rows + [.ideaEdit(projectID: first["project_id"].text)])])
            }.disabled(rows.count == 100)
        }
    }

    private var details: some View {
        let origin = model.binding
        let projects = model.state["projects"].items.filter { !$0["archived"].flag }
        return VStack(alignment: .leading, spacing: studio.gap) {
            TextField("What should change?", text: text("title")).focused($writing)
                .textFieldStyle(.plain).font(studio.body.weight(.semibold)).padding(.horizontal, studio.gap)
                .frame(minHeight: studio.row * 2)
                .background(studio.colors.canvas, in: RoundedRectangle(cornerRadius: studio.radius))
                .overlay(RoundedRectangle(cornerRadius: studio.radius).stroke(writing ? studio.colors.accent : studio.border))
                .accessibilityLabel("Idea title or one-line request")
                .onChange(of: first["title"]) { _ in editedTitle = true }
            if !first["selected"].flag {
                Text("This line was unchecked. Include it to save or create a task.")
                Button("Include this idea") { update(0) { $0["selected"] = true } }.desktopAction(.primary)
            }
            Group {
                if !link.isNull {
                    LinkedIdeaReview(model: model, link: link, checked: $planCheck)
                }
                if first["expected_version"] != 0 && model.state.ideaRow(first.id)["version"] != first["expected_version"] {
                    let supportsLinks = model.state.planSupported
                    let reviewedLink = link
                    let invalidLinks = model.state.invalidPlanOrigins
                    Text(invalidLinks ? "Couldn’t verify draft links. Refresh before making a copy." :
                        "Keeping edits as a new idea makes an independent copy. Any Chat source and prerequisite are lost.")
                    Button("Keep edits as a new idea") {
                        guard origin == model.binding, model.editingIdea == form, !invalidLinks, !model.state.invalidPlanOrigins,
                              supportsLinks == model.state.planSupported, reviewedLink == link else {
                            model.showError(DesktopError.stale.localizedDescription)
                            return
                        }
                        planCheck = nil
                        update(0) { item in
                            item["id"] = .string(UUID().uuidString)
                            item["expected_version"] = 0
                        }
                    }.disabled(invalidLinks)
                }
            }
            HStack {
                Text("One line, up to 200 characters").font(studio.secondary).foregroundColor(studio.muted)
                Spacer()
                if first["selected"].flag && first["expected_version"] == 0 && first["description"].text.isEmpty &&
                    first.ideaCriteria.isEmpty && selection.isNull && first["priority"] == 0 {
                    Button("Paste a list") {
                        guard model.editingIdea == form else { return }
                        change(["paste": first["title"], "project_id": first["project_id"]])
                    }
                }
            }
            selectors(projects, origin: origin)
            if main {
                SeparateWorkspaceChoice {
                    guard model.editingIdea == form else { return }
                    fullAccess = false
                    update(0) { item in
                        item["selection"]["workspace_mode"] = "isolated_worktree"
                        item["selection"] = item["selection"].ideaSelection
                    }
                }
            } else if !owner.isNull && !selection.isNull {
                Text("Separate workspace").font(.headline)
                RunAloneChoice(parallel: Binding(get: { selection["allow_parallel"].flag }, set: { value in
                    fullAccess = false
                    update(0) { item in
                        item["selection"]["allow_parallel"] = .bool(value)
                        item["selection"] = item["selection"].ideaSelection
                    }
                }))
                StartingBranchPicker(model: model, project: owner, choices: $branches,
                                     name: text("startingBranch"), inheritDefault: true)
                Text("The branch is saved when you create a task. Save for later keeps the idea without a branch.")
                    .font(studio.secondary).foregroundColor(studio.muted)
            }
            StudioDisclosure("Description, finish line and task settings", isExpanded: $expanded) {
                VStack(alignment: .leading, spacing: studio.gap) {
                    requestFields
                    if !selection.isNull && !owner.isNull { options }
                }
            }
            if !selection.isNull {
                VStack(alignment: .leading, spacing: studio.rowGap) { runSummary }
            }
            if !expanded { requestSummary }
            if !owner.isNull {
                if !execution.canCreateTasks || (!main && !selection.isNull && first.ideaChoiceIssue(in: model.state) != nil) ||
                    (inspected == inspectionKey && issue != nil) || model.teamAccess(owner).folderChanged {
                    Button("Finish later and open Project settings") {
                        guard model.binding == origin else { return }
                        model.closeIdea(form.id)
                        if model.editingIdeaID == nil {
                            model.openOverview(.projects, revision: origin.revision, project: owner.id)
                        }
                    }
                }
            }
        }
    }

    @ViewBuilder private func selectors(_ projects: [J], origin: DesktopBinding) -> some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: 200), spacing: studio.gap)]) {
            Picker("Project", selection: Binding(get: { first["project_id"].text }, set: { id in
                guard !linked, origin == model.binding, model.editingIdea == form, id != first["project_id"].text,
                      id.isEmpty || projects.contains(where: { $0.id == id }) else { return }
                fullAccess = false
                permissions = nil
                branches = LocalBranches()
                update(0) { row in
                    var fields = row.fields
                    fields["startingBranch"] = nil
                    row = .object(fields)
                    row["project_id"] = id.isEmpty ? .null : .string(id)
                    row["selection"] = .null
                }
            })) {
                Text("No project").tag("")
                ForEach(projects, id: \.id) { project in Text(verbatim: project["display_name"].text).tag(project.id) }
                if first["project_id"].present && !projects.contains(where: { $0.id == first["project_id"].text }) {
                    Text("Project unavailable").tag(first["project_id"].text)
                }
            }.disabled(linked)
            RunWithMenu(model: model, project: owner, current: selection, allowLater: true) { choice in
                guard model.editingIdea == form, !main, choice.isNull || choice["workspace_mode"] == "isolated_worktree" else {
                    model.showError(DesktopError.stale.localizedDescription)
                    return
                }
                fullAccess = false
                var selected = choice
                if model.newIdeaRowID == first.id, selection.isNull,
                   selected["workspace_mode"] == "isolated_worktree", selected.fields["allow_parallel"] == nil {
                    selected["allow_parallel"] = true
                }
                if !selected.isNull { model.newIdeaRowID = nil }
                permissions = selected["workspace_mode"] == "isolated_worktree"
                    ? permissions?.applicable(single: selected["family"] == "single_agent") : nil
                update(0) { $0["selection"] = selected }
            }.disabled(main)
        }
        if linked {
            Text("Choose Run with to create a Backlog draft. Starting work is a separate decision on the task.")
                .font(studio.secondary).foregroundColor(studio.muted)
        } else if selection.isNull {
            Text(owner.isNull ? "Choose a project to select an agent or team, or save without one."
                 : "Choose an agent or team to queue or start this task.").foregroundColor(studio.muted)
        } else {
            Text("Changing projects or choosing later clears the agent, tests, Run alone setting and access choice.")
                .font(studio.secondary).foregroundColor(studio.muted)
        }
        Text(verbatim: first.prioritySummary).font(studio.body.weight(.semibold))
        Text(linked ? "To change priority later, open Task settings → Edit task." :
            "Queue task and Start keep this priority. To change it first, choose Create draft. In the task details, open Task settings → Edit task.")
            .font(studio.secondary).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
        if !model.workspaceProjectID.isEmpty && model.workspaceProjectID != first["project_id"].text {
            Text("After Finish later, find this draft in All projects → Ideas.").font(studio.secondary)
        }
    }

    @ViewBuilder private var requestSummary: some View {
        if !first["description"].text.isEmpty && !(single && first.ideaInput["acceptance_criteria"] == []) {
            Text(verbatim: "Description · " + first["description"].text).textSelection(.enabled)
        }
        if first.ideaInput["acceptance_criteria"] != [] {
            Text(verbatim: "Finish line · " + first.ideaCriteria).textSelection(.enabled)
        }
    }

    @ViewBuilder private var requestFields: some View {
        Text("Description").font(studio.body.weight(.semibold))
        TextEditor(text: text("description")).frame(minHeight: studio.bodySize * 6).border(studio.border).accessibilityLabel("Description")
        Text("Finish line · Optional, one result per line").font(studio.body.weight(.semibold))
        TextEditor(text: Binding(get: { activeRow(0).ideaCriteria }, set: { value in
            update(0) { row in
                guard !row.ideaCriteria.utf8.elementsEqual(value.utf8) else { return }
                let lines = value.utf8.elementsEqual(row["description"].text.utf8) ? [value] : value.components(separatedBy: .newlines)
                row["criteria"] = .array(lines.map(J.string))
            }
        })).frame(minHeight: studio.bodySize * 5).border(studio.border).accessibilityLabel("Finish line")
    }

    @ViewBuilder private var options: some View {
        if single {
            TicketWriterFields(value: Binding(get: { workflow }, set: { next in
                fullAccess = false
                update(0) { $0["selection"]["check_ids"] = .array(next.checks.map(J.string)) }
            }), execution: execution)
        } else if let team = TeamPreset.choices(selection["trip_team"]["roles"]) {
            TeamReview(roles: team, preset: selection["trip_team"]["preset"])
        } else {
            TeamReview(roles: selection["trip_team"]["roles"].fields.mapValues(TicketRole.init),
                       preset: selection["trip_team"]["preset"])
        }
    }

    @ViewBuilder private var runSummary: some View {
        if !expanded || owner.isNull {
            Text(verbatim: workflow.summary(execution)).font(studio.secondary).fixedSize(horizontal: false, vertical: true)
            if single && workflow.checks.isEmpty { Text("No project tests selected.").font(studio.secondary) }
            if !single {
                let preset = selection["trip_team"]["preset"]
                if preset["name"].present {
                    Text(verbatim: "\(preset["name"].text) · Revision \(preset["revision"].number ?? 0)")
                } else {
                    Text(verbatim: "Manager · " + TicketRole(selection["trip_team"]["roles"]["manager"]).summary)
                }
            }
        }
        if single && first.ideaInput["acceptance_criteria"] == [] {
            let label = first["description"].present && !expanded ? "Description and finish line" : "Finish line"
            Text(verbatim: label + " · " + first.finishLine).fixedSize(horizontal: false, vertical: true)
        }
        if !owner.isNull { Text(verbatim: owner["repository_path"].text).textSelection(.enabled) }
        if !main && !owner.isNull {
            Text("The worktree starts from the selected branch’s eligible local commit at reservation. Local edits stay in the original folder.")
            if !linked {
                Toggle("Full access · You review the result", isOn: $fullAccess)
                    .disabled(!fullAccess && (accessIssue != nil || inspected != inspectionKey || issue != nil))
                if fullAccess {
                    Text(taskAccessNotice(usesClaude: profiles.contains { $0.1["provider"] == "claude" }))
                }
                if offersChoices {
                    Text("Task permissions").font(.headline)
                    TaskPermissionPicker(choices: Binding(get: { choices }, set: { permissions = $0 }), single: single)
                    if choices != defaultChoices {
                        Button("Use project defaults") { permissions = nil }.desktopAction(.secondary)
                    }
                }
                if let accessIssue, inspected == inspectionKey { Text(verbatim: accessIssue).foregroundColor(studio.muted) }
            }
        }
        if linked {
            if let warning = first.ideaChoiceIssue(in: model.state) { Text(verbatim: warning) }
        } else if let warning = launchIssue {
            Text(verbatim: warning).foregroundColor(inspected == inspectionKey ? studio.colors.warning : studio.muted)
            if inspected == inspectionKey && issue != nil { Button("Check again") { retry += 1 } }
        } else if owner.hasLocalTeamChecks && !single ||
                    (single && execution.localWriter(profile: workflow.profile, configuration: workflow.configuration) != nil) {
            Text("Local checks are on file. Work can pause if the first delivery can’t be confirmed.")
                .font(studio.secondary).foregroundColor(studio.muted)
        }
        if !single { Text(tripReviewTerms).font(studio.secondary) }
    }

    private var profiles: [(String, J)] {
        if single {
            guard let writer = workflow.writer(execution) else { return [] }
            return [("Agent", writer.config)]
        }
        let roles = selection["trip_team"]["roles"]
        return RunRole.tripOrder.compactMap { roles[$0].isNull ? nil : ($0, roles[$0]) }
    }

    private var inspectionKey: J {
        [owner["id"], owner["version"], execution, selection, .int(Int64(retry)), model.state["incarnation"]]
    }

    private var launchIssue: String? {
        if let reason = first.ideaChoiceIssue(in: model.state) { return reason }
        if model.workspaceIndex.restoreHeld { return "Review recovery in Diagnostics before starting." }
        if let problem = model.teamAccess(owner).folderIssue { return problem }
        if model.preparation != nil { return "Finish or stop the current checks first." }
        if inspected != inspectionKey { return "Checking installed tools. No credits used." }
        if let issue { return issue }
        if fullAccess { return accessIssue }
        return nil
    }

    private func inspect() async {
        let key = inspectionKey
        inspected = .null
        guard rows.count == 1, first.ideaChoiceIssue(in: model.state) == nil, !locked else { return }
        let chosen = profiles
        do {
            let local = try await RuntimeInspection.inspect(chosen.map { $0.1 }, model: model, single: single)
            guard !Task.isCancelled, key == inspectionKey else { return }
            var problem: String?
            var access = taskAccessIssue(providers: chosen.map { $0.1["provider"].text })
            for (role, profile) in chosen {
                problem = try single
                    ? local.writerIssue(profile)
                    : local.issue(profile, role: role).map { role.roleTitle + " · " + $0 }
                if problem != nil { break }
                if access == nil {
                    access = single ? local.writerAccessIssue
                        : local.issue(profile, role: role, fullAccess: true).map { role.roleTitle + " · " + $0 }
                }
            }
            issue = problem ?? workflow.changedTool(in: model.state, project: owner, profiles: chosen, inspection: local.preview)
            accessIssue = access
        } catch {
            guard !Task.isCancelled, key == inspectionKey else { return }
            issue = "Couldn’t verify the selected tools. Save for later or check AI tools."
        }
        inspected = key
    }

    private func review(access: Bool = false) -> String {
        let baseline = "Starting branch · " + first["startingBranch"].text +
            "\nArgus Prime checks its local commit at reservation. " + localReviewNotice
        if linked {
            return [owner["display_name"].text, owner["repository_path"].text, baseline, workflow.summary(execution),
                    "Backlog only. No work starts."].joined(separator: "\n")
        }
        var lines = [owner["display_name"].text, owner["repository_path"].text, baseline,
                     workflow.summary(execution), first.prioritySummary,
                     access ? (fullAccess ? "Full access requires a separate approval." :
                        "Task permissions require a separate approval.") : "Usual prompts"]
        if !single {
            for (role, profile) in profiles { lines.append(role.roleTitle + " · " + TicketRole(profile).summary) }
            lines.append(tripReviewTerms)
        }
        lines.append(first["description"].text)
        lines.append(first.ideaInput["acceptance_criteria"] == [] && single ? first.finishLine : first.ideaCriteria)
        lines.append("Starting work can use provider credits.")
        return lines.filter { !$0.isEmpty }.joined(separator: "\n")
    }

    private func actions(narrow: Bool) -> some View {
        let count = form.fields.selectedIdeas.count
        let origin = model.binding
        let save = rows.count == 1 ? "Save for later" : (count == 1 ? "Save 1 idea" : "Save \(count) ideas")
        let problem = saveIssue
        let branchReady = branches.offers(first["startingBranch"].text, project: owner, model: model)
        let available = rows.count == 1 && first.ideaChoiceIssue(in: model.state) == nil && branchReady &&
            (!linked || planCheck?.conversion(for: first, model: model) != nil)
        let ready = !linked && available && launchIssue == nil
        let saving = HStack {
            Button(save) { model.saveIdeas(form, action: .save, review: "", origin: origin) }
                .keyboardShortcut("s").desktopAction(ready ? .secondary : .primary)
            if available {
                Button("Create draft") {
                    model.saveIdeas(form, action: .convert, review: review(),
                                    origin: origin, plan: linked ? planCheck : nil, choices: choicesOverride)
                }
            }
        }
        let starting = HStack {
            if reviewsAccess {
                Button("Review and authorize…") {
                    model.saveIdeas(form, action: fullAccess ? .reviewFullAccess : .reviewAccess,
                                    review: review(access: true), origin: origin, choices: reviewedChoices)
                }.desktopAction(.secondary)
            }
            Button("Queue task…") {
                model.saveIdeas(form, action: .queue, review: review(), origin: origin)
            }.desktopAction(.secondary)
            Button("Start") { model.saveIdeas(form, action: .start, review: review(), origin: origin) }
                .desktopAction(.primary).accessibilityHint("Create a draft and request a start for only this task")
        }
        return VStack(alignment: .leading, spacing: studio.gap) {
            if !emptyTitle, let problem {
                Text(verbatim: problem).foregroundColor(studio.colors.warning).fixedSize(horizontal: false, vertical: true)
            } else {
                Text("Saving leaves work unstarted and grants no access.").font(studio.secondary).foregroundColor(studio.muted)
                if available {
                    Text(verbatim: "Starting branch · " + first["startingBranch"].text).font(studio.secondary)
                    Text("For optional files and the setup script, choose Create draft. Open Workspace setup before queueing or starting.")
                        .font(studio.secondary).fixedSize(horizontal: false, vertical: true)
                }
                if ready { Text(startEffect).font(studio.secondary).fixedSize(horizontal: false, vertical: true) }
            }
            if narrow || reviewsAccess {
                saving
                if ready { starting }
            } else {
                HStack {
                    saving
                    Spacer(minLength: 8)
                    if ready { starting }
                }
            }
        }.disabled(locked || problem != nil)
    }

    private var startEffect: String {
        let mode = owner["queue_paused"].flag
            ? "Manual · Queue task waits for you."
            : "Automatic · Queued work can start immediately."
        let ordinary = mode + " Start requests only this task and keeps the mode. Both actions use the usual prompts and can use credits."
        guard reviewsAccess else { return ordinary }
        return ordinary + (fullAccess || reviewedChoices?.start == .eligible
            ? " Authorizing can start work even in Manual mode."
            : " Authorizing follows the project queue.")
    }
}
