import SwiftUI
import UniformTypeIdentifiers

@MainActor
struct CompatibilityUpdates: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @Binding var status: J
    let changed: () -> Void
    @State private var importing = false
    @State private var running = false
    @State private var notice = ""
    @State private var error = ""

    private var controlsDisabled: Bool {
        running || model.readOnly || model.busy || model.pending != nil || model.confirmation != nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Label("Supported versions", systemImage: "checkmark.shield").font(.title3.bold())
                DesktopHelp("Compatibility updates", "Online checks download signed information from GitHub. To update offline, import compatibility.signed.json from AgentPane’s compatibility releases. Offline copies can miss withdrawn support. Checks won’t install a CLI or grant project access.")
                Spacer()
                if running { ProgressView().controlSize(.small) }
                Button("Reload saved status") { run(Self.statusRequest) }
                    .desktopAction(.secondary).disabled(controlsDisabled)
                    .help("Read the current status from the local service.")
            }
            Text("AgentPane can download a signed list of supported versions from GitHub. It won’t install tools or grant project access.")
            if !status.isNull {
                Text(verbatim: summary).font(.callout).foregroundColor(studio.muted)
                if status["expired"].flag {
                    Label("This list expired. Check for updates or import a new signed file.", systemImage: "exclamationmark.triangle")
                        .foregroundColor(studio.colors.warning)
                }
                if !status["problem"].text.isEmpty {
                    StudioBadge("Update needs attention", .pending)
                    Text("Reload saved status before trying another update.")
                    StudioDisclosure("Technical details") {
                        Text(verbatim: status["problem"].text).font(.callout.monospaced()).textSelection(.enabled)
                    }
                }
            }
            HStack {
                Button("Check for updates") {
                    run(DesktopRequest(path: "/api/compatibility/refresh", body: .object([:])))
                }.desktopAction(.primary).help("Free. Checks GitHub for supported CLI versions without contacting a model.")
                Button("Import signed file…") { importing = true }.desktopAction(.secondary)
            }.disabled(controlsDisabled)
            if !status.isNull {
                Divider()
                Toggle("Check GitHub daily", isOn: Binding(get: { status["automatic"].flag }, set: { value in
                    run(DesktopRequest(path: "/api/compatibility/settings", body: ["automatic": .bool(value)]))
                })).disabled(controlsDisabled)
            }
            if case .bool = status["local_checks"] {
                Toggle("Test new tool versions on this Mac", isOn: Binding(get: { status["local_checks"].flag }, set: { value in
                    run(DesktopRequest(path: "/api/compatibility/settings",
                                       body: ["automatic": status["automatic"], "local_checks": .bool(value)]))
                })).disabled(controlsDisabled)
                Text("Free checks use temporary files and make no model requests.")
                    .font(.callout).foregroundColor(studio.muted)
            }
            if !error.isEmpty { Label(error, systemImage: "exclamationmark.triangle").foregroundColor(studio.colors.bad) }
            if !notice.isEmpty { Label(notice, systemImage: "checkmark.circle").foregroundColor(studio.colors.good) }
        }
        .fixedSize(horizontal: false, vertical: true)
        .studioCard()
        .task(id: model.readOnly) {
            guard !model.readOnly else { return }
            await perform(Self.statusRequest)
        }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.json]) { result in
            do {
                let url = try result.get()
                let access = url.startAccessingSecurityScopedResource()
                defer { if access { url.stopAccessingSecurityScopedResource() } }
                let file = try Self.readFile(url)
                run(DesktopRequest(path: "/api/compatibility/import", body: ["envelope": .string(file)]))
            } catch let failure as CocoaError where failure.code == .userCancelled {
                return
            } catch {
                notice = ""
                self.error = "Choose a readable signed JSON file up to 512 KB."
            }
        }
    }

    static let statusRequest = DesktopRequest(path: "/api/compatibility", body: nil)

    static func readFile(_ url: URL) throws -> String {
        guard url.isFileURL, try url.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile == true
        else { throw DesktopError.invalid }
        let file = try FileHandle(forReadingFrom: url)
        defer { try? file.close() }
        guard let data = try file.read(upToCount: DesktopRequest.compatibilityLimit + 1),
              data.count <= DesktopRequest.compatibilityLimit, let text = String(data: data, encoding: .utf8),
              !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { throw DesktopError.invalid }
        return text
    }

    private var summary: String {
        let checked = status["last_checked_at"]
        let updated = status["updated_at"]
        let expires = status["expires_at"]
        let source = updated.isNull ? "Signed compatibility update" : "Signed update saved " + updated.localTime
        return [status["sequence"].isNull ? "Included with AgentPane" : source,
                checked.isNull ? "Never checked online" : "Last online check " + checked.localTime,
                expires.isNull ? nil : (status["expired"].flag ? "Expired " : "Expires ") + expires.localTime]
            .compactMap { $0 }.joined(separator: " · ")
    }

    private func run(_ request: DesktopRequest) {
        let identity = model.identity
        Task {
            guard identity == model.identity, model.page == .providers, model.providerTab == .overview else { return }
            await perform(request)
        }
    }

    private func perform(_ request: DesktopRequest) async {
        guard !running, !model.readOnly else { return }
        let identity = model.identity
        running = true
        error = ""
        notice = ""
        defer { running = false }
        do {
            let next = try await model.compatibility(request)
            guard identity == model.identity, !Task.isCancelled else { return }
            let imported = request.path == "/api/compatibility/import"
            let online = request.path == "/api/compatibility/refresh"
            // Opening Overview establishes a baseline. It must not cancel a local check.
            let firstRead = status.isNull
            let updated = firstRead ? (imported || online) :
                ["sequence", "expired", "conversation_versions", "local_checks"].contains { next[$0] != status[$0] }
            status = next
            if updated { changed() }
            if (imported || online) && next["problem"].isNull && !next["expired"].flag {
                let source = imported ? "Signed file imported." : "Checked GitHub for signed updates."
                if firstRead {
                    notice = source + " Check installed tools again to see current support."
                } else {
                    notice = source + (updated ? " Support changed. Check installed tools again." : " Support is unchanged.")
                }
            }
        } catch {
            guard identity == model.identity, !Task.isCancelled else { return }
            switch error {
            case DesktopError.unsupported:
                self.error = "Update AgentPane and restart the service to use compatibility updates."
            case DesktopError.refused where request.path == "/api/compatibility/import":
                self.error = "Couldn’t accept this update. Choose the latest signed file from AgentPane."
            case DesktopError.refused where request.path == "/api/compatibility/refresh":
                self.error = "Couldn’t download a verified update. Check your connection or import a signed file."
            default:
                self.error = "Couldn’t confirm the compatibility status. Check the service and choose Reload saved status before trying again."
            }
        }
    }
}

// Compare release metadata only. Eligibility for an actual launch still comes
// from the service after it inspects the installed binary and project profile.
struct ProviderUpgrade: View {
    @Environment(\.studio) private var studio
    let installations: [J]
    let state: J
    let conversationVersions: [String]?
    @State private var provider = "codex"
    @State private var proposals: [String: String] = [:]

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Label("Compare tool versions", systemImage: "cpu").font(.title3.bold())
            Text("Compare without installing anything or contacting an agent.").foregroundColor(studio.muted)
            Picker("AI tool", selection: $provider) {
                ForEach(["codex", "claude", "agy"], id: \.self) { id in
                    Text(WorkspaceTicket.providerName(id)).tag(id)
                }
            }.pickerStyle(.segmented).labelsHidden()
            if let installation = installations.first(where: { $0["provider"].text == provider }) {
                UpgradeCheck(installation: installation, state: state, conversationVersions: conversationVersions,
                             proposed: Binding(get: { proposals[provider] ?? "" }, set: { proposals[provider] = $0 }))
                    .id(provider)
            } else {
                Text("Check this tool again to see compatible versions. This is free.")
            }
        }
        .studioCard()
        .onAppear {
            if !installations.contains(where: { $0["provider"].text == provider }),
               let first = installations.first { provider = first["provider"].text }
        }
    }
}

private struct UpgradeCheck: View {
    @Environment(\.studio) private var studio
    let installation: J
    let state: J
    let conversationVersions: [String]?
    @Binding var proposed: String
    @State private var submitted: String?

    var body: some View {
        let installed = installation["executable_version"].text
        let provider = installation["provider"].text
        if installed.isEmpty {
            StudioBadge("Installed version unknown", .pending)
        } else {
            Text(verbatim: "Installed · \(installed)").font(.body.monospaced()).textSelection(.enabled)
        }
        Text("Version to compare").font(.headline)
        HStack {
            TextField("For example, 1.2.3", text: $proposed)
                .onSubmit { submitted = proposed }
            Button("Compare") { submitted = proposed }
                .desktopAction(.primary).disabled(proposed.isEmpty)
        }
        if submitted == proposed {
            if let version = UpgradePreview.version(proposed, provider: provider) {
                Divider()
                Text(verbatim: UpgradePreview.advice(version, installation: installation,
                                                     conversationVersions: conversationVersions))
                    .font(.headline).fixedSize(horizontal: false, vertical: true)
                Text(verbatim: "Proposed · " + version).textSelection(.enabled)
                Text("TRIP · \(UpgradePreview.status(version, versions: installation["trip_supported_versions"]))")
                Text("Single agent · \(UpgradePreview.status(version, versions: installation["writer_supported_versions"]))")
                if provider == "codex" {
                    let chat = ConversationSupport.status(provider: provider, version: version, versions: conversationVersions)
                    Text(verbatim: "Chat · " + chat)
                }
                let projects = UpgradePreview.projects(state, provider: provider)
                if !projects.isEmpty {
                    StudioDisclosure("Projects using this tool (\(projects.count))") {
                        ForEach(projects) { project in
                            Text(verbatim: "\(project.name) · \(project.roles.joined(separator: ", "))")
                                .textSelection(.enabled)
                        }
                    }
                }
                if version != installed {
                    Text("After updating, check the tool again. Review affected teams in Project setup.")
                        .font(.callout).foregroundColor(studio.muted)
                }
                if provider == "codex" {
                    Text("Chat profiles are separate. Review them in Chat before changing versions. A saved session may no longer resume.")
                        .font(.callout).foregroundColor(studio.muted)
                }
            } else {
                Text("Enter a version such as 1.2.3 or paste the selected tool’s version output.")
                    .foregroundColor(studio.colors.warning)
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
            return "No verified version list available."
        }
        return list.contains(.string(version))
            ? "Compatible version."
            : "Not checked yet. AgentPane can test the installed version on this Mac."
    }

    static func advice(_ version: String, installation: J, conversationVersions: [String]?) -> String {
        let installed = installation["executable_version"].text
        if installed == version { return "You already have this version." }
        let trip = installation["trip_supported_versions"].items
        let writer = installation["writer_supported_versions"].items
        guard !trip.isEmpty, !writer.isEmpty, (trip + writer).allSatisfy({ !$0.text.isEmpty }) else {
            return "Check this tool again to see which features work on this Mac."
        }
        let proposed = J.string(version)
        let current = J.string(installed)
        let losesMode = (trip.contains(current) && !trip.contains(proposed)) ||
            (writer.contains(current) && !writer.contains(proposed)) ||
            (installation["provider"] == "codex" && conversationVersions?.contains(installed) == true
                && conversationVersions?.contains(version) == false)
        if losesMode { return "Keep your current tool until active tasks finish. Some features need another check after updating." }
        if !trip.contains(proposed) && !writer.contains(proposed) {
            return "This release needs local checks for both coding modes."
        }
        if trip.contains(proposed) != writer.contains(proposed) {
            return "One coding mode needs a local check after updating."
        }
        return "Both coding modes are compatible."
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
                $0 == "single_agent" ? "Single agent" : desktopWords($0).capitalized
            }
            return Project(id: project.id, name: project["display_name"].text, roles: names)
        }
    }
}
