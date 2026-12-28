import SwiftUI

@MainActor
struct RunningTerminals: View {
    @Environment(\.studio) private var studio
    @ObservedObject private var model: DesktopModel
    private let taskID: String

    init(model: DesktopModel, taskID: String) {
        self.model = model
        self.taskID = taskID
    }

    var body: some View {
        let scope = SessionScope(model)
        if model.page == .inbox, model.queueWatchTaskID == taskID, scope.taskID == taskID, scope.current {
            let agents = scope.liveAgents.filter { scope.watchBinding(for: $0) != nil }
            WatchDeck(scope: scope, agents: agents) { id in
                guard scope.current, model.terminalOwner.isEmpty, !model.busy, model.confirmation == nil,
                      let agent = agents.first(where: { $0.id == id }),
                      scope.watchBinding(for: agent) != nil, model.canDiscardEdits() else { return }
                if scope.open(.sessions, project: scope.projectID, task: taskID, session: id) {
                    model.sessionTab = 1
                }
            }
            .padding(.horizontal, studio.inset)
            .padding(.bottom, studio.gap)
        } else {
            Text("This selection changed. Refresh Queue and choose the running task again.")
                .foregroundColor(studio.muted).padding(studio.inset)
        }
    }
}
