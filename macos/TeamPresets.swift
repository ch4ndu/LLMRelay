import SwiftUI

// A preset is portable across projects. File access, verification, instructions and
// workspace selection never cross the boundary with these three provider choices.
struct TeamPreset: Codable, Identifiable, Equatable {
    let id: UUID
    var name: String
    var revision: UInt32
    var roles: [String: TicketRole]
    var archived: Bool? = nil

    var reference: J {
        ["id": .string(id.uuidString), "name": .string(name), "revision": .int(Int64(revision))]
    }

    static var recommended: [String: TicketRole] {
        let role = TicketRole(["provider": "codex", "model": .string(recommendedAgentModel("codex") ?? ""), "effort": "high"])
        return Dictionary(uniqueKeysWithValues: RunRole.tripOrder.map { ($0, role) })
    }

    static func choices(_ profiles: J) -> [String: TicketRole]? {
        let choices = RunRole.tripOrder.map { ($0, TicketRole(profiles[$0])) }
        guard choices.allSatisfy({ $0.1.complete }) else { return nil }
        return Dictionary(uniqueKeysWithValues: choices)
    }

    var valid: Bool {
        revision > 0 && !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
            name.unicodeScalars.count <= 100 && name.rangeOfCharacter(from: .controlCharacters) == nil &&
            roles.count == RunRole.tripOrder.count && RunRole.tripOrder.allSatisfy { roles[$0]?.complete == true }
    }
}

@MainActor
struct PresetLibrary: DynamicProperty {
    @MacSetting("taskdeck.teamPresets.v1") private var encoded = Data()

    private var all: [TeamPreset]? {
        if encoded.isEmpty { return [] }
        guard let rows = try? JSONDecoder().decode([TeamPreset].self, from: encoded),
              rows.allSatisfy(\.valid), Set(rows.map(\.id)).count == rows.count else { return nil }
        return rows
    }

    var presets: [TeamPreset]? { all?.filter { $0.archived != true } }
    var archived: [TeamPreset] { all?.filter { $0.archived == true } ?? [] }

    func save(_ preset: TeamPreset, replacing prior: TeamPreset? = nil, archive: Bool = false) -> String? {
        guard preset.valid, var rows = all else { return "Name your team and choose an agent for each of the six roles." }
        if let prior {
            guard let index = rows.firstIndex(of: prior) else {
                return "This preset changed. Close the editor and open the latest revision."
            }
            rows.remove(at: index)
        }
        guard !rows.contains(where: {
            $0.id == preset.id || (!archive && $0.archived != true && $0.name.localizedCaseInsensitiveCompare(preset.name) == .orderedSame)
        }) else { return "A preset already uses this name. Choose another name." }
        var stored = preset
        stored.archived = archive ? true : nil
        rows.append(stored)
        rows.sort { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
        guard let data = try? JSONEncoder().encode(rows) else { return "Couldn’t save this team on your Mac. Keep the editor open and try again." }
        encoded = data
        return nil
    }
}

private struct TeamEdit: Identifiable {
    let id = UUID()
    let roles: [String: TicketRole]
    var name = ""
    var replacing: TeamPreset?
}

struct TeamPresetsView: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    var library = PresetLibrary()
    @State private var editing: TeamEdit?
    @State private var archive: TeamPreset?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: studio.gap) {
                HStack {
                    Label("Saved teams", systemImage: "person.3").font(studio.title)
                    Spacer()
                    Button("New team") { editing = TeamEdit(roles: TeamPreset.recommended) }
                        .desktopAction(.primary).disabled(library.presets == nil)
                }
                Text("Reuse six role assignments on this Mac. Saving a team makes no model requests. Each project checks its own tools and permissions. The first real task can use credits.")
                    .foregroundColor(studio.muted)
                TripExplanation()
                if let presets = library.presets {
                    if presets.isEmpty {
                        Label("Choose New team to start with the recommended roles, or copy a team from a project.", systemImage: "person.3").studioCard()
                    }
                    ForEach(presets) { preset in
                        VStack(alignment: .leading, spacing: studio.gap) {
                            HStack {
                                Text(verbatim: preset.name).font(.title3.bold())
                                Spacer()
                                StudioBadge("Version \(preset.revision)")
                            }
                            Divider()
                            PresetRows(roles: preset.roles)
                            HStack {
                                Button("Edit") {
                                    editing = TeamEdit(roles: preset.roles, name: preset.name, replacing: preset)
                                }.disabled(preset.revision == .max)
                                Button("Duplicate") { editing = TeamEdit(roles: preset.roles, name: preset.name + " copy") }
                                Spacer()
                                Button("Archive…") { archive = preset }
                            }.desktopAction(.secondary)
                        }.studioCard()
                    }
                    if !library.archived.isEmpty {
                        StudioDisclosure("Archived teams") {
                            ForEach(library.archived) { item in
                                HStack {
                                    Text(verbatim: item.name)
                                    Text("Version \(item.revision)").foregroundColor(studio.muted)
                                    Spacer()
                                    if presets.contains(where: { $0.name.localizedCaseInsensitiveCompare(item.name) == .orderedSame }) {
                                        Button("Restore as…") {
                                            editing = TeamEdit(roles: item.roles, name: item.name + " restored", replacing: item)
                                        }.disabled(item.revision == .max)
                                    } else {
                                        Button("Restore") {
                                            if let error = library.save(item, replacing: item) { model.showError(error) }
                                        }
                                    }
                                }.padding(.vertical, studio.rowGap)
                            }
                        }
                    }
                    StudioDisclosure("Copy from a project") {
                        ForEach(model.state["projects"].items, id: \.id) { project in
                            let name = project["display_name"].text
                            if let roles = TeamPreset.choices(project["settings"]["roles"]) {
                                copyTeam(name, roles)
                            }
                            ForEach(model.state["profile_sets"].items.filter {
                                $0["project_id"].text == project.id && !$0["archived"].flag
                            }, id: \.id) { item in
                                if let roles = TeamPreset.choices(item["roles"]) {
                                    copyTeam(name + " · " + item["name"].text, roles)
                                }
                            }
                        }
                        Text("Only complete teams are listed. This copies the provider, model and effort for each role.")
                            .font(.caption).foregroundColor(studio.muted)
                    }
                } else {
                    Text("Couldn’t read your saved teams. Your presets are unchanged.").foregroundColor(studio.colors.warning)
                }
            }.frame(maxWidth: 860, alignment: .leading).padding(studio.inset)
        }
        .sheet(item: $editing) { edit in
            TeamEditor(model: model, edit: edit) { _, _ in editing = nil }
        }
        .alert("Archive this team?", isPresented: Binding(get: { archive != nil }, set: { if !$0 { archive = nil } }), presenting: archive) { item in
            Button("Cancel", role: .cancel) {}
            Button("Archive", role: .destructive) {
                if let error = library.save(item, replacing: item, archive: true) { model.showError(error) }
            }
        } message: { _ in Text("Existing tasks and drafts keep their saved settings. The team will leave the preset list.") }
    }

    private func copyTeam(_ name: String, _ roles: [String: TicketRole]) -> some View {
        HStack {
            Text(verbatim: name).fixedSize(horizontal: false, vertical: true)
            Spacer()
            Button("Copy to presets") { editing = TeamEdit(roles: roles, name: name) }
        }.padding(.vertical, studio.rowGap)
    }
}

struct TaskTeamPicker: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let defaults: [String: TicketRole]
    @Binding var roles: [String: TicketRole]
    @Binding var reference: J
    var forSetup = false
    var library = PresetLibrary()
    @State private var editing: TeamEdit?
    @State private var role: EditingRole?

    private var resolved: [String: TicketRole] { defaults.merging(roles) { _, selected in selected } }
    private var label: String {
        if !reference.isNull { return reference["name"].text + " · v" + String(reference["revision"].number ?? 0) }
        if roles.isEmpty { return defaults.isEmpty ? "Choose a team" : "Current team" }
        return roles == TeamPreset.recommended ? "Recommended · Codex" : "Custom team"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Label("Team preset", systemImage: "person.3").font(.headline)
                Menu {
                    if defaults.count == RunRole.tripOrder.count {
                        Button("Current team") { select([:], .null) }
                    }
                    if forSetup { Button("Recommended · Codex") { select(TeamPreset.recommended, .null) } }
                    if let presets = library.presets {
                        ForEach(presets.filter { forSetup || $0.roles == defaults }) { preset in
                            Button(preset.name + " · v" + String(preset.revision)) { select(preset.roles, preset.reference) }
                        }
                        if forSetup {
                            Divider()
                            Button("New preset…") { editing = TeamEdit(roles: resolved.isEmpty ? TeamPreset.recommended : resolved, name: "New team") }
                        }
                    }
                } label: { Text(verbatim: label).lineLimit(1) }
                .frame(maxWidth: .infinity)
                .accessibilityLabel("Team preset").accessibilityValue(Text(verbatim: label)).help(label)
            }.frame(maxWidth: .infinity, alignment: .leading)
            if library.presets == nil { Text("Saved presets unavailable. Review the selected roles.").foregroundColor(studio.colors.warning) }
            HStack {
                Text(verbatim: Set(resolved.values.map { providerName($0.provider) }).sorted().joined(separator: " · "))
                    .font(studio.secondary).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
                Spacer()
                if forSetup {
                    Button("Customize team…") { editing = TeamEdit(roles: resolved.isEmpty ? TeamPreset.recommended : resolved) }
                        .desktopAction(.secondary)
                }
            }
            if forSetup, let notice = resolved["manager"]?.managerWatchNotice {
                Text(verbatim: notice)
                    .font(.caption).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
            }
            if forSetup {
                Divider()
                PresetRows(roles: resolved) { key in
                    role = EditingRole(id: key, value: resolved[key] ?? TicketRole(.null))
                }
            } else {
                StudioDisclosure("View all six roles") { PresetRows(roles: resolved) }
            }
            if !forSetup && resolved != defaults {
                Text("This team no longer matches Project setup. Choose Current team or recheck the preset in Project setup.")
                    .foregroundColor(studio.colors.bad).fixedSize(horizontal: false, vertical: true)
            }
        }
        .sheet(item: $editing) { edit in
            TeamEditor(model: model, edit: edit, forTask: true) { choices, preset in
                select(choices, preset)
                editing = nil
            }
        }
        .sheet(item: $role) { item in
            RoleDialog(model: model, key: item.id, value: item.value) { choice in
                var choices = resolved
                choices[item.id] = choice
                select(choices, .null)
                role = nil
            }
        }
    }

    private func select(_ choices: [String: TicketRole], _ preset: J) {
        roles = choices
        reference = preset
    }
}

extension RunRole {
    static func purpose(_ key: String) -> String {
        switch key {
        case "manager": return "Plans the work and asks you for decisions."
        case "explorer": return "Finds the relevant files and explains how they work."
        case "plan_reviewer": return "Checks the plan before anyone edits files."
        case "implementer": return "Makes the changes and reports the results."
        case "code_reviewer": return "Looks for mistakes or missing tests."
        case "final_verifier": return "Independently checks the result in a fresh session."
        default: return ""
        }
    }
}

struct TripExplanation: View {
    @Environment(\.studio) private var studio
    var body: some View {
        StudioDisclosure("How TRIP works") {
            VStack(alignment: .leading, spacing: studio.gap) {
                Text("Follow the team in Watch. You normally review the plan before edits and decide whether to accept the result.")
                Text("For example, to fix a search bug, the Explorer finds the filter, the Implementer fixes it and the reviewers check the plan and the change.")
                    .foregroundColor(studio.muted)
                ForEach(RunRole.tripOrder, id: \.self) { role in
                    HStack(alignment: .top, spacing: studio.gap) {
                        Image(systemName: RunRole.symbol(role)).frame(width: 18).foregroundColor(studio.colors.accent)
                        Text(role.roleTitle).fontWeight(.medium).frame(minWidth: 118, alignment: .leading)
                        Text(RunRole.purpose(role)).foregroundColor(studio.muted)
                    }
                }
            }.fixedSize(horizontal: false, vertical: true).padding(.vertical, studio.gap)
        }
    }
}

struct TeamReview: View {
    let roles: [String: TicketRole]
    let preset: J

    var body: some View {
        Text(preset.isNull ? "TRIP team" : "\(preset["name"].text) · Revision \(preset["revision"].number ?? 0)")
            .font(.headline)
        PresetRows(roles: roles)
    }
}

struct RunWithAgents: View {
    let execution: J
    let select: (J) -> Void

    var body: some View {
        ForEach(execution.readyWriters.indices, id: \.self) { index in
            let pair = execution.readyWriters[index]
            let profile = execution.writers.first { $0["current_revision"].id == pair["profile_revision_id"].text }
            let config = execution.row("configurations", pair["execution_config_revision_id"].text)
            if let profile, !config.isNull {
                let role = TicketRole(profile["current_revision"])
                let label = profile["display_name"].text + " · " + role.summary +
                    " · Settings \(config["revision"].number ?? 0)"
                Button(label) {
                    var writer = TicketWorkflow(task: .null, execution: execution)
                    writer.single = true
                    writer.selectWriter(pair, in: execution)
                    select(writer.selection)
                }.disabled(!role.complete || !execution.singleAgentReady)
            }
        }
    }
}

@MainActor
struct RunWithMenu: View {
    @ObservedObject var model: DesktopModel
    let project: J
    let current: J
    let allowLater: Bool
    let select: (J) -> Void
    private var library = PresetLibrary()

    init(model: DesktopModel, project: J, current: J, allowLater: Bool = false, select: @escaping (J) -> Void) {
        self.model = model
        self.project = project
        self.current = current
        self.allowLater = allowLater
        self.select = select
    }

    var body: some View {
        let execution = model.state.workflowForProject(project.id)
        let origin = model.binding
        Menu("Run with…") {
            if allowLater { Button("Choose later") { choose(.null, origin) } }
            RunWithAgents(execution: execution) { choose($0, origin) }
            Divider()
            if let roles = TeamPreset.choices(project["settings"]["roles"]) {
                Button("TRIP · Current team") { team(roles, .null, origin) }
            }
            if let presets = library.presets {
                ForEach(presets) { preset in
                    Button("TRIP · \(preset.name) · Revision \(preset.revision)") {
                        guard library.presets?.contains(preset) == true else {
                            model.showError("That team changed. Review the latest revision.")
                            return
                        }
                        team(preset.roles, preset.reference, origin)
                    }
                }
            } else {
                Text("Saved teams unavailable")
            }
        }
        .disabled(model.busy || model.readOnly || model.pending != nil || project.isNull || project["archived"].flag)
        .accessibilityLabel("Run with an agent or team")
    }

    private func team(_ roles: [String: TicketRole], _ reference: J, _ origin: DesktopBinding) {
        var snapshot: J = ["roles": .object(roles.mapValues(\.config))]
        if !reference.isNull { snapshot["preset"] = reference }
        choose(["family": "trip", "workspace_mode": "isolated_worktree", "trip_team": snapshot], origin)
    }

    private func choose(_ selection: J, _ origin: DesktopBinding) {
        guard model.binding == origin, model.state.row("projects", project.id) == project,
              !model.busy, model.pending == nil, model.confirmation == nil, !model.readOnly,
              model.terminalOwner.isEmpty else { model.showError(DesktopError.stale.localizedDescription); return }
        guard !selection.isNull, !current.isNull else { select(selection); return }
        var next = selection
        next["workspace_mode"] = current["workspace_mode"]
        if current["allow_parallel"].flag { next["allow_parallel"] = true }
        if next["family"] == "single_agent", current["family"] == "single_agent",
           next["execution_config_revision_id"] == current["execution_config_revision_id"] {
            next["check_ids"] = current["check_ids"]
        }
        select(next)
    }
}

private struct PresetRows: View {
    @Environment(\.studio) private var studio
    let roles: [String: TicketRole]
    var edit: ((String) -> Void)?

    var body: some View {
        ForEach(RunRole.tripOrder, id: \.self) { role in
            HStack {
                Image(systemName: RunRole.symbol(role)).foregroundColor(studio.colors.accent)
                    .frame(width: studio.row, height: studio.row)
                    .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
                Text(role.roleTitle).frame(minWidth: 112, alignment: .leading).help(RunRole.purpose(role))
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    Text(verbatim: roles[role]?.summary ?? "Choose a model")
                    if role != "manager" || roles[role]?.complete != true {
                        Text("Guidance on Mac only").font(.caption)
                    } else if roles[role]?.provider == "codex" {
                        Text("Phone replies only for recognized questions on a supported, idle Manager. Use the Mac for other input.").font(.caption)
                    } else {
                        Text("Phone guidance requires a compatible live Manager and permission in Mobile access.").font(.caption)
                    }
                }.foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
                Spacer()
                if let edit {
                    Button("Edit") { edit(role) }.desktopAction(.secondary).accessibilityLabel("Edit " + role.roleTitle)
                }
            }.padding(.vertical, studio.rowGap)
        }
    }
}

private struct EditingRole: Identifiable {
    let id: String
    var value: TicketRole
}

private struct TeamEditor: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let edit: TeamEdit
    var forTask = false
    let apply: ([String: TicketRole], J) -> Void
    @Environment(\.dismiss) private var dismiss
    var library = PresetLibrary()
    @State private var roles: [String: TicketRole] = [:]
    @State private var name = ""
    @State private var naming = false
    @State private var role: EditingRole?
    @State private var problem = ""

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text(forTask ? "Choose a team" : edit.replacing == nil ? "New team preset" : "Edit team preset")
                .font(studio.title)
            if naming {
                Text("Team name").font(.headline)
                TextField("Team name", text: $name).textFieldStyle(.roundedBorder)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: studio.gap) {
                    PresetRows(roles: roles) { key in role = EditingRole(id: key, value: roles[key] ?? TicketRole(.null)) }
                    TripExplanation()
                }
            }.frame(minHeight: studio.row * 3, idealHeight: 320, maxHeight: 320)
            Text("Only the Implementer can edit files. Access is checked separately in each project.")
                .foregroundColor(studio.muted)
            if !problem.isEmpty { Text(verbatim: problem).foregroundColor(studio.colors.warning) }
            Divider()
            HStack {
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                if forTask && !naming {
                    Button("Save as preset…") { naming = true }.disabled(library.presets == nil)
                    Button("Use for setup") { apply(roles, .null) }.desktopAction(.primary)
                        .disabled(roles.values.contains { !$0.complete } || roles.count != RunRole.tripOrder.count)
                } else {
                    if forTask { Button("Back") { naming = false } }
                    Button(edit.replacing == nil ? (forTask ? "Save and use" : "Save preset") : "Save new revision") {
                        let previous = edit.replacing
                        let preset = TeamPreset(id: previous?.id ?? UUID(), name: name.trimmingCharacters(in: .whitespacesAndNewlines),
                                                revision: (previous?.revision ?? 0) + 1, roles: roles)
                        if let issue = library.save(preset, replacing: previous) { problem = issue }
                        else { apply(roles, preset.reference) }
                    }.desktopAction(.primary)
                }
            }
        }
        .frame(width: 560).padding(studio.inset).interactiveDismissDisabled().desktopDialog()
        .onAppear {
            if roles.isEmpty {
                roles = edit.roles
                name = edit.name
                naming = !forTask || !name.isEmpty
            }
        }
        .sheet(item: $role) { item in
            RoleDialog(model: model, key: item.id, value: item.value) { roles[item.id] = $0; role = nil }
        }
    }
}

private struct RoleDialog: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let key: String
    @State var value: TicketRole
    let save: (TicketRole) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Label("Edit " + key.roleTitle, systemImage: RunRole.symbol(key)).font(studio.title)
            Text(RunRole.purpose(key)).foregroundColor(studio.muted)
            ScrollView {
                TicketRoleFields(model: model, role: key, value: $value).studioCard().padding(1)
            }.frame(minHeight: studio.row * 4, idealHeight: 260, maxHeight: 360)
            if !value.complete { Text("Choose a tool, model and effort.").foregroundColor(studio.colors.warning) }
            HStack {
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button("Use for " + key.roleTitle) { save(value) }.disabled(!value.complete).desktopAction(.primary)
            }
        }.frame(width: 460).padding(studio.inset).interactiveDismissDisabled().desktopDialog()
    }
}
