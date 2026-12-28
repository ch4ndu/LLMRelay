import SwiftUI

@MainActor
struct SlackSettings: View {
    @Environment(\.studio) private var studio
    @ObservedObject var alerts: SlackAlerts
    let projects: [WorkspaceSnapshot.Project]
    @State private var webhook = ""

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Slack").font(.headline).accessibilityAddTraits(.isHeader)
            Text("Send one-way alerts from this Mac for the selected data folder. Use a private channel. Everyone with channel access can read alerts, and Slack’s retention rules apply.")
            Text("Create an incoming webhook in Slack and authorize it for that channel. Argus Prime stores the URL in macOS Keychain. Saving it turns off alerts and sends nothing.")
            connection
            if !alerts.status.isEmpty {
                Text(verbatim: alerts.status).textSelection(.enabled)
            }
            if alerts.unavailable && alerts.preferences.enabled {
                Text(verbatim: alerts.delay)
                    .foregroundColor(studio.colors.warning)
            }
            Toggle("Send Slack alerts", isOn: preference(\.enabled))
                .disabled(alerts.editingConnection || !alerts.preferences.configured || alerts.reconnectNeeded ||
                          (!alerts.preferences.enabled && (alerts.preferences.projects.isEmpty || alerts.preferences.kinds.isEmpty)))
            Text("Save a webhook and select projects and events to enable alerts. The menu app must stay open. Slack acceptance cannot confirm delivery to a phone.")
                .foregroundColor(studio.muted)
            DisclosureGroup("Projects and privacy") {
                projectOptions
            }
            DisclosureGroup("Events") {
                VStack(alignment: .leading, spacing: studio.gap) {
                    Text("Permission alerts cover task work. Approve project setup and validation requests, including one-time reports, on this Mac. Send generic test checks the Slack connection only.")
                    ForEach(SlackKind.allCases, id: \.self) { kind in
                        Toggle(kind.label, isOn: Binding(get: { alerts.preferences.kinds.contains(kind) }, set: { value in
                            alerts.edit {
                                if value { $0.kinds.insert(kind) } else { $0.kinds.remove(kind) }
                            }
                        }))
                    }
                }.frame(maxWidth: .infinity, alignment: .leading).padding(.vertical, studio.gap)
            }
            Toggle("Use quiet hours in local time", isOn: preference(\.quietHours))
            if alerts.preferences.quietHours {
                HStack {
                    DatePicker("From", selection: time(\.quietStart), displayedComponents: .hourAndMinute)
                    DatePicker("Until", selection: time(\.quietEnd), displayedComponents: .hourAndMinute)
                }.fixedSize()
                if alerts.preferences.quietStart == alerts.preferences.quietEnd {
                    Text("Equal times silence alerts all day.").foregroundColor(studio.colors.warning)
                }
            }
            Text("Argus Prime groups new alerts and checks them again after quiet hours. Enabling alerts, selecting new sources or restarting skips existing waits, including those held overnight.")
                .foregroundColor(studio.muted)
        }
        .toggleStyle(.checkbox)
        .disabled(alerts.instance == nil)
        .onDisappear { webhook = "" }
        .onChange(of: alerts.instance) { _ in webhook = "" }
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.willCloseNotification)) { _ in webhook = "" }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didHideNotification)) { _ in webhook = "" }
    }

    private var connection: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text(alerts.preferences.configured ? "Webhook saved in Keychain" : "No webhook configured")
            HStack {
                SecureField("Incoming webhook URL", text: $webhook)
                    .textFieldStyle(.roundedBorder)
                Button(alerts.preferences.configured ? "Replace webhook" : "Save webhook") {
                    alerts.save(webhook)
                    webhook = ""
                }.disabled(webhook.isEmpty)
            }
            HStack {
                if alerts.reconnectNeeded {
                    Button("Reconnect Slack") { webhook = ""; alerts.reconnect() }
                }
                Button("Send generic test") { webhook = ""; alerts.test() }
                    .disabled(!webhook.isEmpty || !alerts.preferences.configured || alerts.reconnectNeeded || alerts.busy)
                if alerts.preferences.configured || alerts.reconnectNeeded {
                    Button("Remove webhook", role: .destructive) { webhook = ""; alerts.remove() }
                }
                if alerts.busy { ProgressView().controlSize(.small) }
            }
        }
        .disabled(alerts.editingConnection)
    }

    private var projectOptions: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Messages are generic by default. Share only names and titles that are safe for the channel. Argus Prime may omit sensitive labels. Summaries use fixed descriptions.")
                .foregroundColor(studio.muted)
            if projects.isEmpty { Text("Connect to a workspace with projects to select one.") }
            ForEach(projects) { project in
                Toggle(isOn: Binding(get: { alerts.preferences.projects[project.id] != nil }, set: { selected in
                    alerts.edit { $0.projects[project.id] = selected ? SlackDisclosure() : nil }
                })) { Text(verbatim: project.name) }.help(project.path)
                if alerts.preferences.projects[project.id] != nil {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        Toggle("Share project name", isOn: disclosure(project.id, \.projectName))
                        Toggle("Share task title", isOn: disclosure(project.id, \.taskTitle))
                        Toggle("Share event summary", isOn: disclosure(project.id, \.summary))
                    }.padding(.leading, 24)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading).padding(.vertical, studio.gap)
    }

    private func disclosure(_ id: String, _ field: WritableKeyPath<SlackDisclosure, Bool>) -> Binding<Bool> {
        Binding(get: { alerts.preferences.projects[id]?[keyPath: field] ?? false },
                set: { value in alerts.edit { $0.projects[id]?[keyPath: field] = value } })
    }

    private func preference(_ field: WritableKeyPath<SlackPreferences, Bool>) -> Binding<Bool> {
        Binding(get: { alerts.preferences[keyPath: field] },
                set: { value in alerts.edit { $0[keyPath: field] = value } })
    }

    private func time(_ field: WritableKeyPath<SlackPreferences, Int>) -> Binding<Date> {
        Binding(get: {
            let minutes = alerts.preferences[keyPath: field]
            return Calendar.current.date(bySettingHour: minutes / 60, minute: minutes % 60, second: 0,
                                         of: Date(timeIntervalSinceReferenceDate: 0)) ?? Date()
        }, set: { value in
            let calendar = Calendar.current
            alerts.edit { $0[keyPath: field] = calendar.component(.hour, from: value) * 60 + calendar.component(.minute, from: value) }
        })
    }
}
