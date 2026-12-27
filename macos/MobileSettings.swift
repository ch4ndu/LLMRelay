import SwiftUI

@MainActor
struct MobileSettings: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    let offline: Bool

    private var client: NativeClient? {
        guard !offline, let current = model.mobileClient, let service = workspace.status,
              service.observed == .running, service.data_dir == workspace.path,
              service.instance_key == current.identity.instanceKey,
              service.incarnation == current.identity.incarnation,
              workspace.shutdown == nil, workspace.folderReview == nil,
              workspace.pendingDeletionReview == nil else { return nil }
        return current
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: studio.inset) {
                Text("Mobile access").font(studio.title).accessibilityAddTraits(.isHeader)
                if let client {
                    let generation = model.generation
                    MobilePanel(client: client) {
                        generation == model.generation && self.client?.identity == client.identity
                    }.id(generation)
                } else {
                    Label("Mobile access is unavailable", systemImage: "wifi.slash").font(.headline)
                    Text("Open Service and recovery. Connect to the running service for this workspace, then return here to check or stop phone access.")
                    Text("Losing the desktop connection does not stop access. Restarting the service removes the pairing.")
                        .foregroundColor(studio.muted)
                }
            }
            .padding(studio.inset + 8).frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

@MainActor
private struct MobilePanel: View {
    @Environment(\.studio) private var studio
    let client: NativeClient
    let current: () -> Bool

    @State private var status: MobileStatus?
    @State private var transfer: MobileTransfer?
    @State private var network: MobileInterface?
    @State private var tunnel: MobileInterface?
    @State private var phone = ""
    @State private var port = "8443"
    @State private var projects = Set<String>()
    @State private var features: Set<MobileFeature> = [.monitor]
    @State private var review: MobileRequest?
    @State private var message = ""
    @State private var changeNotice = ""
    @State private var loading = false
    @State private var saving = false
    @State private var operation: Task<Void, Never>?
    @State private var checked = Date.distantPast
    @State private var now = Date()

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Label(status.map { $0.enabled ? "On" : "Off" } ?? "Status unavailable",
                      systemImage: status?.enabled == true ? "iphone.radiowaves.left.and.right" : "iphone")
                    .font(.headline)
                Spacer()
                if saving || (loading && status == nil) { ProgressView().controlSize(.small) }
                Button("Refresh") {
                    changeNotice = ""
                    load(.status)
                }.disabled(loading)
            }
            if !changeNotice.isEmpty {
                Text(verbatim: changeNotice).foregroundColor(studio.colors.warning)
            }
            if !message.isEmpty {
                Text(verbatim: message).foregroundColor(studio.colors.warning)
            }
            if let status {
                Group {
                    if let config = status.config {
                        active(status, config)
                    } else {
                        setup(status)
                    }
                }.disabled(saving)
            }
            Divider()
            Text("Keep this Mac awake. Use the same private network or an approved Tailscale connection. Closing the window keeps access on. Restarting the service ends access and requires a new pairing.")
                .font(.callout).foregroundColor(studio.muted)
            MobileDelivery(client: client, current: current)
        }
        .onChange(of: network) { _ in review = nil }
        .onChange(of: port) { _ in review = nil }
        .onChange(of: tunnel) { _ in review = nil }
        .onChange(of: phone) { _ in review = nil }
        .task {
            load(.status)
            while !Task.isCancelled {
                do { try await Task.sleep(nanoseconds: 1_000_000_000) }
                catch { return }
                now = Date()
                if let transfer, transfer.expiry <= now { self.transfer = nil }
                if let pending = status?.pending, pending.expiry <= now, review == .approve(pending) { review = nil }
                let age = now.timeIntervalSince(checked)
                if !(0...6).contains(age) { clearStatus() }
                if !loading && !(0..<2).contains(age) { load(.status) }
            }
        }
        .onDisappear {
            operation?.cancel()
            operation = nil
            loading = false
            saving = false
            clearStatus()
        }
    }

    @ViewBuilder private func setup(_ status: MobileStatus) -> some View {
        Text("Choose a local address and the projects one phone can see. You must approve the phone separately.")
        if status.interfaces.isEmpty {
            Text("Connect this Mac to a private Wi-Fi or Ethernet network. Check Local Network access in System Settings, then refresh.")
        } else {
            Picker("Local network", selection: $network) {
                Text("Choose an address").tag(nil as MobileInterface?)
                ForEach(status.interfaces, id: \.self) { item in
                    Text(verbatim: "\(item.interface) · \(item.address)").tag(Optional(item))
                }
            }
            HStack {
                Text("Port")
                TextField("1–65535", text: $port).frame(width: 90).accessibilityLabel("Port")
                if validPort == nil { Text("Enter a number from 1 to 65535.").foregroundColor(studio.colors.warning) }
            }
            Divider()
            tunnelSettings(status.tunnels ?? [])
            Divider()
            Text("Projects").font(.headline)
            if status.projects.isEmpty { Text("Add a project in General, then return here.") }
            ForEach(status.projects, id: \.project) { project in
                Toggle(isOn: membership(project.project, in: $projects)) {
                    Text(verbatim: project.title)
                    Text(verbatim: project.project).font(.caption).foregroundColor(studio.muted)
                }.disabled(projects.count >= 64 && !projects.contains(project.project))
            }
            Divider()
            Text("Phone permissions").font(.headline)
            Label(MobileFeature.monitor.label, systemImage: "checkmark")
            ForEach(status.available.filter { $0 != .monitor }, id: \.self) { feature in
                Toggle(feature.label, isOn: Binding(
                    get: { features.contains(feature) },
                    set: { selected in
                        if selected { features.insert(feature) }
                        else {
                            features.remove(feature)
                            if feature == .review { features = features.filter { !$0.requiresReview } }
                        }
                        review = nil
                    }
                ))
                .disabled(feature.requiresReview && !features.contains(.review))
                if feature == .review {
                    Text("Line comments, publishing and merging each require access to reports, checks and saved changes. Turning this off clears those three permissions.")
                        .foregroundColor(studio.muted)
                }
                if features.contains(feature), let warning = feature.warning {
                    Text(verbatim: warning).foregroundColor(studio.muted)
                }
            }
            if let network, status.interfaces.contains(network), let port = validPort, !projects.isEmpty,
               tunnel == nil || selectedTunnel?.valid == true {
                let config = MobileConfig(interface: network.interface, address: network.address, port: port,
                                          projects: projects.sorted(),
                                          features: status.available.filter(features.contains).map(\.rawValue),
                                          tailscale: selectedTunnel)
                let extra = selectedTunnel.map { " Add \($0.address) for phone \($0.phone) only?" } ?? ""
                action(.enable(config), "Enable mobile access", "Start listening on \(network.address) port \(port)?\(extra)")
            } else {
                Text("Choose an address, a valid port and at least one project.").foregroundColor(studio.muted)
            }
        }
    }

    private var selectedTunnel: MobileTunnel? {
        tunnel.map { MobileTunnel(interface: $0.interface, address: $0.address, phone: phone) }
    }

    @ViewBuilder private func tunnelSettings(_ choices: [MobileInterface]) -> some View {
        Text("Tailscale (optional)").font(.headline)
        Text("Check both addresses in Tailscale. Only select this Mac’s Tailscale address. Other VPNs can appear here.")
        Picker("Additional connection", selection: $tunnel) {
            Text("Local network only").tag(nil as MobileInterface?)
            ForEach(choices, id: \.self) { item in
                Text(verbatim: "\(item.interface) · \(item.address)").tag(Optional(item))
            }
        }
        if choices.isEmpty {
            Text("Connect Tailscale on this Mac and refresh to choose an address.").foregroundColor(studio.muted)
        } else if tunnel != nil {
            TextField("Phone’s Tailscale IPv4 address", text: $phone)
                .accessibilityLabel("Phone’s Tailscale IPv4 address")
            if selectedTunnel?.valid != true {
                Text("Enter the phone’s address from 100.64.0.0 through 100.127.255.255. It must differ from this Mac’s address.")
                    .foregroundColor(studio.colors.warning)
            }
            Text("This phone can use the same permissions away from home. Local network access stays on.")
        }
    }

    private var validPort: UInt16? {
        guard let value = UInt16(port), value > 0, String(value) == port else { return nil }
        return value
    }

    private func membership<Value: Hashable>(_ value: Value, in selection: Binding<Set<Value>>) -> Binding<Bool> {
        Binding(get: { selection.wrappedValue.contains(value) }, set: { selected in
            if selected { selection.wrappedValue.insert(value) }
            else { selection.wrappedValue.remove(value) }
            review = nil
        })
    }

    @ViewBuilder private func active(_ status: MobileStatus, _ config: MobileConfig) -> some View {
        Text(verbatim: "\(config.interface) · \(config.address):\(config.port)").font(.body.monospaced())
        if let tunnel = config.tailscale {
            Text(verbatim: "Tailscale · \(tunnel.interface) · \(tunnel.address):\(config.port) · Phone \(tunnel.phone)")
        }
        if let listening = status.listening {
            if !status.interfaces.contains(where: { $0.interface == config.interface && $0.address == config.address }) {
                Text("The configured local address is missing from the network list. Check the interface and address, then choose Refresh.")
                    .foregroundColor(studio.colors.warning)
            }
            if !listening.contains(config.address) {
                Text("Local network unavailable. Check the Mac’s connection and restart mobile access to restore it.")
                    .foregroundColor(studio.colors.warning)
            }
            if let tunnel = config.tailscale, !listening.contains(tunnel.address) {
                Text("Tailscale unavailable. Check both addresses and the VPN. Stop and enable mobile access again to restore this connection.")
                    .foregroundColor(studio.colors.warning)
            }
        }
        action(.disable, "Stop mobile access", "Disconnect the phone and cancel all pairing codes? Stop access before changing settings.", destructive: true)
        Divider()
        if let device = status.device {
            Text("Paired phone").font(.headline)
            Text(verbatim: device.device)
            if let time = device.lastContact {
                let date = Date(timeIntervalSince1970: Double(time) / 1000)
                Text("Last contact \(date.formatted(date: .abbreviated, time: .standard))")
            } else {
                Text("Last contact unknown")
            }
            action(.revoke(device.grant), "Revoke phone access", "Disconnect this phone and require a new pairing? Mobile access stays on.", destructive: true)
        } else if !config.supported {
            Text("Stop access and choose new permissions before pairing.")
        } else if let pending = status.pending {
            Text("Pairing request").font(.headline)
            Text(verbatim: pending.device)
            if pending.expiry > now {
                Text(verbatim: pending.comparison).font(.largeTitle.monospacedDigit())
                countdown(pending.expiry)
                Text("Compare all six digits on your phone. If they differ or you did not request pairing, stop mobile access.")
                action(.approve(pending), "Codes match", "Give this phone the projects and permissions below?", confirm: "Approve phone")
            } else {
                Text("The request expired. Wait for the service to clear it or stop mobile access.")
            }
        } else if let transfer, transfer.expiry > now {
            pairing(transfer)
        } else {
            Text("No paired phone").font(.headline)
            action(.enroll, "Pair a phone", "Show a single-use code? Keep the code private. If an earlier code is still active, wait for it to expire or stop mobile access.")
        }
        Divider()
        Text("Shared projects").font(.headline)
        ForEach(config.projects, id: \.self) { id in
            let title = status.projects.first { $0.project == id }?.title ?? "Unavailable project"
            Text(verbatim: "\(title) · \(id)")
        }
        Text("Phone permissions").font(.headline)
        if !config.supported {
            Text("This version cannot display all phone permissions.").foregroundColor(studio.colors.warning)
        }
        ForEach(config.features.compactMap(MobileFeature.init(rawValue:)), id: \.self) { feature in
            Label(feature.label, systemImage: "checkmark")
            if let warning = feature.warning {
                Text(verbatim: warning).foregroundColor(studio.muted)
            }
        }
    }

    private func pairing(_ transfer: MobileTransfer) -> some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Scan with AgentPane Mobile").font(.headline)
            countdown(transfer.expiry)
            if let image = transfer.image {
                Image(decorative: image, scale: 1).interpolation(.none).resizable()
                    .frame(width: 260, height: 260).padding(16).background(Color.white)
            }
            DisclosureGroup("Enter manually") {
                Text("Enter the entire text on your phone. Keep it private.")
                Text(verbatim: transfer.json).font(.caption.monospaced()).textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }.privacySensitive()
    }

    private func countdown(_ date: Date) -> some View {
        Text("Expires in \(max(0, Int(ceil(date.timeIntervalSince(now))))) seconds").foregroundColor(studio.muted)
    }

    @ViewBuilder private func action(_ request: MobileRequest, _ label: String, _ prompt: String,
                                     destructive: Bool = false, confirm: String? = nil) -> some View {
        if review == request {
            VStack(alignment: .leading, spacing: studio.gap) {
                Text(verbatim: prompt)
                HStack {
                    Button(confirm ?? label) { load(request) }
                        .desktopAction(destructive ? .destructive : .primary)
                    Button("Cancel") { review = nil }.desktopAction(.secondary)
                }
            }.studioCard()
        } else {
            Button(label + "…") { review = request }.desktopAction(destructive ? .destructive : .secondary)
        }
    }

    private func clearStatus() {
        review = nil
        transfer = nil
        status = nil
    }

    private func load(_ request: MobileRequest) {
        guard current(), !saving else { return }
        if request != .status {
            guard review == request, status != nil, (0...6).contains(Date().timeIntervalSince(checked)) else {
                review = nil
                message = "Refresh and review the current settings before continuing."
                return
            }
            review = nil
            transfer = nil
            changeNotice = ""
            saving = true
        }
        operation?.cancel()
        loading = true
        operation = Task { @MainActor in
            defer {
                if !Task.isCancelled {
                    loading = false
                    saving = false
                    operation = nil
                }
            }
            guard current(), !Task.isCancelled else { return }
            do {
                let (next, code) = try await client.mobile(request)
                guard current(), !Task.isCancelled else { return }
                apply(next, code: code, request: request)
            } catch {
                guard current(), !Task.isCancelled else { return }
                clearStatus()
                checked = Date()
                if request == .status {
                    message = (error as? DesktopError ?? .invalid).localizedDescription
                } else {
                    changeNotice = "The service did not confirm the change. Refresh and check access before trying again."
                }
            }
        }
    }

    private func apply(_ next: MobileStatus, code: MobileTransfer?, request: MobileRequest) {
        now = Date()
        checked = now
        if status?.enabled == true && !next.enabled {
            features = [.monitor]
            projects.removeAll()
            network = nil
            tunnel = nil
            phone = ""
        }
        if status?.config != next.config || status?.pending != next.pending ||
            status?.device?.grant != next.device?.grant || status?.device?.device != next.device?.device ||
            status?.projects != next.projects ||
            status?.interfaces != next.interfaces || status?.error != next.error {
            review = nil
        }
        if network.map({ !next.interfaces.contains($0) }) == true { network = nil }
        if let tunnel, next.tunnels?.contains(tunnel) != true {
            self.tunnel = nil
            phone = ""
            review = nil
            changeNotice = "The selected tunnel disappeared. Check Tailscale before enabling mobile access."
        }
        projects.formIntersection(next.projects.map(\.project))
        // Status does not echo the secret. Keep it only for this uninterrupted enrollment.
        if request != .status || status?.config != next.config || next.pending != nil ||
            next.device != nil || next.error != nil {
            transfer = code
        }
        status = next
        message = ""
        if let error = next.error {
            let explanation: String
            switch error {
            case "EXPIRED": explanation = "Pairing expired. Start a new pairing."
            case "BUSY", "CONFLICT": explanation = "Access is busy. Check for a current pairing or choose another port."
            case "BLOCKED", "INVALID":
                explanation = "Choose Refresh. Check Local Network access in System Settings, the interface, private address, port and shared projects. If access stopped, enable it again and pair again. A network that reappears cannot restore a pairing."
            case "REPLACED", "REVOKED": explanation = "Access changed. Review the current phone and permissions."
            case "UNSUPPORTED": explanation = DesktopError.unsupported.localizedDescription
            case "UNAUTHORIZED": explanation = "Open AgentPane on this Mac and reconnect to the service."
            default: explanation = "The service could not confirm access. Refresh and check the current settings."
            }
            if request == .status { message = explanation }
            else { changeNotice = explanation }
        } else if case .enable(let requested) = request, requested.tailscale != nil,
                  next.enabled, next.config?.tailscale == nil {
            changeNotice = "Only local access started. To add Tailscale, check both addresses and the VPN, then stop and enable mobile access again."
        } else if request == .enroll && code == nil {
            changeNotice = "No pairing code arrived. Stop mobile access to cancel any open code before trying again."
        }
    }
}
