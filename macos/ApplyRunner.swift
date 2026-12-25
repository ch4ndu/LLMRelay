import SwiftUI

@MainActor
struct DeliveryRepositorySettings: View {
    private struct Load: Equatable {
        let binding: DesktopBinding
        let project: J
        let reload: UUID
        let connected: Bool
    }

    @ObservedObject var model: DesktopModel
    let blocked: Bool
    @State private var list: J = .null
    @State private var selected = ""
    @State private var issue = ""
    @State private var reload = UUID()
    @State private var origin: Load?

    private var load: Load {
        Load(binding: model.binding, project: model.project, reload: reload, connected: model.deliveryClient != nil)
    }

    var body: some View {
        let request = load
        let project = request.project
        let current = origin == request && list["project_id"].matchesIdentifier(project["id"])
        let offered = list["repositories"].items.contains(.string(selected))
        VStack(alignment: .leading, spacing: 8) {
            Label("Pull request repository", systemImage: "arrow.triangle.branch").font(.headline)
            Text("Choose a configured GitHub.com repository. Each task targets its starting branch there. Local work needs no remote. Only a live review or confirmed operation uses GitHub CLI sign-in.")
            if current {
                Text(verbatim: "Saved destination · " + (list["selected"].present ? list["selected"].text : "None confirmed"))
                if list["reason"].present { Text(verbatim: list["reason"].text) }
            } else if !issue.isEmpty {
                Text(verbatim: issue)
            } else {
                Text("Checking local repositories…")
            }
            if current && !list["repositories"].items.isEmpty {
                Picker("Repository", selection: $selected) {
                    Text("Choose a repository").tag("")
                    ForEach(list["repositories"].items.map(\.text), id: \.self) { Text(verbatim: $0).tag($0) }
                }
                Button("Save PR repository…") {
                    guard origin == request, request == load, offered, current, !blocked else { return }
                    let command: J = ["kind": "set_delivery_repository", "operation_id": .string(UUID().uuidString),
                                      "project_id": project["id"], "expected_version": list["version"], "repository": .string(selected)]
                    let detail = [project["display_name"].text, project["repository_path"].text,
                                  "Previous destination · " + (list["selected"].present ? list["selected"].text : "None"),
                                  "New destination · github.com/" + selected,
                                  "Existing pull requests keep their destination. Nothing will be pushed."]
                    model.submit("/api/command", body: command, confirm: "Save PR repository", detail: detail.joined(separator: "\n")) { _ in
                        guard request == load else { return }
                        reload = UUID()
                    }
                }.desktopAction(.primary)
                    .disabled(!current || blocked || !offered || selected == list["selected"].text || model.hasOpenWork ||
                              model.preparation != nil || model.pending != nil || model.workspaceIndex.restoreHeld)
            } else if current {
                Text("Check this project’s configured GitHub remotes, then refresh the list.")
            }
            Button("Refresh local repositories") { reload = UUID() }.desktopAction(.secondary)
        }.disabled(model.deliveryClient == nil || model.busy || model.confirmation != nil)
            .studioCard()
            .task(id: request) {
                guard !Task.isCancelled, request == load, request.binding.page == .projects else { return }
                issue = ""
                guard request.connected else { issue = "Reconnect to check repository settings."; return }
                do {
                    let value = try await model.read("/api/delivery/repositories", body: ["project_id": project["id"]])
                    guard !Task.isCancelled, request == load else { return }
                    let keepChoice = origin?.binding.generation == request.binding.generation &&
                        origin?.project == project && list.matches(value, "project_id", "version", "selected") &&
                        value["repositories"].items.contains(.string(selected))
                    if !keepChoice {
                        selected = value["repositories"].items.contains(value["selected"]) ? value["selected"].text : ""
                    }
                    list = value
                    origin = request
                } catch {
                    guard !Task.isCancelled, request == load else { return }
                    origin = nil
                    issue = "Couldn’t check this project. Refresh local repositories."
                }
            }
    }
}
