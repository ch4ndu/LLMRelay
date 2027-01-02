import SwiftUI

@MainActor
struct ChatSettings: View {
    @ObservedObject var model: DesktopModel
    @Environment(\.studio) private var studio
    @State private var editor = UUID()
    @State private var base: J = .null
    @State private var open = 3
    @State private var perChat = ""
    @State private var total = ""
    @State private var checking = false
    @State private var problem = ""

    private var chat: J { model.state["chat"] }
    private var dirty: Bool {
        guard !base.isNull else { return false }
        return Int64(open) != base["open_limit"].number ||
            perChat != units(base["per_chat_bytes"]) || total != units(base["total_bytes"])
    }
    private var proposed: J? {
        guard let per = Double(perChat), let all = Double(total), (1...1024).contains(per),
              (per...8192).contains(all), (1...8).contains(open),
              let perBytes = Int64(exactly: per * Double(J.chatMiB)),
              let totalBytes = Int64(exactly: all * Double(J.chatMiB)) else { return nil }
        let value: J = ["expected_version": base["expected_version"], "open_limit": .int(Int64(open)),
                        "per_chat_bytes": .int(perBytes), "total_bytes": .int(totalBytes)]
        return value.chatLimitsValid ? value : nil
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                Text("Chat and recordings").font(studio.title).accessibilityAddTraits(.isHeader)
                if !chat["available"].flag {
                    ChatWarning(chat.chatUnavailableReason)
                }
                Text("Chat limits are separate from task and role limits. One MiB is 1,048,576 bytes.")
                ChatQuota(model: model, row: nil)
                VStack(alignment: .leading, spacing: 12) {
                    Stepper("Open chats · \(open) of 8", value: $open, in: 1...8)
                    Text("\(chat.chatActiveCount) currently open or awaiting verified closure.")
                    sizeField("Per chat", text: $perChat, range: "1–1,024 MiB")
                    sizeField("All chats", text: $total, range: "Up to 8,192 MiB")
                    Text("At the per-chat limit, new output replaces the oldest saved output. At the shared limit all recording stops. Chats can continue.")
                    Text("Lower limits may remove older output. You’ll see the exact loss before saving.")
                    if dirty && proposed == nil {
                        Text("Enter sizes within these limits in MiB. The total must cover at least one chat.")
                    } else if dirty && base != chat.chatLimitRequest {
                        Text("Settings changed. Reload the current limits before saving.")
                    }
                    if !problem.isEmpty { Text(verbatim: problem).foregroundColor(studio.colors.warning) }
                    if let issue = model.chatBlock() { Text(verbatim: issue) }
                    HStack {
                        Button("Review limits…") { preview() }.desktopAction(.primary)
                            .disabled(!dirty || proposed == nil || base != chat.chatLimitRequest || model.chatBlock() != nil)
                        Button("Reload limits") { load() }
                        if checking { ProgressView().controlSize(.small).accessibilityLabel("Checking recording sizes") }
                    }
                }.disabled(checking || model.confirmation != nil).studioCard()
                Text("Manage recordings").font(.headline).accessibilityAddTraits(.isHeader)
                if chat["rows"].items.isEmpty { Text("No chat recordings yet.") }
                ForEach(chat["rows"].items, id: \.id) { row in
                    HStack {
                        VStack(alignment: .leading, spacing: 4) {
                            Text(verbatim: row["title"].text).fontWeight(.semibold)
                            Text(verbatim: row["folder"].text).lineLimit(1).truncationMode(.middle)
                            Text(row.nativeChat == nil ?
                                "\(row.chatStatus) · \(chatBytes(row["used_bytes"])) of \(chatBytes(chat["per_chat_bytes"]))" :
                                "\(row.chatStatus) · Not recorded")
                            if row.nativeChat == nil && (row["gaps"] != 0 || row["dropped_bytes"] != 0) { Text("Some output is missing.") }
                        }
                        Spacer()
                        Button("View chat") { model.showChats(project: "", target: ChatTarget(row)) }
                            .accessibilityLabel("View chat " + row["title"].text).disabled(checking)
                    }
                    Divider()
                }
            }.padding(studio.inset + 8).frame(maxWidth: .infinity, alignment: .leading)
        }.onAppear { load() }
            .onChange(of: chat.chatLimitRequest) { _ in if !dirty { load() } }
            .onChange(of: dirty) { model.trackEdits(editor, name: "chat limits", dirty: $0) }
            .onDisappear {
                checking = false
                model.trackEdits(editor, name: "chat limits", dirty: false)
            }
    }

    private func sizeField(_ title: String, text: Binding<String>, range: String) -> some View {
        HStack {
            Text(title).frame(width: 90, alignment: .leading)
            TextField(title + " in MiB", text: text).textFieldStyle(.roundedBorder).frame(width: 100)
            Text(range).foregroundColor(studio.muted)
        }
    }

    private func units(_ value: J) -> String {
        let bytes = value.number ?? 0
        return bytes % J.chatMiB == 0 ? String(bytes / J.chatMiB) : String(Double(bytes) / Double(J.chatMiB))
    }

    private func load() {
        base = chat.chatLimitRequest
        open = Int(base["open_limit"].number ?? 3)
        perChat = units(base["per_chat_bytes"])
        total = units(base["total_bytes"])
        problem = ""
    }

    private func preview() {
        guard let proposed, let client = model.chatClient, !checking, model.chatBlock() == nil,
              base == chat.chatLimitRequest, !model.busy, model.confirmation == nil else { return }
        let origin = model.preparationRoute
        checking = true
        problem = ""
        Task {
            defer { checking = false }
            do {
                let preview = try await client.read("/api/chat/limits", body: proposed)
                guard checking, model.preparationRoute == origin, model.settingsSection == .chats, self.proposed == proposed,
                      base == chat.chatLimitRequest, model.chatBlock() == nil, preview.chatPreviewMatches(chat, limits: proposed)
                else { throw DesktopError.stale }
                var command = proposed
                command["kind"] = "limits"
                command["trim_key"] = preview["trim_key"]
                var details = ["\(open) open chats · \(chatBytes(proposed["per_chat_bytes"])) per chat · \(chatBytes(proposed["total_bytes"])) total"]
                if preview["trim_key"].present {
                    details.append("Permanently remove \(chatBytes(preview["removed_bytes"])) of the oldest saved output.")
                    for loss in preview["loss"].items {
                        let row = chat.row("rows", loss["chat_id"].text)
                        details.append("\(row["title"].text) · \(chatBytes(loss["bytes"]))\n\(row["folder"].text)\n\(row.id)")
                    }
                } else { details.append("No saved output will be removed.") }
                model.submitChat(command, title: preview["trim_key"].present ? "Trim recordings and save" : "Save chat limits",
                                 detail: details.joined(separator: "\n\n"), preview: preview) { _ in load() }
            } catch {
                problem = "Couldn’t verify the recording sizes and proposed loss. Refresh and review the limits again."
            }
        }
    }
}
