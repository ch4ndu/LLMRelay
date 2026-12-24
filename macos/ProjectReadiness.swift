import SwiftUI

extension J {
    func workflowForProject(_ id: String) -> J {
        guard !id.isEmpty else { return .null }
        let rows = self["workflow_execution"].items.filter { $0["project_id"].text == id }
        return rows.count == 1 ? rows[0] : .null
    }

    func canAddTask(to id: String) -> Bool {
        let project = row("projects", id)
        return !project.isNull && !project["archived"].flag && workflowForProject(id).canCreateTasks
    }

    var taskProjects: [J] {
        self["projects"].items.filter { !$0["archived"].flag && workflowForProject($0.id).canCreateTasks }
    }

    var tripReady: Bool { self["trip_ready"].flag }
    var singleAgentReady: Bool { self["single_agent_ready"].flag && !readyWriters.isEmpty }
    var readyWriters: [J] { self["ready_writers"].items }
    var canCreateTasks: Bool { tripReady || singleAgentReady }

    func mapsFirstUse(_ scope: String) -> Bool {
        self["first_use_mapping_scopes"].items.contains(.string(scope))
    }

    func localWriter(profile: String, configuration: String) -> J? {
        guard singleAgentReady, readyWriters.contains(where: {
            $0["profile_revision_id"].text == profile && $0["execution_config_revision_id"].text == configuration
        }) else { return nil }
        let active = self["admissions"].items.filter {
            $0["state"] == "activated" && $0["profile_revision_id"].text == profile &&
                $0["execution_config_revision_id"].text == configuration
        }
        guard active.count == 1, let writer = active.first, writer["first_use_id"].present,
              writer.fields["probe_task_id"] == .null else { return nil }
        return writer
    }

    func locallyCheckedRole(_ role: String) -> Bool {
        let selected = selection(role)
        return selected["selection_state"] == "selected" && selected["authority"] == "first_use" &&
            selected["first_use_id"].present && selected["compatibility"]["status"] == "matched"
    }

    var hasLocalTeamChecks: Bool {
        let trip = self["trip"], configuration = trip["configuration"]
        return trip["readiness"] == "ready" && configuration["id"].present &&
            trip["active_config_revision_id"] == configuration["id"] && configuration["preflight"]["status"] == "first_use"
    }

    var firstUseObservation: String? {
        guard self["first_use_id"].present else { return nil }
        switch self.fields["first_use_outcome"] {
        case .some(.string("observed")):
            return "Delivery observed for this turn only. This does not qualify the tool for other work."
        case .some(.null) where self["status"].oneOf("launch_reserved", "running", "interrupt_requested"):
            return "First use · Waiting for evidence from this turn."
        case .some(.string("unsupported")):
            return "First use failed. Review the saved work and the tool’s version and permissions before continuing."
        default:
            return "First use inconclusive. Check the session and saved work in Decisions before continuing."
        }
    }

    var enabledWorkflows: String {
        if tripReady && singleAgentReady { return "Single agent and TRIP" }
        if tripReady { return "TRIP team" }
        return singleAgentReady ? "Single agent" : "Setup needed"
    }
}

extension DesktopModel {
    func openProjectSetup() {
        let id = visibleProjectID
        guard !id.isEmpty else { return }
        openOverview(.projects, revision: state["revision"].text, project: id)
        if page == .projects && projectID == id { projectSetupPanel = "Setup" }
    }
}

struct ProjectSetupPrompt: View {
    @ObservedObject var model: DesktopModel
    let compact: Bool
    @Environment(\.studio) private var studio

    var body: some View {
        HStack(alignment: .center, spacing: 18) {
            Image(systemName: "person.2").font(.title2)
                .foregroundColor(.accentColor).frame(width: 44, height: 44)
                .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 12))
            VStack(alignment: .leading, spacing: 6) {
                Text(compact ? "Review project setup" : "Choose how to work")
                    .font(compact ? .headline : .title2.bold())
                Text(compact ? "Finish setup to add tasks. Your existing work is still here." :
                     "Set up one agent or a team before adding tasks. You can add the other option later.")
                    .foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 0)
            Button("Finish setup") { model.openProjectSetup() }
                .desktopAction(.primary).disabled(model.busy || model.readOnly)
        }
        .studioCard()
        .frame(maxWidth: compact ? .infinity : 660)
    }
}
