import SwiftUI

extension J {
    var validStartingBranch: Bool {
        let name = text
        let bytes = name.utf8.count
        guard (1...255).contains(bytes), !name.hasPrefix("-"), !name.contains(".."),
              !((bytes == 40 || bytes == 64) && name.allSatisfy { $0.isASCII && $0.isHexDigit }),
              !name.lowercased().hasPrefix("refs/"), !name.lowercased().hasPrefix("agentpane/task-"),
              !["HEAD", "FETCH_HEAD", "ORIG_HEAD", "MERGE_HEAD", "REBASE_HEAD", "BISECT_HEAD",
                "CHERRY_PICK_HEAD", "REVERT_HEAD", "AUTO_MERGE", "MERGE_AUTOSTASH", "BISECT_EXPECTED_REV",
                "NOTES_MERGE_PARTIAL", "NOTES_MERGE_REF"]
                .contains(name.uppercased()), !sensitivePermissionText(name) else { return false }
        let allowed = CharacterSet.alphanumerics.union(.nonBaseCharacters).union(CharacterSet(charactersIn: "._-/"))
        return name.unicodeScalars.allSatisfy { allowed.contains($0) && !$0.properties.isDefaultIgnorableCodePoint } &&
            name.components(separatedBy: "/").allSatisfy {
                !$0.isEmpty && !$0.hasPrefix(".") && !$0.hasSuffix(".") && !$0.lowercased().hasSuffix(".lock")
            }
    }

    var validTaskBranch: Bool {
        let prefix = "agentpane/task-"
        return text.hasPrefix(prefix) && text.utf8.count <= 255 && text.count > prefix.count && !sensitivePermissionText(text) &&
            text.dropFirst(prefix.count).allSatisfy { $0.isASCII && ($0.isNumber || $0.isLetter || "-_".contains($0)) }
    }

    // Swift String equality normalizes Unicode. Git identifies a ref by its bytes.
    func sameBranch(_ other: J) -> Bool {
        validStartingBranch && text.utf8.elementsEqual(other.text.utf8)
    }

    func matchesStartingBranch(_ command: J) -> Bool {
        guard let branch = command.fields["starting_branch"] else { return fields["starting_branch"] == nil }
        return branch.sameBranch(self["starting_branch"])
    }

    func matchesBranches(_ query: J) -> Bool {
        guard fields.count == 6, query.fields.count == 1, query["project_id"].present,
              self["project_id"].text.utf8.elementsEqual(query["project_id"].text.utf8),
              let version = self["version"].number, version >= 0,
              fields["default_branch"] == J.null || self["default_branch"].validStartingBranch,
              case .array(let names) = self["branches"], names.count <= 256, case .bool = self["truncated"],
              self["reason"] == "" || setupLine(self["reason"].text, limit: 4096) else { return false }
        var seen = Set<String>()
        var previous = ""
        for name in names {
            guard name.validStartingBranch, seen.insert(name.text.lowercased()).inserted,
                  previous.utf8.lexicographicallyPrecedes(name.text.utf8) else { return false }
            previous = name.text
        }
        return true
    }

    func offersBranch(_ branch: J) -> Bool {
        guard case .bool = self["truncated"], case .array(let names) = self["branches"],
              names.count <= 256, branch.validStartingBranch else { return false }
        return names.contains { $0.text.utf8.elementsEqual(branch.text.utf8) }
    }

    func confirmsStartingBranch(_ command: J, task: J) -> Bool {
        guard let branch = command.fields["starting_branch"] else {
            return task["workspace_mode"] == "main_checkout" && task["workflow"]["workspace_mode"] == "main_checkout"
        }
        let plan = workspacePlan(for: task)
        return plan.fields["task_branch"] != nil && branch.sameBranch(plan["branch"])
    }
}

struct LocalBranches {
    private var repository: J = .null
    private var generation: UUID?
    private(set) var reply: J = .null
    private(set) var failed = false
    let refresh = UUID()

    @MainActor func current(_ project: J, model: DesktopModel) -> Bool {
        generation == model.binding.generation && repository.matches(project, "id", "repository_identity", "repository_path") &&
            reply["project_id"] == project["id"] && !model.readOnly
    }

    @MainActor func offers(_ name: String, project: J, model: DesktopModel) -> Bool {
        current(project, model: model) && reply.offersBranch(.string(name))
    }

    @MainActor mutating func loaded(_ value: J, project: J, model: DesktopModel) {
        repository = project
        generation = model.binding.generation
        reply = value
        failed = value.isNull
    }
}

@MainActor
struct StartingBranchPicker: View {
    @ObservedObject var model: DesktopModel
    let project: J
    @Binding var choices: LocalBranches
    @Binding var name: String
    var inheritDefault = false

    private var key: [String] {
        [model.binding.generation.uuidString, project.id, project["repository_identity"].text,
         project["repository_path"].text, choices.refresh.uuidString]
    }

    var body: some View {
        let reply = choices.current(project, model: model) ? choices.reply : J.null
        let names = reply["branches"].items.map(\.text)
        let selected = reply.offersBranch(.string(name))
        let saved = reply["default_branch"]
        VStack(alignment: .leading, spacing: 6) {
            Text(verbatim: "Project default · " + (reply.isNull ? "Unknown" : saved.present ? saved.text : "Choose a branch"))
                .font(.callout)
            Picker("Starting branch", selection: Binding(get: { selected ? name : "" }, set: { value in
                guard choices.offers(value, project: project, model: model), model.confirmation == nil else { return }
                name = value
            })) {
                Text("Choose a local branch").tag("").disabled(true)
                ForEach(names, id: \.self) { value in Text(verbatim: value).tag(value) }
            }.disabled(names.isEmpty)
            if reply["reason"].present { Text(verbatim: reply["reason"].text) }
            if reply.isNull {
                Text(choices.failed ? "Couldn’t verify local branches. Check the linked folder and refresh." : "Checking local branches…")
            } else if names.isEmpty {
                Text("No available local branches. Check this repository and refresh.")
            } else {
                if reply["truncated"].flag {
                    Text("Showing the first \(names.count) verified local branches. Only listed branches can be selected.")
                }
                if saved.present && !reply.offersBranch(saved) {
                    Text("The project default isn’t listed. Choose a branch from the list.")
                }
            }
            if !name.isEmpty && !selected {
                Text(verbatim: "Selected · " + name + " · Unverified. Refresh or choose another branch.")
            }
            Button("Refresh branches") {
                choices = LocalBranches()
            }.desktopAction(.secondary)
            Text("Argus Prime commits changed revisions locally on separate task branches. Your checkout stays where it is. Pushing and creating a pull request require separate permission.")
                .font(.callout).foregroundColor(.secondary)
        }
        .task(id: key) {
            let token = choices.refresh
            let value = try? await model.read("/api/workspace/branches", body: ["project_id": project["id"]])
            guard !Task.isCancelled, token == choices.refresh else { return }
            choices.loaded(value ?? .null, project: project, model: model)
        }
        .onChange(of: reply) { value in
            let branch = value["default_branch"]
            if inheritDefault && name.isEmpty && value.offersBranch(branch) && model.confirmation == nil {
                name = branch.text
            }
        }
    }
}

@MainActor
struct ProjectBranchSettings: View {
    @ObservedObject var model: DesktopModel
    let blocked: Bool
    @State private var choices = LocalBranches()
    @State private var name = ""

    var body: some View {
        let project = model.project
        let reply = choices.reply
        let origin = model.binding
        let available = choices.offers(name, project: project, model: model) &&
            !J.string(name).sameBranch(reply["default_branch"]) && (reply["version"].number ?? Int64.max) < Int64.max
        VStack(alignment: .leading, spacing: 8) {
            Label("Default starting branch", systemImage: "arrow.triangle.branch").font(.headline)
            Text("For future tasks in separate workspaces. Saved tasks and the original folder keep their own starting points.")
            StartingBranchPicker(model: model, project: project, choices: $choices, name: $name, inheritDefault: true)
            Button("Save starting branch…") {
                guard available, model.binding == origin, choices.reply == reply,
                      choices.offers(name, project: project, model: model) else { return }
                let prior = reply["default_branch"].present ? reply["default_branch"].text : "None recorded"
                let command: J = ["kind": "set_starting_branch", "operation_id": .string(UUID().uuidString),
                                  "project_id": project["id"], "expected_version": reply["version"], "branch": .string(name)]
                let detail = [project["display_name"].text, project["repository_path"].text, "Previous default · " + prior,
                              "Starting branch · " + name, "Only future separate tasks inherit this default. No checkout change or push."]
                model.submit("/api/command", body: command, confirm: "Save starting branch", detail: detail.joined(separator: "\n")) { _ in
                    choices = LocalBranches()
                }
            }.desktopAction(.primary).disabled(!available || blocked || model.hasOpenWork || model.preparation != nil)
        }.disabled(model.readOnly || model.busy || model.confirmation != nil || model.pending != nil).studioCard()
    }
}
