import SwiftUI

extension J {
    func workflowForProject(_ id: String) -> J {
        guard !id.isEmpty else { return .null }
        let rows = self["workflow_execution"].items.filter { $0["project_id"].text == id }
        return rows.count == 1 ? rows[0] : .null
    }

    var tripReady: Bool { self["trip_ready"].flag }
    var singleAgentReady: Bool { self["single_agent_ready"].flag && !readyWriters.isEmpty }
    var readyWriters: [J] { self["ready_writers"].items }
    var canCreateTasks: Bool { tripReady || singleAgentReady }

    var enabledWorkflows: String {
        if tripReady && singleAgentReady { return "Single agent and TRIP" }
        if tripReady { return "TRIP team" }
        return singleAgentReady ? "Single agent" : "Setup needed"
    }
}

extension DesktopModel {
    func openProjectSetup() {
        let id = visibleProjectID.isEmpty ? projectID : visibleProjectID
        guard !id.isEmpty else { return }
        openOverview(.projects, revision: state["revision"].text, project: id)
        if page == .projects && projectID == id { projectSetupPanel = "Setup" }
    }
}

struct ProjectSetupPrompt: View {
    @ObservedObject var model: DesktopModel
    let compact: Bool

    var body: some View {
        HStack(alignment: .center, spacing: 18) {
            Image(systemName: "person.2").font(.title2)
                .foregroundColor(.accentColor).frame(width: 44, height: 44)
                .background(Color.accentColor.opacity(0.12), in: RoundedRectangle(cornerRadius: 12))
            VStack(alignment: .leading, spacing: 6) {
                Text(compact ? "Check project setup" : "Choose who can work here")
                    .font(compact ? .headline : .title2.bold())
                Text(compact ? "Finish setup to add tasks. Your existing work is still here." :
                     "Set up one agent or a team before adding tasks. You can add the other option later.")
                    .foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 0)
            Button("Finish setup") { model.openProjectSetup() }
                .desktopAction(.primary).keyboardShortcut("n").disabled(model.busy || model.readOnly)
        }
        .padding(compact ? 16 : 26)
        .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 16))
        .overlay(RoundedRectangle(cornerRadius: 16).stroke(Color.secondary.opacity(0.18)))
        .frame(maxWidth: compact ? .infinity : 660)
    }
}
