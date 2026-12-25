import CoreImage
import Foundation

enum MobileFeature: String, CaseIterable {
    case monitor, guidance, permission, history, review, output, feedback, chat
    case draft, start, schedule, control, publish, merge

    var label: String {
        switch self {
        case .monitor: return "Monitor tasks and teams (required)"
        case .guidance: return "Send guidance to the Manager"
        case .permission: return "Allow or deny individual tool requests"
        case .history: return "Read decision history and missed activity"
        case .review: return "Inspect reports, checks and saved changes"
        case .output: return "Read selected agent output"
        case .feedback: return "Add comments to reviewed lines"
        case .chat: return "Send private messages to Claude"
        case .draft: return "Create and edit task drafts"
        case .start: return "Start tasks in separate workspaces"
        case .schedule: return "Manage schedules that create drafts"
        case .control: return "Pause or resume work and confirm recovery"
        case .publish: return "Push commits and open or update pull requests"
        case .merge: return "Merge approved pull requests"
        }
    }

    var requiresReview: Bool { self == .feedback || self == .publish || self == .merge }

    var warning: String? {
        switch self {
        case .monitor: return nil
        case .guidance: return "Guidance can use provider credits."
        case .permission: return "Allowing a request can run a command on this Mac."
        case .history: return "Past decisions can reveal private project details."
        case .review: return "Reports and changes can contain private code."
        case .output: return "Agent output can contain private text."
        case .feedback: return "Comments stay on the task. They do not instruct an agent."
        case .chat: return "Claude uses the Mac’s current account and may charge for each turn."
        case .draft: return "Edits change drafts on this Mac."
        case .start: return "Starting a task can run code and use provider credits."
        case .schedule: return "Schedules can create repeated drafts. Each draft needs a separate start."
        case .control: return "Resuming can run code. Holding the queue leaves active processes running."
        case .publish: return "The Mac uses its GitHub CLI account to publish code to github.com. One approval pushes all reviewed commits together. Approve opening or updating the pull request separately. Merging requires separate Merge access."
        case .merge: return "Merging changes the target branch on GitHub."
        }
    }
}

struct MobileInterface: Decodable, Hashable {
    let interface, address: String

    var isPrivateLAN: Bool {
        let octets = address.split(separator: ".", omittingEmptySubsequences: false).compactMap { UInt8($0) }
        guard octets.count == 4, octets.map({ String($0) }).joined(separator: ".") == address,
              validLabel(interface) else { return false }
        return octets[0] == 10 || (octets[0] == 172 && (16...31).contains(octets[1]))
            || (octets[0] == 192 && octets[1] == 168)
    }
}

private func tunnelAddress(_ address: String) -> Bool {
    let parts = address.split(separator: ".", omittingEmptySubsequences: false).compactMap { UInt8($0) }
    return parts.count == 4 && parts.map { String($0) }.joined(separator: ".") == address
        && parts[0] == 100 && (64...127).contains(parts[1])
}

extension MobileInterface {
    var isTunnel: Bool {
        interface.hasPrefix("utun") && interface.utf8.count > 4 &&
            interface.utf8.dropFirst(4).allSatisfy { (48...57).contains($0) } && tunnelAddress(address)
    }
}

struct MobileTunnel: Codable, Equatable {
    let interface, address, phone: String

    var valid: Bool {
        MobileInterface(interface: interface, address: address).isTunnel && tunnelAddress(phone) && phone != address
    }
}

private func validLabel(_ text: String, limit: Int = 128) -> Bool {
    !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && text.utf8.count <= limit
        && text.rangeOfCharacter(from: .controlCharacters) == nil
}

struct MobileConfig: Decodable, Equatable {
    let interface, address: String
    let port: UInt16
    let projects: [String]
    let features: [String]
    let tailscale: MobileTunnel?

    var network: MobileInterface { MobileInterface(interface: interface, address: address) }

    var valid: Bool {
        network.isPrivateLAN && tailscale?.valid != false && port > 0 && (1...64).contains(projects.count)
            && Set(projects).count == projects.count && projects.allSatisfy { validLabel($0) }
            && features.contains(MobileFeature.monitor.rawValue) && Set(features).count == features.count
    }

    var supported: Bool {
        features.allSatisfy { name in
            guard let feature = MobileFeature(rawValue: name) else { return false }
            return !feature.requiresReview || features.contains(MobileFeature.review.rawValue)
        }
    }
}

struct MobileApproval: Decodable, Equatable {
    let pending, device, comparison: String
    let expiresAt: Int64

    var expiry: Date { Date(timeIntervalSince1970: Double(expiresAt) / 1000) }
}

struct MobileDevice: Decodable, Equatable {
    let grant, device: String
    let lastContact: Int64?
}

struct MobileProject: Decodable, Equatable {
    let project, title: String
}

private struct MobileHost: Codable, Equatable {
    let instance, boot: String
}

private struct MobileOffer: Codable {
    let version: Int
    let host: MobileHost
    let address: String
    let port: UInt16
    let fingerprint, offer: String
    let tailscale: MobileTunnel?
    let expiresAt: Int64

    func transfer(for config: MobileConfig, expected: MobileHost) throws -> MobileTransfer {
        func hex64(_ value: String) -> Bool {
            value.utf8.count == 64 && value.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
        }
        guard version == 1, host == expected, address == config.address, port == config.port,
              tailscale == config.tailscale, hex64(fingerprint), hex64(offer) else { throw DesktopError.invalid }
        let expiry = Date(timeIntervalSince1970: Double(expiresAt) / 1000)
        guard expiry > Date() else { throw DesktopError.stale }
        // Encode only the phone contract. Never copy extra desktop response fields into the QR.
        let data = try JSONEncoder().encode(self)
        guard data.count <= 2048 else { throw DesktopError.tooLarge }
        let filter = CIFilter(name: "CIQRCodeGenerator", parameters: [
            "inputMessage": data, "inputCorrectionLevel": "L"
        ])
        let image = filter?.outputImage.flatMap { CIContext().createCGImage($0, from: $0.extent) }
        return MobileTransfer(json: String(decoding: data, as: UTF8.self), image: image, expiry: expiry)
    }
}

struct MobileTransfer {
    let json: String
    let image: CGImage?
    let expiry: Date
}

struct MobileStatus: Decodable {
    fileprivate let host: MobileHost
    let enabled: Bool
    let features: [String]?

    var available: [MobileFeature] {
        let supported = features ?? ["monitor", "guidance", "permission"]
        return MobileFeature.allCases.filter { supported.contains($0.rawValue) }
    }
    let interfaces: [MobileInterface]
    let tunnels: [MobileInterface]?
    let listening: [String]?
    let projects: [MobileProject]
    let config: MobileConfig?
    let pending: MobileApproval?
    let device: MobileDevice?
    let error: String?
    fileprivate var offer: MobileOffer?

    fileprivate func validate(_ expected: MobileHost) throws {
        guard host == expected else { throw DesktopError.changed }
        guard enabled == (config != nil), config?.valid != false,
              Set(interfaces).count == interfaces.count, interfaces.allSatisfy(\.isPrivateLAN),
              Set(projects.map(\.project)).count == projects.count,
              projects.allSatisfy({ validLabel($0.project) && validLabel($0.title, limit: 512) }),
              [pending != nil, device != nil, offer != nil].filter({ $0 }).count <= (enabled ? 1 : 0)
        else { throw DesktopError.invalid }
        let choices = tunnels ?? []
        guard Set(choices).count == choices.count, choices.allSatisfy(\.isTunnel) else { throw DesktopError.invalid }
        if let listening {
            guard let config, Set(listening).count == listening.count,
                  listening.allSatisfy({ $0 == config.address || $0 == config.tailscale?.address })
            else { throw DesktopError.invalid }
        } else if config?.tailscale != nil {
            throw DesktopError.invalid
        }
        if let pending {
            guard validLabel(pending.pending), validLabel(pending.device, limit: 64),
                  pending.comparison.utf8.count == 6, pending.comparison.utf8.allSatisfy({ (48...57).contains($0) }),
                  pending.expiresAt > 0 else { throw DesktopError.invalid }
        }
        if let device {
            guard validLabel(device.grant), validLabel(device.device, limit: 64),
                  (device.lastContact ?? 0) >= 0 else { throw DesktopError.invalid }
        }
    }
}

enum MobileRequest: Equatable {
    case status, enable(MobileConfig), enroll, approve(MobileApproval), revoke(String), disable

    fileprivate func payload() throws -> J {
        switch self {
        case .status: return ["kind": "status"]
        case .enable(let config):
            guard config.valid, config.supported else { throw DesktopError.invalid }
            var settings: [String: J] = [
                "interface": .string(config.interface), "address": .string(config.address),
                "port": .int(Int64(config.port)), "projects": .array(config.projects.map(J.string)),
                "features": .array(config.features.map(J.string))
            ]
            if let tunnel = config.tailscale {
                settings["tailscale"] = ["interface": .string(tunnel.interface), "address": .string(tunnel.address),
                                         "phone": .string(tunnel.phone)]
            }
            return ["kind": "enable", "confirmed": true, "config": .object(settings)]
        case .enroll: return ["kind": "enroll", "confirmed": true]
        case .approve(let approval):
            guard validLabel(approval.pending), approval.expiry > Date() else { throw DesktopError.stale }
            return ["kind": "approve", "confirmed": true, "pending": .string(approval.pending)]
        case .revoke(let grant):
            guard validLabel(grant) else { throw DesktopError.invalid }
            return ["kind": "revoke", "confirmed": true, "grant": .string(grant)]
        case .disable: return ["kind": "disable", "confirmed": true]
        }
    }
}

extension NativeClient {
    // Use the bound desktop transport without admitting enrollment to generic sends or saved requests.
    func mobile(_ request: MobileRequest) async throws -> (MobileStatus, MobileTransfer?) {
        guard validLabel(identity.instanceKey), validLabel(identity.incarnation) else { throw DesktopError.changed }
        let envelope: J = ["incarnation": .string(identity.incarnation), "method": "POST",
                           "path": "/desktop/mobile", "body": try request.payload()]
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes, .sortedKeys]
        let data = try encoder.encode(envelope)
        guard data.count <= 16 * 1024 else { throw DesktopError.tooLarge }
        try Task.checkCancellation()
        let response = try await exchange(data, 10)
        try Task.checkCancellation()
        guard response.count <= 256 * 1024 + (response.last == 10 ? 1 : 0) else { throw DesktopError.tooLarge }
        let decoder = JSONDecoder()
        let frame = try decoder.decode(J.self, from: response)
        guard frame["instance_key"].text == identity.instanceKey, frame["incarnation"].text == identity.incarnation
        else { throw DesktopError.changed }
        if frame["status"] == 404 { throw DesktopError.unsupported }
        let body = frame["body"]
        guard frame["status"] == 200, !body.fields.values.contains(.null),
              body["device"].fields["lastContact"] != .null,
              body.fields["credential"] == nil, body.fields["exchange"] == nil else { throw DesktopError.invalid }
        var status = try decoder.decode(MobileStatus.self, from: encoder.encode(body))
        let expected = MobileHost(instance: identity.instanceKey, boot: identity.incarnation)
        try status.validate(expected)
        var transfer: MobileTransfer?
        if let offer = status.offer {
            guard request == .enroll, status.error == nil, let config = status.config else { throw DesktopError.invalid }
            transfer = try offer.transfer(for: config, expected: expected)
            status.offer = nil
        }
        return (status, transfer)
    }
}
