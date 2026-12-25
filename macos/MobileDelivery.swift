import SwiftUI

private struct DeliveryRecord: Decodable, Identifiable, Sendable {
    enum Step: String, Decodable {
        case branch, commit, pull, push, open, update, merge

        var label: String {
            switch self {
            case .branch: return "Create branch"
            case .commit: return "Publish commit"
            case .pull, .open: return "Open pull request"
            case .push: return "Push reviewed commits"
            case .update: return "Update pull request"
            case .merge: return "Merge pull request"
            }
        }
    }

    enum Status: String, Decodable {
        case applied, refused, pending, unknown

        var label: String {
            switch self {
            case .applied: return "Confirmed"
            case .refused: return "Request refused"
            case .pending: return "Pending"
            case .unknown: return "Outcome unknown"
            }
        }
    }

    let operation, request, repo, branch: String
    let step: Step
    let state: Status
    var id: String { operation }
    var unresolved: Bool { state == .unknown || state == .pending }

    var valid: Bool {
        operation.hasPrefix("mobile-") && operation.utf8.count == 71
            && operation.dropFirst(7).allSatisfy { $0.isHexDigit && $0.isASCII }
            && UUID(uuidString: request)?.uuidString.lowercased() == request
            && repo.range(of: #"^[a-zA-Z0-9-]{1,39}/[a-zA-Z0-9_.-]{1,100}$"#, options: .regularExpression) != nil
            && branch.range(of: #"^agentpane/(task-[0-9a-f]{20}|[0-9a-f]{12}-[0-9a-f-]{36})$"#, options: .regularExpression) != nil
    }
}

private extension NativeClient {
    func deliveryRecords(check operation: String?) async throws -> [DeliveryRecord] {
        let body: J
        if let operation {
            body = ["kind": "checkoutcome", "operation": .string(operation)]
        } else {
            body = ["kind": "deliveries"]
        }
        let envelope: J = ["incarnation": .string(identity.incarnation), "method": "POST",
                           "path": "/desktop/mobile", "body": body]
        let encoder = JSONEncoder()
        let data = try encoder.encode(envelope)
        guard data.count <= 16384 else { throw DesktopError.tooLarge }
        try Task.checkCancellation()
        let response = try await exchange(data, 10)
        try Task.checkCancellation()
        guard response.count <= 256 * 1024 + 1 else { throw DesktopError.tooLarge }
        let decoder = JSONDecoder()
        let frame = try decoder.decode(J.self, from: response)
        let reply = frame["body"]
        guard frame["status"] == 200, frame["instance_key"].text == identity.instanceKey,
              frame["incarnation"].text == identity.incarnation,
              reply["host"]["instance"].text == identity.instanceKey,
              reply["host"]["boot"].text == identity.incarnation,
              Set(reply.fields.keys) == ["host", "deliveries"] else { throw DesktopError.invalid }
        let records = try decoder.decode([DeliveryRecord].self, from: encoder.encode(reply["deliveries"]))
        guard records.count <= 160, records.allSatisfy(\.valid),
              Set(records.map(\.id)).count == records.count else { throw DesktopError.invalid }
        if let operation {
            guard records.contains(where: { $0.operation == operation && !$0.unresolved }) else {
                throw DesktopError.invalid
            }
        }
        return records
    }
}

@MainActor
struct MobileDelivery: View {
    @Environment(\.studio) private var studio
    let client: NativeClient
    let current: () -> Bool
    @State private var rows: [DeliveryRecord]?
    @State private var message = ""
    @State private var loading = false
    @State private var check: String?
    @State private var revision = UUID()

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Divider()
            HStack {
                Text("GitHub delivery").font(.headline)
                Spacer()
                if loading { ProgressView().controlSize(.small) }
                Button("Refresh list") { load(nil) }.disabled(loading)
            }
            Text("Check outcome reads the saved request without sending it again. For a recent request, select Refresh pull request on this Mac and then Check PR outcome if available. An unknown outcome blocks phone delivery to that repository.")
                .foregroundColor(studio.muted)
            if !message.isEmpty { Text(message).foregroundColor(studio.colors.warning) }
            if let rows {
                if rows.isEmpty { Text("No delivery requests recorded.") }
                if rows.count == 160 { Text("Showing unresolved requests and recent outcomes.") }
                ForEach(rows) { row in
                    Divider()
                    Text(verbatim: "\(row.step.label) · \(row.repo)").font(.headline)
                    Text(verbatim: row.branch).textSelection(.enabled)
                    Text(row.state.label)
                    if !row.branch.hasPrefix("agentpane/task-") {
                        Text("You can check this earlier request on GitHub. You cannot continue the earlier delivery from your phone.")
                            .foregroundColor(studio.muted)
                    }
                    Text(verbatim: row.request).font(.caption).textSelection(.enabled)
                    if row.unresolved {
                        Button("Check outcome") { load(row.operation) }
                            .disabled(loading)
                            .accessibilityLabel("Check outcome for \(row.step.label) on \(row.repo)")
                    }
                }
            }
        }
        .task(id: revision) {
            guard current() else { return }
            let selected = revision
            loading = true
            defer { if selected == revision { loading = false } }
            do {
                let result = try await client.deliveryRecords(check: check)
                guard !Task.isCancelled, current(), selected == revision else { return }
                rows = result
                message = ""
            } catch {
                guard !Task.isCancelled, current(), selected == revision else { return }
                message = check == nil
                    ? "The list could not refresh. Check the service connection. Earlier results may be out of date."
                    : "The outcome could not be confirmed. Check the pull request on this Mac or the earlier branch on GitHub. Do not repeat the request."
            }
            check = nil
        }
    }

    private func load(_ operation: String?) {
        guard !loading, current() else { return }
        check = operation
        revision = UUID()
    }
}
