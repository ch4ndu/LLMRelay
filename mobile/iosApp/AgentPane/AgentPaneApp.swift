import AgentPaneShared
import SwiftUI

@main
struct AgentPaneApp: App {
    @Environment(\.scenePhase) private var phase
    private let platform = IosPlatform()

    var body: some Scene {
        WindowGroup {
            MobileView(platform: platform)
                .ignoresSafeArea(.keyboard)
                .privacySensitive()
                .opacity(phase == .active ? 1 : 0)
                .onAppear { platform.setForeground(active: phase == .active) }
                .onChange(of: phase) { state in
                    platform.setForeground(active: state == .active)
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
