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

struct PresetLibrary: DynamicProperty {
    @AppStorage("taskdeck.teamPresets.v1") private var encoded = Data()

    private var all: [TeamPreset]? {
        if encoded.isEmpty { return [] }
        guard let rows = try? JSONDecoder().decode([TeamPreset].self, from: encoded),
              rows.allSatisfy(\.valid), Set(rows.map(\.id)).count == rows.count else { return nil }
        return rows
    }

    var presets: [TeamPreset]? { all?.filter { $0.archived != true } }
    var archived: [TeamPreset] { all?.filter { $0.archived == true } ?? [] }

    func save(_ preset: TeamPreset, replacing prior: TeamPreset? = nil, archive: Bool = false) -> String? {
        guard preset.valid, var rows = all else { return "Review the name and all six roles before saving." }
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
        guard let data = try? JSONEncoder().encode(rows) else { return "Couldn’t save these choices." }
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
    @ObservedObject var model: DesktopModel
    var library = PresetLibrary()
    @State private var editing: TeamEdit?
    @State private var archive: TeamPreset?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                HStack {
                    Text("Team presets").font(.title.bold())
                    Spacer()
                    Button("New preset") { editing = TeamEdit(roles: TeamPreset.recommended) }
                        .desktopAction(.primary).disabled(library.presets == nil)
                }
                Text("Reuse a TRIP team across projects on this Mac. Each project keeps its own access checks and permissions.")
                    .foregroundColor(.secondary)
                TripExplanation()
                if let presets = library.presets {
                    if presets.isEmpty {
                        Text("Start with the recommended team or copy an existing project team.").font(.headline)
                    }
                    ForEach(presets) { preset in
                        GroupBox {
                            VStack(alignment: .leading, spacing: 10) {
                                HStack {
                                    Text(verbatim: preset.name).font(.headline)
                                    Text("Revision \(preset.revision)").foregroundColor(.secondary)
                                    Spacer()
                                    Button("Edit") {
                                        editing = TeamEdit(roles: preset.roles, name: preset.name, replacing: preset)
                                    }.disabled(preset.revision == .max)
                                    Button("Duplicate") { editing = TeamEdit(roles: preset.roles, name: preset.name + " copy") }
                                    Button("Archive…") { archive = preset }
                                }
                                PresetRows(roles: preset.roles)
                            }.padding(8)
                        }
                    }
                    if !library.archived.isEmpty {
                        DisclosureGroup("Archived teams") {
                            ForEach(library.archived) { item in
                                HStack {
                                    Text(verbatim: item.name)
                                    Text("Revision \(item.revision)").foregroundColor(.secondary)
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
                                }.padding(.vertical, 4)
                            }
                        }
                    }
                    DisclosureGroup("Copy from a project") {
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
                            .font(.caption).foregroundColor(.secondary)
                    }
                } else {
                    Text("Couldn’t read your saved teams. Your presets are unchanged.").foregroundColor(.orange)
                }
            }.frame(maxWidth: 800, alignment: .leading).padding(24)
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
            Text(verbatim: name).lineLimit(1)
            Spacer()
            Button("Copy to presets") { editing = TeamEdit(roles: roles, name: name) }
        }.padding(.vertical, 4)
    }
}

struct TaskTeamPicker: View {
    @ObservedObject var model: DesktopModel
    let defaults: [String: TicketRole]
    @Binding var roles: [String: TicketRole]
    @Binding var reference: J
    var forSetup = false
    var library = PresetLibrary()
    @State private var editing: TeamEdit?

    private var resolved: [String: TicketRole] { defaults.merging(roles) { _, selected in selected } }
    private var label: String {
        if !reference.isNull { return reference["name"].text + " · v" + String(reference["revision"].number ?? 0) }
        if roles.isEmpty { return defaults.isEmpty ? "Choose a team" : "Current team" }
        return roles == TeamPreset.recommended ? "Recommended · Codex" : "Custom team"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            VStack(alignment: .leading, spacing: 5) {
                Text("Team preset").font(.headline)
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
                .accessibilityLabel("Team preset")
            }.frame(maxWidth: .infinity, alignment: .leading)
            if library.presets == nil { Text("Saved presets unavailable. Review the selected roles.").foregroundColor(.orange) }
            HStack {
                Text(verbatim: Set(resolved.values.map { providerName($0.provider) }).sorted().joined(separator: " · "))
                    .font(.caption).foregroundColor(.secondary).lineLimit(1)
                Spacer()
                if forSetup {
                    Button("Customize team…") { editing = TeamEdit(roles: resolved.isEmpty ? TeamPreset.recommended : resolved) }
                }
            }
            if forSetup, let notice = resolved["manager"]?.managerWatchNotice {
                Text(verbatim: notice)
                    .font(.caption).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            DisclosureGroup("Review roles") { PresetRows(roles: resolved) }
            if !forSetup && resolved != defaults {
                Text("This team no longer matches Project setup. Choose Current team or recheck the preset in Project setup.")
                    .foregroundColor(.red).fixedSize(horizontal: false, vertical: true)
            }
        }
        .sheet(item: $editing) { edit in
            TeamEditor(model: model, edit: edit, forTask: true) { choices, preset in
                select(choices, preset)
                editing = nil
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
    var body: some View {
        DisclosureGroup("How does TRIP work?") {
            VStack(alignment: .leading, spacing: 10) {
                Text("The team plans, edits and reviews a change. Follow the work in Watch. You decide whether to accept the result.")
                ForEach(RunRole.tripOrder, id: \.self) { role in
                    HStack(alignment: .top, spacing: 10) {
                        Image(systemName: RunRole.symbol(role)).frame(width: 18).foregroundColor(RunRole.color(role))
                        Text(role.roleTitle).fontWeight(.medium).frame(width: 118, alignment: .leading)
                        Text(RunRole.purpose(role)).foregroundColor(.secondary)
                    }
                }
            }.fixedSize(horizontal: false, vertical: true).padding(.vertical, 10)
        }
    }
}

private struct PresetRows: View {
    let roles: [String: TicketRole]
    var edit: ((String) -> Void)?

    var body: some View {
        ForEach(RunRole.tripOrder, id: \.self) { role in
            HStack {
                Image(systemName: RunRole.symbol(role)).foregroundColor(RunRole.color(role)).frame(width: 17)
                Text(role.roleTitle).frame(minWidth: 112, alignment: .leading).help(RunRole.purpose(role))
                Text(verbatim: roles[role]?.summary ?? "Choose a model").foregroundColor(.secondary).lineLimit(2)
                Spacer()
                if let edit {
                    Button("Edit") { edit(role) }.accessibilityLabel("Edit " + desktopWords(role).capitalized)
                }
            }.padding(.vertical, 3)
        }
    }
}

private struct EditingRole: Identifiable {
    let id: String
    var value: TicketRole
}

private struct TeamEditor: View {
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
        VStack(alignment: .leading, spacing: 16) {
            Text(forTask ? "Choose a team" : edit.replacing == nil ? "New team preset" : "Edit team preset")
                .font(.title2.bold())
            if naming { TextField("Team name", text: $name).textFieldStyle(.roundedBorder) }
            ScrollView {
                VStack(alignment: .leading, spacing: 7) {
                    PresetRows(roles: roles) { key in role = EditingRole(id: key, value: roles[key] ?? TicketRole(.null)) }
                    TripExplanation()
                }
            }.frame(height: 290)
            Text("Only the Implementer can edit files. Access is checked separately in each project.")
                .foregroundColor(.secondary)
            if !problem.isEmpty { Text(verbatim: problem).foregroundColor(.orange) }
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
        .frame(width: 560).padding(24).interactiveDismissDisabled().desktopDialog()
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
    @ObservedObject var model: DesktopModel
    let key: String
    @State var value: TicketRole
    let save: (TicketRole) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Edit " + desktopWords(key).capitalized).font(.title2.bold())
            Text(RunRole.purpose(key)).foregroundColor(.secondary)
            TicketRoleFields(model: model, role: key, value: $value)
            if !value.complete { Text("Choose a provider, model and effort.").foregroundColor(.orange) }
            HStack {
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button("Use selection") { save(value) }.disabled(!value.complete).desktopAction(.primary)
            }
        }.frame(width: 460).padding(22).interactiveDismissDisabled().desktopDialog()
    }
}
