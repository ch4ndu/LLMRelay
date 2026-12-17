import SwiftUI

// Compare release metadata only. Eligibility for an actual launch still comes
// from the service after it inspects the installed binary and project profile.
struct ProviderUpgrade: View {
    let installations: [J]
    let state: J
    @State private var provider = "codex"

    var body: some View {
        GroupBox {
            VStack(alignment: .leading, spacing: 10) {
                Text("Before you update").font(.headline)
                Picker("CLI", selection: $provider) {
                    ForEach(["codex", "claude", "agy"], id: \.self) { id in
                        Text(WorkspaceTicket.providerName(id)).tag(id)
                    }
                }.pickerStyle(.segmented).labelsHidden()
                if let installation = installations.first(where: { $0["provider"].text == provider }) {
                    UpgradeCheck(installation: installation, state: state).id(provider)
                }
            }.padding(6).frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

private struct UpgradeCheck: View {
    let installation: J
    let state: J
    @State private var proposed = ""
    @State private var submitted: String?

    var body: some View {
        let installed = installation["executable_version"].text
        let provider = installation["provider"].text
        Text(verbatim: installed.isEmpty ? "Installed version unknown" : "Installed · \(installed)")
        HStack {
            TextField("Proposed version", text: $proposed)
                .onSubmit { submitted = proposed }
            Button("Check update compatibility") { submitted = proposed }
                .disabled(proposed.isEmpty)
        }
        Text("Compare with this service’s reviewed versions. This check never installs software or calls a model.")
            .font(.callout).foregroundColor(.secondary)
        if submitted == proposed {
            if let version = UpgradePreview.version(proposed, provider: provider) {
                Text(verbatim: "Proposed · \(version)").font(.headline)
                Text("TRIP · \(UpgradePreview.status(version, versions: installation["trip_supported_versions"]))")
                Text("Single agent · \(UpgradePreview.status(version, versions: installation["writer_supported_versions"]))")
                if version == installed {
                    Text("This version is already installed. See the supported versions and sign-in details below.")
                }
                let projects = UpgradePreview.projects(state, provider: provider)
                Text("Projects to review (\(projects.count))").font(.headline)
                Text("Includes TRIP setup, open tickets and saved writers. After changing the CLI, verify and publish affected TRIP roles. Verify and activate each affected Single agent writer separately.")
                    .font(.callout).foregroundColor(.secondary)
                ForEach(projects) { project in
                    Text(verbatim: "\(project.name) · \(project.roles.joined(separator: ", "))")
                        .textSelection(.enabled)
                }
            } else {
                Text("Enter a version such as 1.2.3 or paste the selected CLI’s version output.")
                    .foregroundColor(.orange)
            }
        }
    }
}

enum UpgradePreview {
    struct Project: Identifiable {
        let id: String
        let name: String
        let roles: [String]
    }

    static func version(_ input: String, provider: String) -> String? {
        var value = input.trimmingCharacters(in: .whitespacesAndNewlines)
        guard value.utf8.count <= 128 else { return nil }
        if provider == "codex" && value.hasPrefix("codex-cli ") { value.removeFirst("codex-cli ".count) }
        if provider == "claude" && value.hasSuffix(" (Claude Code)") { value.removeLast(" (Claude Code)".count) }
        if value.hasPrefix("v") { value.removeFirst() }
        guard value.range(of: #"^[0-9]+\.[0-9]+\.[0-9]+(?:[-+][a-zA-Z0-9.+-]+)?$"#, options: .regularExpression) != nil
        else { return nil }
        switch provider {
        case "codex": return "codex-cli \(value)"
        case "claude": return "\(value) (Claude Code)"
        case "agy": return value
        default: return nil
        }
    }

    static func status(_ version: String, versions: J) -> String {
        let list = versions.items
        guard !list.isEmpty, list.allSatisfy({ !$0.text.isEmpty }) else {
            return "Compatibility unknown. The service supplied no verified list of versions."
        }
        return list.contains(.string(version))
            ? "Reviewed version. Project verification is required."
            : "No reviewed support. Use a listed version or a compatible LLMRelay release."
    }

    static func projects(_ state: J, provider: String) -> [Project] {
        var roles: [String: Set<String>] = [:]
        for project in state["projects"].items {
            for role in RunRole.tripOrder where project["settings"]["roles"][role]["provider"].text == provider {
                roles[project.id, default: []].insert(role)
            }
        }
        for setup in state["trip_setups"].items where !["aborted", "superseded", "activated"].contains(setup["state"].text) {
            for selection in setup["selected_profiles"].items where selection["selection_state"] == "selected" &&
                selection["profile"]["provider"].text == provider && RunRole.tripOrder.contains(selection["role"].text) {
                roles[setup["project_id"].text, default: []].insert(selection["role"].text)
            }
        }
        for execution in state["workflow_execution"].items {
            for profile in execution["profiles"].items {
                let writer = profile["current_revision"]
                if writer["purpose"] == "workspace_writer" && writer["provider"].text == provider {
                    roles[execution["project_id"].text, default: []].insert("single_agent")
                }
            }
        }
        for ticket in state["tasks"].items where !ticket["archived"].flag &&
            !["done", "cancelled"].contains(ticket["lifecycle"].text) {
            let id = ticket["project_id"].text
            if ticket["workflow"]["family"] == "single_agent" {
                if ticket["workflow"]["selected_profile_revision"]["provider"].text == provider {
                    roles[id, default: []].insert("single_agent")
                }
                continue
            }
            let settings = ticket["role_settings"].items
            for role in RunRole.tripOrder {
                let rows = settings.filter { $0["role"].text == role }
                    .sorted { ($0["revision"].number ?? 0) > ($1["revision"].number ?? 0) }
                // A pending switch can leave a previous provider running on this role.
                let selected = rows.first?["config"] ?? ticket["role_overrides"][role]
                let effective = rows.first { !$0["effective_generation_id"].text.isEmpty }
                if selected["provider"].text == provider || effective?["config"]["provider"].text == provider {
                    roles[id, default: []].insert(role)
                }
            }
        }
        return state["projects"].items.compactMap { project in
            guard let used = roles[project.id] else { return nil }
            let names = (RunRole.tripOrder + ["single_agent"]).filter(used.contains).map {
                $0 == "single_agent" ? "Single agent writer" : desktopWords($0).capitalized
            }
            return Project(id: project.id, name: project["display_name"].text, roles: names)
        }
    }
}
