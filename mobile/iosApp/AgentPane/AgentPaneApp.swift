import AgentPaneShared
import SwiftUI

@main
struct AgentPaneApp: App {
    @Environment(\.scenePhase) private var phase
    @UIApplicationDelegateAdaptor(BackgroundAlerts.self) private var alerts
    private var platform: IosPlatform { alerts.platform }

    var body: some Scene {
        WindowGroup {
            MobileView(platform: platform)
                .ignoresSafeArea(.keyboard)
                .privacySensitive()
                .opacity(phase == .active ? 1 : 0)
                .onAppear { alerts.setActive(phase == .active) }
                .onChange(of: phase) { alerts.setActive($0 == .active) }
                .onOpenURL { url in
                    if url.absoluteString == "agentpane://inbox" { platform.openInbox() }
                }
        }
    }
}

private struct MobileView: UIViewControllerRepresentable {
    let platform: IosPlatform

    func makeUIViewController(context: Context) -> UIViewController {
        MainViewControllerKt.mainViewController(platform: platform)
    }

    func updateUIViewController(_ controller: UIViewController, context: Context) {}
}
