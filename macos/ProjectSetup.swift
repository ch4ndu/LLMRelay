import SwiftUI

private struct SetupStep: View {
    @Environment(\.studio) private var studio
    let number: Int
    let single: Bool
    let title: String
    let summary: String

    var body: some View {
        let steps = ["Workflow", "Tools", single ? "Agent" : "Team", "Review", "Enable"]
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack(spacing: 8) {
                ForEach(steps.indices, id: \.self) { index in
                    VStack(alignment: .leading, spacing: 8) {
                        Text((index + 1 < number ? "✓ " : "\(index + 1) ") + steps[index])
                            .fontWeight(index + 1 == number ? .bold : .regular)
                            .foregroundColor(index < number ? studio.colors.accent : studio.muted)
                        Rectangle().fill(index < number ? studio.colors.accent : studio.border).frame(height: 3)
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            VStack(alignment: .leading, spacing: 6) {
                Text("STEP \(number) OF 5").font(.caption.bold()).tracking(1.3).foregroundColor(studio.colors.accent)
                Text(title).font(studio.title)
                Text(summary).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
            }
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
    private enum Step { case workflow, tools, assignment }
    @Environment(\.studio) private var studio
    @State private var toolsVisit = UUID()
    @State private var step = Step.workflow
    private var choosing: Bool { step != .workflow }
    @State private var single = true
    @State private var roles: [String: TicketRole] = [:]
    @State private var preset: J = .null
    @State private var writer = TicketRole.suggestedWriters.first ?? TicketRole(.null)
    @State private var profile = ""
    @State private var restored = false
    @State private var choseWriter = false

    private var draftKey: String {
        ProjectSetupDraft.key(project: model.project, identity: model.identity)
    }
    private var draft: ProjectSetupDraft {
        ProjectSetupDraft(single: single, writer: writer, profile: profile, roles: roles, preset: preset)
    }
    private func restore() {
        guard !archived, !choosing else { return }
        single = setup.isNull
        guard let data = UserDefaults.standard.data(forKey: draftKey),
              let saved = try? JSONDecoder().decode(ProjectSetupDraft.self, from: data),
              !saved.single || saved.profile.isEmpty || agents.contains(where: { $0["current_revision"].id == saved.profile })
        else { return }
        single = saved.single
        writer = saved.writer
        choseWriter = saved.single
        profile = saved.profile
        roles = saved.roles
        preset = saved.preset
        step = .tools
        restored = true
    }

    private var archived: Bool { model.project["archived"].flag }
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
        let showReady = !choosing && model.state.canAddTask(to: model.projectID)
        SetupToolsVisit(model: model, visit: toolsVisit, active: !archived && step == .tools) {
            VStack(alignment: .leading, spacing: studio.gap) {
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        if archived {
                            VStack(alignment: .leading, spacing: studio.gap) {
                                Label("Archived project", systemImage: "archivebox").font(studio.title)
                                Text("Setup is read-only. Choose an active project to set up a workflow or add tasks.")
                                    .foregroundColor(studio.muted)
                                Button("Open board", action: board).desktopAction(.navigation)
                            }.studioCard()
                        }
                        PreparationRecovery(model: model)
                        if !archived, model.preparation != nil {
                            Label("Finish or stop the current check before checking another project.", systemImage: "pause.circle")
                                .foregroundColor(studio.colors.warning)
                        } else if showReady {
                            ready
                        } else if !archived {
                            page
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading).padding(2)
                }
                if !archived && model.preparation == nil && !showReady {
                    Divider()
                    if step == .assignment, let missing {
                        Label(missing, systemImage: "exclamationmark.triangle").foregroundColor(studio.colors.bad)
                    }
                    actions
                }
            }.frame(maxWidth: 860, alignment: .leading)
        }
        .onAppear(perform: restore)
        .onChange(of: archived) { if !$0 { restore() } }
        .onChange(of: draft) { if !archived && choosing { $0.save(draftKey) } }
    }

    @ViewBuilder private var page: some View {
        switch step {
        case .workflow: choose
        case .tools:
            SetupStep(number: 2, single: single, title: "AI tools on this Mac",
                      summary: "Check installed tools and sign-in here. Choose what to use next.")
            if restored { StudioBadge("Your saved choices are ready to review", .neutral) }
            InlineSetupTools(model: model)
        case .assignment: connection
        }
    }

    private var choose: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            SetupStep(number: 1, single: single, title: "How do you want to work?",
                      summary: "Set up one workflow now. You can add the other later.")
            StudioBadge("We’ll ask before using your AI accounts’ allowance", .pending)
            HStack(alignment: .top, spacing: studio.gap) {
                option(true, icon: "person", title: "Single agent",
                       detail: "One agent edits a separate copy. You review the changes. Good for small fixes.")
                option(false, icon: "person.3", title: "TRIP team",
                       detail: "Six roles plan, edit and review a change. Good for larger tasks.")
            }.fixedSize(horizontal: false, vertical: true)
            if single {
                Text("For example, ask one agent to fix a typo and show you the change.")
            } else {
                Text("You normally review the plan before edits and the result after testing.")
                TripExplanation()
            }
        }
    }

    private var missing: String? {
        if single { return writer.complete ? nil : "Choose a tool, model and effort for your agent." }
        let names = setupRoles.filter { team[$0]?.complete != true }.map { $0.roleTitle }
        return names.isEmpty ? nil : "Choose a tool, model and effort for " + names.joined(separator: ", ") + "."
    }

    private var actions: some View {
        HStack {
            if choosing {
                Button("Back") {
                    if step == .assignment {
                        step = .tools
                    } else {
                        UserDefaults.standard.removeObject(forKey: draftKey)
                        step = .workflow
                        restored = false
                    }
                }.desktopAction(.navigation)
            }
            Button("Finish later", action: board).desktopAction(.navigation)
            Spacer()
            switch step {
            case .workflow:
                Button(!single && pending ? "Resume TRIP setup" : "Continue") { select(single) }
                    .desktopAction(.primary).disabled(blocked)
            case .tools:
                Button(single ? "Choose an agent" : "Choose a team") { step = .assignment }
                    .desktopAction(.primary).disabled(blocked)
            case .assignment:
                Button(single ? "Review agent check" : "Review team check") {
                    guard !archived else { return }
                    draft.save(draftKey)
                    model.beginProjectSetup(roles: single ? [:] : team, writer: single ? writer : nil,
                                            profile: single ? profile : "")
                }.desktopAction(.primary).disabled(blocked || missing != nil)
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
                        .foregroundColor(selected ? studio.colors.accent : studio.muted)
                }
                Text(detail).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
            }.padding(16).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                .background(selected ? studio.colors.soft : studio.colors.paper,
                            in: RoundedRectangle(cornerRadius: 12))
                .overlay(RoundedRectangle(cornerRadius: 12).stroke(selected ? studio.colors.accent : studio.border))
                .contentShape(Rectangle())
        }.buttonStyle(.plain).accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func select(_ one: Bool) {
        guard !archived else { return }
        single = one
        if one {
            if !choseWriter, let first = agents.first {
                profile = first["current_revision"].id
                writer = TicketRole(first["current_revision"])
            }
            choseWriter = true
        } else if roles.isEmpty && defaults.count < setupRoles.count {
            roles = TeamPreset.recommended.merging(defaults) { _, selected in selected }
        }
        step = .tools
        draft.save(draftKey)
    }

    private var connection: some View {
        Group {
            SetupStep(number: 3, single: single, title: single ? "Choose your agent" : "Choose your team",
                      summary: single ? "We’ll check whether the agent can edit a separate copy." :
                        "Each role needs to respond before the team can work on a task.")
            assignment.studioCard()
            StudioDisclosure("Check available tools") {
                InlineSetupTools(model: model)
            }
            Text("If a tool is unavailable, choose another or sign in through its CLI and choose Check again.")
                .foregroundColor(studio.muted)
        }
    }

    private var assignment: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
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
                    Text("This agent will use its saved instructions.").foregroundColor(studio.muted)
                }
                SingleAgentProjectTests(execution: execution)
            } else {
                TaskTeamPicker(model: model, defaults: defaults, roles: $roles,
                               reference: $preset, forSetup: true)
                TripExplanation()
            }
        }
    }

    private var ready: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Label("Ready to add tasks", systemImage: "checkmark.circle.fill").font(studio.title).foregroundColor(studio.colors.good)
            Text("\(execution.enabledWorkflows) · Verified for a separate workspace")
            Text(pending && execution.tripReady
                 ? "New tasks still use the verified team while you review its replacement."
                 : "Only verified options appear on new tasks. Original folder access needs its own check.")
                .foregroundColor(studio.muted)
            HStack {
                Button(execution.singleAgentReady ? "Manage Single agent" : "Set up Single agent") { select(true) }
                Button(pending ? "Continue TRIP setup" : execution.tripReady ? "Manage TRIP" : "Set up TRIP") { select(false) }
            }.desktopAction(.secondary).disabled(blocked)
            Divider()
            Text(model.project["queue_paused"].flag
                 ? "Manual queue · You start each task from the board."
                 : "Automatic queue · Tasks start when a slot opens.")
            Button("Open board", action: board).desktopAction(.primary)
        }.studioCard()
    }

    private func board() {
        model.openOverview(.board, revision: model.state["revision"].text, project: model.projectID)
    }
}

struct SingleAgentProjectTests: View {
    @Environment(\.studio) private var studio
    let execution: J

    var body: some View {
        if let config = execution["configurations"].items.first, !config["checks"].items.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                Label("Saved tests for this agent", systemImage: "checkmark.square").font(.headline)
                Text("These checks are saved with the project’s current agent settings.").foregroundColor(studio.muted)
                ForEach(config["checks"].items, id: \.id) { test in
                    Text(verbatim: test["original_text"].text).font(.body.monospaced()).textSelection(.enabled)
                }
            }.studioCard()
        }
    }
}

struct ProjectSetupProgress: View {
    @ObservedObject var model: DesktopModel
    @Environment(\.studio) private var studio
    @ObservedObject var run: TaskPreparation
    let setup: J

    private var stage: Int {
        if run.choosingChecks { return 4 }
        if run.checkingAccess { return 5 }
        if run.selectedChecks || (!run.singleAgent && !setup["proposal"].isNull) { return 4 }
        return 3
    }
    private var title: String {
        if run.blocked { return "Setup paused" }
        if run.choosingChecks { return "What should pass before review?" }
        if run.checkingAccess { return "Verify work access" }
        return run.singleAgent ? "Checking the connection" : "Checking your team"
    }
    private var summary: String {
        if run.blocked { return "Review the issue below. Check History for saved results before trying again." }
        if run.choosingChecks {
            return run.singleAgent ? "Choose an optional test to help you review changes." :
                "Choose at least one project test. The Manager uses these checks to plan how to verify the work."
        }
        if run.checkingAccess {
            return "Verify access for future tasks in a separate copy. Your original folder stays unchanged."
        }
        return "You can keep browsing. Return here to review requests or follow the active session in Watch."
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            SetupStep(number: stage, single: run.singleAgent, title: title, summary: summary)
            if run.choosingChecks && !run.blocked {
                ProjectSetupTests(model: model, run: run)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        TimelineView(.periodic(from: .now, by: 15)) { clock in
                            TaskPreparationBanner(model: model, run: run, now: clock.date)
                            if !run.singleAgent { roleProgress(now: clock.date) }
                        }
                        if run.blocked {
                            Button("View history") {
                                model.stopPreparation()
                                model.projectSetupPanel = "History"
                            }.desktopAction(.navigation)
                        }
                    }.padding(2)
                }
            }
        }.frame(maxWidth: 860, alignment: .leading).onAppear { run.advance(model) }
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
                Text(run.checkingAccess ? "Work access" : "Team responses").font(.headline)
                Spacer()
                Text("\(verified.count) of \(setupRoles.count) verified")
            }
            ForEach(setupRoles, id: \.self) { key in
                HStack(spacing: 10) {
                    Image(systemName: RunRole.symbol(key)).foregroundColor(studio.colors.accent).frame(width: 20)
                    Text(key.roleTitle).fontWeight(.medium)
                    if let member = run.projectRoles[key] {
                        Text(verbatim: member.summary).foregroundColor(studio.muted)
                            .help(member.summary)
                    }
                    Spacer()
                    Group {
                        if key == current {
                            if run.blocked {
                                Text("Blocked").foregroundColor(studio.colors.bad)
                            } else if let request {
                                let pending = request["actionable"].flag
                                let expired = (request["deadline_at"].timestampDate ?? .distantPast) <= now
                                Text(pending ? (expired ? "Check session" : "Review permission") : "Check delivery")
                                    .foregroundColor(studio.colors.warning)
                            } else if verifier?.needsReview == true {
                                Text("Check session").foregroundColor(studio.colors.warning)
                            } else if let verifier {
                                Text(verifier == .closing ? "Saved · Closing" : "Result saved")
                            } else if active == nil {
                                Text(run.waitingSession == nil ? "Starting" : "Waiting")
                            } else if prompt != nil {
                                Text("Check session").foregroundColor(studio.colors.warning)
                            } else {
                                Text("Running")
                            }
                        } else if verified.contains(key) {
                            Label(run.reusedRoles.contains(key) ? "Reused" : "Verified", systemImage: "checkmark.circle")
                                .foregroundColor(studio.colors.good)
                        } else {
                            Text("Waiting").foregroundColor(studio.muted)
                        }
                    }.frame(minWidth: 130, minHeight: studio.row, alignment: .trailing)
                }
            }
        }.studioCard()
    }
}

private struct ProjectSetupTests: View {
    @ObservedObject var model: DesktopModel
    @Environment(\.studio) private var studio
    @ObservedObject var run: TaskPreparation
    @State private var approved = ""

    private var skip: Bool { run.singleAgent && run.commands.isEmpty }
    private var issue: String? {
        if !run.current(model) { return "The project changed. Stop setup and review your choices." }
        if skip { return nil }
        if let error = teamCheckIssue(run.commands) { return error }
        if run.singleAgent && (run.commands.count > 32 || run.commands.contains { $0.utf8.count > 4096 }) {
            return "Choose up to 32 tests. Each command can use up to 4 KB."
        }
        return approved == run.checkText ? nil : "Review the commands and select the checkbox to continue."
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ScrollView {
                VStack(alignment: .leading, spacing: studio.gap) {
                    Label("Suggested tests", systemImage: "checklist").font(.title3.bold())
                    ProjectTestSuggestions(model: model, managerCommands: run.suggestedChecks, text: $run.checkText)
                    Text("Test commands").font(.headline)
                    Text("Enter one per line. Tests run from the root of the task workspace. Leave out passwords and tokens.")
                    TextEditor(text: $run.checkText).font(.body.monospaced()).frame(height: 88)
                        .border(studio.border).accessibilityLabel("Project test commands")
                        .onChange(of: run.checkText) { _ in approved = "" }
                    Toggle("Use these exact commands", isOn: Binding(
                        get: { !approved.isEmpty && approved == run.checkText },
                        set: { approved = $0 ? run.checkText : "" }
                    )).disabled(run.commands.isEmpty)
                    Text("Saving won’t run these commands. Running a test later lets project code run on your Mac.")
                        .foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
                }.studioCard().padding(2)
            }
            if let issue { Text(issue).foregroundColor(studio.colors.bad) }
            HStack {
                Button("Stop setup") { model.stopPreparation() }.desktopAction(.secondary)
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
    @Environment(\.studio) private var studio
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
            if !issue.isEmpty { Text(issue).foregroundColor(studio.colors.warning) }
            GuideChooser(project: model.project, paths: .constant(""), model: model, previewOnly: true)
            ForEach(Array(rows.enumerated()), id: \.offset) { _, item in
                let command = item["command"].text
                let included = text.components(separatedBy: .newlines).contains(command)
                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(verbatim: item["source"].text + " · " + item["purpose"].text)
                            .foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
                        Text(verbatim: command).font(.body.monospaced()).textSelection(.enabled)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer()
                    Button(included ? "Added" : "Add test") {
                        if !text.isEmpty && !text.hasSuffix("\n") { text += "\n" }
                        text += command
                    }.desktopAction(.secondary).disabled(included)
                }.padding(studio.inset).background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 12))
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
