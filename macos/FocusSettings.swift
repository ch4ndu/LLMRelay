import SwiftUI

enum FocusSettingsSection: String, CaseIterable {
    case general = "General", appearance = "Appearance", notifications = "Notifications"
    case chats = "Chat and recordings", storage = "Storage", capacity = "Task limits"
    case mobile = "Mobile access"
    case service = "Service and recovery", tools = "AI tools", teams = "Saved teams"

    var page: DesktopPage {
        switch self {
        case .tools: return .providers
        case .teams: return .presets
        default: return .overview
        }
    }
}

@MainActor
struct FocusSettings: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    let send: (WorkspaceAction) -> Void
    let section: FocusSettingsSection
    let offline: Bool
    let choose: (FocusSettingsSection) -> Void
    let recovery: () -> Void

    var body: some View {
        GeometryReader { geometry in
            HStack(spacing: 0) {
                ScrollView {
                    VStack(spacing: studio.rowGap) {
                        ForEach(FocusSettingsSection.allCases.filter { $0 != .chats || (!offline && !model.state["chat"].isNull) }, id: \.self) { item in
                            Button { if item != section { choose(item) } } label: {
                                Text(item.rawValue).font(studio.body.weight(section == item ? .semibold : .regular))
                                    .multilineTextAlignment(.leading).fixedSize(horizontal: false, vertical: true)
                                    .padding(.horizontal, studio.controlInset)
                                    .frame(maxWidth: .infinity, minHeight: studio.row, alignment: .leading)
                                    .background(section == item ? studio.colors.soft : Color.clear)
                                    .overlay(alignment: .leading) {
                                        if section == item { studio.colors.selection.frame(width: 5) }
                                    }
                                    .clipShape(RoundedRectangle(cornerRadius: studio.radius))
                                    .contentShape(Rectangle())
                            }.buttonStyle(.plain)
                                .accessibilityAddTraits(section == item ? .isSelected : [])
                                .disabled(offline && item.page != .overview)
                        }
                    }.padding(studio.inset)
                }
                .frame(width: railWidth(geometry.size.width)).background(studio.colors.canvas)
                Divider()
                if section.page == .overview {
                    page.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                } else {
                    let width = geometry.size.width - railWidth(geometry.size.width) - 1
                    ScrollView(.horizontal) {
                        page.frame(width: max(750, width), height: geometry.size.height, alignment: .topLeading)
                    }
                }
            }.background(studio.colors.paper)
        }.foregroundColor(studio.colors.text)
    }

    private func railWidth(_ width: CGFloat) -> CGFloat {
        let needsSpace = section.page != .overview
        return max(needsSpace ? 168 : 190, min(width * 0.38, width - 1 - (needsSpace ? 750 : 550)))
    }

    @ViewBuilder private var page: some View {
        switch section {
        case .mobile:
            MobileSettings(model: model, workspace: workspace, offline: offline)
        case .capacity:
            if offline { Text("Reconnect to review task limits.") }
            else {
                let blocked = workspace.busy || workspace.shutdown != nil || workspace.folderReview != nil ||
                    workspace.pendingDeletionReview != nil
                VStack(alignment: .leading) {
                    if blocked { Text("Finish the current workspace operation or review before changing limits.").padding(.horizontal) }
                    CapacitySettings(model: model).disabled(blocked)
                }
            }
        case .storage:
            if offline { Text("Reconnect to review task workspaces.") }
            else {
                WorkspaceStorage(model: model)
                    .disabled(workspace.busy || workspace.shutdown != nil || workspace.folderReview != nil ||
                              workspace.pendingDeletionReview != nil)
            }
        case .chats:
            if !offline && !model.state["chat"].isNull {
                ChatSettings(model: model)
                    .disabled(workspace.busy || workspace.shutdown != nil || workspace.folderReview != nil ||
                              workspace.pendingDeletionReview != nil)
            } else { Text("Reconnect to review Chat settings.") }
        case .tools: ProvidersView(model: model)
        case .teams: TeamPresetsView(model: model)
        case .service:
            if offline {
                WorkspaceRecovery(model: workspace, desktop: model, send: send)
            } else {
                WorkspaceView(model: workspace, desktop: model, send: send, showRecovery: recovery)
            }
        case .general, .appearance, .notifications:
            ScrollView {
                VStack(alignment: .leading, spacing: studio.inset) {
                    Text(section.rawValue).font(studio.title).accessibilityAddTraits(.isHeader)
                    switch section {
                    case .general: general
                    case .notifications: notifications
                    default: FocusAppearance()
                    }
                }
                .padding(studio.inset).frame(maxWidth: .infinity, alignment: .leading)
            }.id(section)
        }
    }

    private var general: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Argus Prime on this Mac").font(.headline)
            Text("Closing this window keeps work running. Quit stops Argus Prime and its service.")
            Text(verbatim: workspace.serviceLabel).fontWeight(.semibold)
            Text(verbatim: workspace.path).textSelection(.enabled).foregroundColor(studio.muted)
            if let status = workspace.status, workspace.canChangeLogin {
                Text(status.login_pending != nil ? "A login change needs attention." :
                     status.login_enabled ? "The service starts at login." : "The service starts manually.")
                Button(status.loginActionTitle) { send(.login) }
                    .disabled(workspace.busy || model.busy || model.pending != nil || model.hasOpenWork)
            }
            Button("Service and recovery") { choose(.service) }.desktopAction(.secondary)
            Divider()
            Text("Projects").font(.headline)
            Button("Manage projects") { model.filterWorkspace("") }.disabled(offline)
            Button("Add project…") { model.addProject() }
                .disabled(offline || model.busy || model.addProjectRequest != nil || model.pending != nil)
            if !model.visibleProjectID.isEmpty {
                Button("Project settings") { model.openProjectSetup() }.disabled(offline)
            }
            Button("Diagnostics") { model.navigate(.diagnostics) }.disabled(offline)
        }
    }

    private var notifications: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Workspace alerts").font(.headline)
            Text("Get a macOS notification for new items that need attention in this workspace. Opening an alert checks the current request. It never approves work.")
            Text("Alerts omit task text and project names. Agent report reminders are separate and can use provider credits.")
                .foregroundColor(studio.muted)
            if workspace.notificationsDenied {
                Label("macOS is blocking alerts for Argus Prime.", systemImage: "bell.slash")
                    .foregroundColor(studio.colors.warning)
                Button("Notification settings…") { send(.notificationSettings) }
            } else {
                Text(workspace.notificationsEnabled ? "Notifications enabled for this workspace." : "Notifications off for this workspace.")
            }
            if !workspace.notificationsDenied || workspace.notificationsEnabled {
                Button(workspace.notificationsEnabled ? "Disable notifications" : "Enable notifications…") {
                    send(.notifications)
                }.desktopAction(.secondary).disabled(workspace.path.isEmpty || workspace.busy || model.busy)
            }
            if !workspace.notice.isEmpty { Text(verbatim: workspace.notice).textSelection(.enabled) }
            Divider()
            SlackSettings(alerts: workspace.slack, projects: workspace.snapshot?.projects ?? [])
                .disabled(workspace.shutdown != nil || workspace.folderReview != nil)
            Divider()
            Button("Open Queue") { model.openQueue(project: "") }.disabled(offline)
            if !model.visibleProjectID.isEmpty {
                Button("Project report reminders") {
                    let id = model.visibleProjectID
                    model.openOverview(.projects, revision: model.state["revision"].text, project: id)
                    if model.page == .projects && model.projectID == id { model.projectSetupPanel = "Repository" }
                }.disabled(offline)
            }
        }
    }
}

@MainActor
private struct FocusAppearance: View {
    @Environment(\.studio) private var studio
    @Environment(\.colorScheme) private var scheme
    @MacSetting("workspaceSpacing") private var spacing: String?
    @MacSetting("workspaceAppearance") private var mode = "system"
    @EnvironmentObject private var preferences: MacPreferences

    private var density: Binding<StudioDensity> {
        Binding(get: { StudioDensity(preference: spacing) }, set: { spacing = $0.rawValue })
    }

    private var reading: Binding<StudioReading?> {
        Binding(get: { preferences.reading }, set: { preferences.select(reading: $0) })
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Reading").font(studio.heading(.headline))
            Picker("Reading", selection: reading) {
                Text("Ordinary").tag(nil as StudioReading?)
                Text("Folio, 13 pt").tag(Optional(StudioReading.folio13))
                Text("Folio, 15 pt").tag(Optional(StudioReading.folio15))
            }.pickerStyle(.segmented).labelsHidden().accessibilityLabel("Reading")
            Text("Folio uses a black canvas, Apricot accents, serif headings and a wide Queue list. Density still sets the spacing. Choose Ordinary to return to your saved Mode, theme and text size.")
                .font(studio.secondary).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
            if preferences.reading != nil {
                Label("Folio sets the colors and stays dark. You can still change Mode and Theme below. Your theme sets the Dock icon now. Its colors and your Mode apply when you choose Ordinary.", systemImage: "info.circle")
                    .font(studio.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Divider()
            HStack {
                Text("Mode").font(.headline)
                Spacer()
                Picker("Mode", selection: $mode) {
                    Text("System").tag("system")
                    Text("Light").tag("light")
                    Text("Dark").tag("dark")
                }.pickerStyle(.segmented).labelsHidden().frame(maxWidth: 304)
            }
            Divider()
            Text("Theme").font(.headline)
            Text("Choose an accent and matching Dock icon for this Mac. Classic restores your separate theme and icon choices. Finder always shows Jade. The Dock returns to Jade when you quit.")
                .font(studio.secondary).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 110), spacing: studio.gap)], spacing: studio.gap) {
                ForEach(StudioBrand.allCases, id: \.self) { brand in
                    brandChoice(brand)
                }
            }
            if studio.appearance.brand == .classic {
                Text("Classic theme").font(.headline)
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 78), spacing: studio.rowGap)], spacing: studio.gap) {
                    ForEach(StudioPalette.allCases, id: \.self) { theme in
                        choice(theme)
                    }
                }
                AppIconPicker(selection: Binding(get: { studio.appearance.icon }, set: { preferences.select(icon: $0) }))
            }
            Divider()
            Text("Density").font(.headline)
            Picker("Density", selection: density) {
                ForEach(StudioDensity.allCases, id: \.self) { choice in
                    Text(choice.rawValue.capitalized).tag(choice)
                }
            }.pickerStyle(.segmented).labelsHidden().accessibilityLabel("Density")
        }
    }

    private func brandChoice(_ brand: StudioBrand) -> some View {
        let selected = studio.appearance.brand == brand
        let preview = studio.appearance.preview(brand)
        return Button { preferences.select(brand: brand) } label: {
            VStack(spacing: studio.rowGap) {
                if let image = AppIcon.image(preview.dockResource, fileExtension: "icns") {
                    Image(nsImage: image).renderingMode(.original).resizable().frame(width: 56, height: 56)
                } else {
                    Text("Unavailable").font(studio.secondary)
                }
                HStack(spacing: studio.rowGap) {
                    Circle().fill(preview.colors(dark: scheme == .dark).accent).frame(width: 10, height: 10)
                    Text(brand.rawValue).font(studio.body.weight(.medium)).fixedSize(horizontal: false, vertical: true)
                }
            }
            .frame(maxWidth: .infinity).padding(.vertical, studio.gap)
            .overlay(RoundedRectangle(cornerRadius: studio.radius)
                .strokeBorder(selected ? studio.colors.accent : studio.border, lineWidth: selected ? 2 : 1))
            .overlay(alignment: .topTrailing) {
                if selected {
                    Image(systemName: "checkmark.circle.fill").foregroundColor(studio.colors.accent).padding(5)
                }
            }.contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityLabel(brand.rawValue)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func choice(_ theme: StudioPalette) -> some View {
        let colors = theme.colors(dark: scheme == .dark)
        let selected = theme == studio.appearance.palette
        return Button { preferences.select(palette: theme) } label: {
            VStack(spacing: studio.rowGap) {
                HStack(spacing: 0) {
                    colors.decision
                    colors.accent
                }
                .frame(width: 56, height: 56).rotationEffect(.degrees(45))
                .frame(width: 42, height: 42).clipShape(Circle())
                .overlay(Circle().stroke(studio.border))
                .padding(4).overlay(Circle().stroke(selected ? studio.colors.selection : .clear, lineWidth: 2))
                Text(theme.rawValue).font(studio.secondary).multilineTextAlignment(.center)
                    .fixedSize(horizontal: false, vertical: true)
            }.frame(maxWidth: .infinity, alignment: .top).contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityLabel(theme.rawValue)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}
