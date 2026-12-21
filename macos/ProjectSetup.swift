import SwiftUI

private struct SetupStep: View {
    let number: Int
    let title: String
    let summary: String

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 12) {
                Text("Step \(number) of 4").font(.callout.weight(.medium))
                ForEach(1...4, id: \.self) { index in
                    Capsule().fill(index <= number ? Color.accentColor : Color.secondary.opacity(0.2))
                        .frame(height: 5).accessibilityHidden(true)
                }
            }
            Text(title).font(.title.bold())
            Text(summary).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
        }
    }
}

// Keep unfinished choices on this Mac. Never persist a grant or silently
// restore a command somebody was still editing.
struct ProjectSetupDraft: Codable, Equatable {
    let single: Bool
    let writer: TicketRole
    let profile: String
    let roles: [String: TicketRole]
    let preset: J

    static func key(project: J, identity: DesktopIdentity?) -> String {
        // A service restart invalidates approvals, but keeps these choices.
        let binding = [identity?.instanceKey ?? "", project.id, project["repository_path"].text,
                       project["repository_identity"].text, project["base_revision"].text]
        return "agentpane.setup." + desktopDigest(binding.joined(separator: "\0"))
    }

    func save(_ key: String) {
        guard let data = try? JSONEncoder().encode(self) else { return }
        UserDefaults.standard.set(data, forKey: key)
    }
}

struct ProjectSetupWizard: View {
    @ObservedObject var model: DesktopModel
    let setup: J
    let blocked: Bool
    @State private var choosing = false
    @State private var single = true
    @State private var roles: [String: TicketRole] = [:]
    @State private var preset: J = .null
    @State private var writer = TicketRole.suggestedWriters.first ?? TicketRole(.null)
    @State private var profile = ""
    @State private var restored = false

    private var draftKey: String {
        ProjectSetupDraft.key(project: model.project, identity: model.identity)
    }
    private var draft: ProjectSetupDraft {
        ProjectSetupDraft(single: single, writer: writer, profile: profile, roles: roles, preset: preset)
    }
    private func restore() {
        guard !choosing else { return }
        single = setup.isNull
        guard let data = UserDefaults.standard.data(forKey: draftKey),
              let saved = try? JSONDecoder().decode(ProjectSetupDraft.self, from: data),
              !saved.single || saved.profile.isEmpty || agents.contains(where: { $0["current_revision"].id == saved.profile })
        else { return }
        single = saved.single
        writer = saved.writer
        profile = saved.profile
        roles = saved.roles
        preset = saved.preset
        choosing = true
        restored = true
    }

    private var execution: J { model.state.workflowForProject(model.projectID) }
    private var pending: Bool { !setup.isNull && setup["state"] != "activated" }
    private var defaults: [String: TicketRole] {
        guard !setup.isNull else { return [:] }
        var result = TeamPreset.choices(model.project["settings"]["roles"]) ?? [:]
        if pending {
            for role in setupRoles {
                let saved = TicketRole(setup.selection(role)["profile"])
                if saved.complete { result[role] = saved }
            }
        }
        return result
    }
    private var team: [String: TicketRole] { defaults.merging(roles) { _, choice in choice } }
    private var agents: [J] {
        execution["profiles"].items.filter { $0["current_revision"]["purpose"] == "workspace_writer" }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            if model.preparation != nil {
                Text("Finish the check in progress or stop it before checking another project.").foregroundColor(.orange)
            } else if choosing {
                connection
            } else if execution.canCreateTasks {
                ready
            } else {
                choose
            }
        }
        .onAppear(perform: restore)
        .onChange(of: draft) { if choosing { $0.save(draftKey) } }
    }

    private var choose: some View {
        Group {
            SetupStep(number: 1, title: "How do you want to work?",
                      summary: "Set up one option to start adding tasks. You can add the other later.")
            HStack(alignment: .top, spacing: 12) {
                option(true, icon: "person", title: "Single agent",
                       detail: "One agent edits a separate copy. Good for a small fix with fewer requests.")
                option(false, icon: "person.3", title: "TRIP team",
                       detail: "Six roles plan, edit and check the work. Useful for bigger changes.")
            }.fixedSize(horizontal: false, vertical: true)
            if single {
                Text("You review the changes before applying them. There’s no separate planning team.")
            } else {
                Text("You review the plan before edits begin. The team tests the change, then you review the result. Extra reviews can use more credits.")
                TripExplanation()
            }
            HStack {
                Button("Finish later", action: board).desktopAction(.navigation)
                Spacer()
                Button(!single && pending ? "Continue TRIP setup" : "Continue") { select(single) }
                    .desktopAction(.primary).disabled(blocked)
            }
        }
    }

    private func option(_ one: Bool, icon: String, title: String, detail: String) -> some View {
        let selected = single == one
        return Button { single = one } label: {
            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    Label(title, systemImage: icon).font(.headline)
                    Spacer()
                    Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                        .foregroundColor(selected ? .accentColor : .secondary)
                }
                Text(detail).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
            }.padding(16).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                .background(selected ? Color.accentColor.opacity(0.09) : Color(nsColor: .controlBackgroundColor),
                            in: RoundedRectangle(cornerRadius: 12))
                .overlay(RoundedRectangle(cornerRadius: 12).stroke(selected ? Color.accentColor : Color.secondary.opacity(0.25)))
                .contentShape(Rectangle())
        }.buttonStyle(.plain).accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func select(_ one: Bool) {
        single = one
        if one {
            if let first = agents.first {
                profile = first["current_revision"].id
                writer = TicketRole(first["current_revision"])
            }
        } else if roles.isEmpty && defaults.count < setupRoles.count {
            roles = TeamPreset.recommended.merging(defaults) { _, selected in selected }
        }
        choosing = true
        draft.save(draftKey)
    }

    private var connection: some View {
        Group {
            SetupStep(number: 2, title: single ? "Check the connection" : "Check the team",
                      summary: single ? "Choose an agent that can edit a separate copy." :
                        "The Manager reads the project and suggests tests. Then the team checks that each role can respond.")
            if restored {
                Text("Review your saved choices. We’ll reuse matching results and ask before using credits.")
                    .foregroundColor(.secondary)
            }
            if single {
                if !agents.isEmpty {
                    Picker("Saved agent", selection: $profile) {
                        Text("New agent").tag("")
                        ForEach(agents, id: \.id) { agent in
                            Text(verbatim: agent["display_name"].text).tag(agent["current_revision"].id)
                        }
                    }.onChange(of: profile) { id in
                        if let saved = agents.first(where: { $0["current_revision"].id == id }) {
                            writer = TicketRole(saved["current_revision"])
                        }
                    }
                }
                if profile.isEmpty {
                    TicketRoleFields(model: model, role: "single_agent", value: $writer)
                } else {
                    Text(verbatim: writer.summary)
                    Text("Any saved agent instructions stay in effect.").foregroundColor(.secondary)
                }
                SingleAgentProjectTests(execution: execution)
            } else {
                TaskTeamPicker(model: model, defaults: defaults, roles: $roles,
                               reference: $preset, forSetup: true)
                TripExplanation()
            }
            VStack(alignment: .leading, spacing: 6) {
                Label("Local checks are free", systemImage: "desktopcomputer").font(.headline)
                Text(single ? "You’ll review a test that can use credits before the agent edits a test copy." :
                     "We’ll ask before using credits. Checking the team can take six starts and five follow-ups. Checking work access is a separate step.")
                Button("View tools on this Mac") { model.navigate(.providers) }.desktopAction(.navigation)
            }.padding(16).frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 12))
            HStack {
                Button("Back") {
                    UserDefaults.standard.removeObject(forKey: draftKey)
                    choosing = false
                    restored = false
                }.desktopAction(.navigation)
                Button("Finish later", action: board).desktopAction(.navigation)
                Spacer()
                Button(single ? "Check connection" : "Check team…") {
                    draft.save(draftKey)
                    model.beginProjectSetup(roles: single ? [:] : team, writer: single ? writer : nil,
                                            profile: single ? profile : "")
                }.desktopAction(.primary)
                    .disabled(blocked || (single ? !writer.complete : !setupRoles.allSatisfy { team[$0]?.complete == true }))
            }
        }
    }

    private var ready: some View {
        Group {
            Label("You’re ready to add tasks", systemImage: "checkmark.circle.fill").font(.title.bold())
            Text("\(execution.enabledWorkflows) · Verified for a separate workspace")
            Text(pending && execution.tripReady
                 ? "New tasks still use the verified team while you review its replacement."
                 : "Only verified options appear on new tasks. Original folder access needs its own check.")
                .foregroundColor(.secondary)
            HStack {
                Button(execution.singleAgentReady ? "Manage Single agent" : "Set up Single agent") { select(true) }
                Button(pending ? "Continue TRIP setup" : execution.tripReady ? "Manage TRIP" : "Set up TRIP") { select(false) }
            }.disabled(blocked)
            Divider()
            Text(model.project["queue_paused"].flag
                 ? "Manual starts are on. Start a queued task from the board when you’re ready."
                 : "Automatic starts are on. Queued tasks start when the project has room.")
            Button("Open board", action: board).desktopAction(.primary)
        }
    }

    private func board() {
        model.openOverview(.board, revision: model.state["revision"].text, project: model.projectID)
    }
}

struct SingleAgentProjectTests: View {
    let execution: J

    var body: some View {
        if let config = execution["configurations"].items.first, !config["checks"].items.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                Text("Single agent tests").font(.headline)
                Text("These checks are saved with the project’s current agent settings.").foregroundColor(.secondary)
                ForEach(config["checks"].items, id: \.id) { test in
                    Text(verbatim: test["original_text"].text).font(.body.monospaced()).textSelection(.enabled)
                }
            }
        }
    }
}

struct ProjectSetupProgress: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var run: TaskPreparation
    let setup: J

    private var stage: Int {
        if run.choosingChecks { return 3 }
        if run.selectedChecks || run.checkingAccess || (!run.singleAgent && !setup["proposal"].isNull) { return 4 }
        return 2
    }
    private var title: String {
        if run.blocked { return "Setup paused" }
        if run.choosingChecks { return "What should pass before review?" }
        if run.checkingAccess { return "Verify work access" }
        return run.singleAgent ? "Checking the connection" : "Checking your team"
    }
    private var summary: String {
        if run.blocked { return "Dismiss this message to review your choices and try again. Saved results stay in History." }
        if run.choosingChecks {
            return run.singleAgent ? "Choose an optional test to help you review changes." :
                "Choose at least one project test. The Manager uses these checks to plan how to verify the work."
        }
        if run.checkingAccess {
            return "Check what the agent can do on a real task. This separate check can use credits. Your original folder stays unchanged."
        }
        return "You can leave this page. Checking pauses when a step needs you. Open the terminal to check the tool or test folder."
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            SetupStep(number: stage, title: title, summary: summary)
            if run.choosingChecks && !run.blocked {
                ProjectSetupTests(model: model, run: run)
            } else {
                TimelineView(.periodic(from: .now, by: 15)) { clock in
                    VStack(alignment: .leading, spacing: 16) {
                        TaskPreparationBanner(model: model, run: run, now: clock.date)
                            .background(Color.secondary.opacity(0.09), in: RoundedRectangle(cornerRadius: 12))
                        if !run.singleAgent { roleProgress(now: clock.date) }
                    }
                }
                if run.blocked {
                    HStack {
                        Button("View providers") { model.navigate(.providers) }
                        Button("View history") {
                            model.stopPreparation()
                            model.projectSetupPanel = "History"
                        }
                    }
                }
            }
        }.onAppear { run.advance(model) }
    }

    private func roleProgress(now: Date) -> some View {
        let active = run.liveSession(model)
        let request = active.flatMap { model.state.setupRequest(for: $0) }
        let verifier = run.verifierProgress(model, now: now)
        let prompt = active.flatMap { preparationPrompt($0, now: now) }
        let access = model.teamAccess(model.project)
        let verified = Set(setupRoles.filter { key in
            if run.waitingRole == key { return false }
            if run.checkingAccess { return access.saved && !access.missing.contains(key) }
            return !setup.receipt(key).isNull && TicketRole(setup.selection(key)["profile"]) == run.projectRoles[key]
        })
        let current = run.waitingRole
        return VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(run.checkingAccess ? "Work access" : "Team connections").font(.headline)
                Spacer()
                Text("\(verified.count) of \(setupRoles.count) verified")
            }
            ForEach(setupRoles, id: \.self) { key in
                HStack(spacing: 10) {
                    Image(systemName: RunRole.symbol(key)).foregroundColor(RunRole.color(key)).frame(width: 20)
                    Text(key.roleTitle).fontWeight(.medium)
                    if let member = run.projectRoles[key] {
                        Text(providerName(member.provider)).foregroundColor(.secondary).lineLimit(1)
                            .help(member.summary)
                    }
                    Spacer()
                    Group {
                        if key == current {
                            if run.blocked {
                                Text("Blocked").foregroundColor(.red)
                            } else if let request {
                                let pending = request["actionable"].flag
                                let expired = (request["deadline_at"].timestampDate ?? .distantPast) <= now
                                Text(pending ? (expired ? "Check session" : "Review permission") : "Check delivery")
                                    .foregroundColor(.orange)
                            } else if verifier?.needsReview == true {
                                Text("Check session").foregroundColor(.orange)
                            } else if let verifier {
                                Text(verifier == .closing ? "Saved · Closing" : "Result saved")
                            } else if active == nil {
                                Text(run.waitingSession == nil ? "Starting" : "Waiting")
                            } else if prompt != nil {
                                Text("Check session").foregroundColor(.orange)
                            } else {
                                Text("Running")
                            }
                        } else if verified.contains(key) {
                            Label(run.reusedRoles.contains(key) ? "Reused" : "Verified", systemImage: "checkmark.circle")
                                .foregroundColor(.green)
                        } else {
                            Text("Waiting").foregroundColor(.secondary)
                        }
                    }.frame(width: 160, height: 24, alignment: .trailing)
                }
            }
        }.padding(16).background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 12))
    }
}

private struct ProjectSetupTests: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var run: TaskPreparation
    @State private var approved = ""

    private var skip: Bool { run.singleAgent && run.commands.isEmpty }
    private var issue: String? {
        if !run.current(model) { return "The project changed. Stop setup and review your choices." }
        if skip { return nil }
        if let error = teamCheckIssue(run.commands) { return error }
        if run.singleAgent && (run.commands.count > 32 || run.commands.contains { $0.utf8.count > 4096 }) {
            return "Choose up to 32 tests and keep each command under 4 KB."
        }
        return approved == run.checkText ? nil : "Review the commands and select the checkbox to continue."
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ProjectTestSuggestions(model: model, managerCommands: run.suggestedChecks, text: $run.checkText)
            Text("Review or edit the commands").font(.headline)
            Text("One per line, from the top of the task workspace. Leave out passwords and tokens.")
            TextEditor(text: $run.checkText).font(.body.monospaced()).frame(height: 88)
                .border(Color.secondary.opacity(0.4)).accessibilityLabel("Project test commands")
                .onChange(of: run.checkText) { _ in approved = "" }
            Toggle("Use these exact commands", isOn: Binding(
                get: { !approved.isEmpty && approved == run.checkText },
                set: { approved = $0 ? run.checkText : "" }
            )).disabled(run.commands.isEmpty)
            Text("Saving runs nothing. Approving a run later lets project code execute on your Mac.")
                .foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
            if let issue { Text(issue).foregroundColor(.red) }
            HStack {
                Button("Stop setup") { model.stopPreparation() }
                Spacer()
                Button(skip ? "Continue without a test" : "Save and continue") {
                    guard issue == nil, model.preparation === run else { return }
                    run.useChecks(model)
                }.desktopAction(.primary).disabled(issue != nil || model.busy || model.confirmation != nil)
            }
        }
    }
}

struct ProjectTestSuggestions: View {
    @ObservedObject var model: DesktopModel
    let managerCommands: [String]
    @Binding var text: String
    @State private var suggestions: [J] = []
    @State private var loading = true
    @State private var issue = ""

    private var key: [String] {
        [model.state["incarnation"].text, model.project.id, model.project["base_revision"].text]
    }
    private var rows: [J] {
        let local = Set(suggestions.map { $0["command"].text })
        return suggestions + managerCommands.filter { !local.contains($0) }.map {
            ["source": "Manager", "command": .string($0), "purpose": "Review this suggestion before using it"]
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if loading {
                Text("Looking for tests in the saved commit…")
            } else if rows.isEmpty {
                Text("No suggested tests. Look in the project’s README or ask a teammate which command to use.")
            }
            if !issue.isEmpty { Text(issue).foregroundColor(.orange) }
            GuideChooser(project: model.project, paths: .constant(""), model: model, previewOnly: true)
            ForEach(Array(rows.enumerated()), id: \.offset) { _, item in
                let command = item["command"].text
                let included = text.components(separatedBy: .newlines).contains(command)
                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(verbatim: item["source"].text + " · " + item["purpose"].text)
                            .foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
                        Text(verbatim: command).font(.body.monospaced()).textSelection(.enabled)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer()
                    Button(included ? "Added" : "Add test") {
                        if !text.isEmpty && !text.hasSuffix("\n") { text += "\n" }
                        text += command
                    }.disabled(included)
                }.padding(12).background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 12))
            }
        }.task(id: key) { await inspect() }
    }

    private func inspect() async {
        suggestions = []
        issue = ""
        loading = true
        let current = key
        let request: J = ["kind": "test_suggestions", "project_id": model.project["id"],
                          "base_revision": model.project["base_revision"]]
        do {
            let result = try await model.read("/api/project-inspection", body: request)
            guard !Task.isCancelled, current == key else { return }
            suggestions = result["suggestions"].items.filter { $0["command"].present && teamCheckIssue([$0["command"].text]) == nil }
        } catch {
            guard !Task.isCancelled, current == key else { return }
            issue = "Couldn’t read test suggestions. You can still enter a command below."
        }
        loading = false
    }
}
