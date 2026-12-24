import Darwin
import SwiftUI
import UniformTypeIdentifiers

func chatBytes(_ value: J) -> String {
    guard let bytes = value.number, bytes >= 0 else { return "Unknown size" }
    if bytes == 0 { return "0 bytes" }
    if bytes % J.chatMiB == 0 { return "\(bytes / J.chatMiB) MiB" }
    return "\(bytes.formatted()) bytes"
}

func nearChatLimit(_ used: J, _ limit: J) -> Bool {
    guard let bytes = used.number, let cap = limit.number, cap > 0 else { return false }
    return bytes >= cap - cap / 5
}

struct ChatWarning: View {
    @Environment(\.studio) private var studio
    let text: String

    init(_ text: String) { self.text = text }

    var body: some View {
        Label {
            Text(verbatim: text).fixedSize(horizontal: false, vertical: true)
        } icon: {
            Image(systemName: "exclamationmark.triangle.fill").foregroundColor(studio.colors.warning)
        }.padding(10).frame(maxWidth: .infinity, alignment: .leading)
            .background(studio.colors.warning.opacity(0.12), in: RoundedRectangle(cornerRadius: 9))
            .accessibilityElement(children: .combine)
    }
}

@MainActor
struct ChatQuota: View {
    @ObservedObject var model: DesktopModel
    let row: J?

    var body: some View {
        let chat = model.state["chat"]
        VStack(alignment: .leading, spacing: 7) {
            if let row {
                meter("This recording", used: row["used_bytes"], limit: chat["per_chat_bytes"])
                if nearChatLimit(row["used_bytes"], chat["per_chat_bytes"]) {
                    ChatWarning(row["used_bytes"] == chat["per_chat_bytes"]
                        ? "This recording is at its limit. New output replaces the oldest saved output."
                        : "This recording is nearly full. At 100% new output replaces the oldest saved output.")
                }
                if row["paused"].flag { ChatWarning("Recording paused. New output will be missing until recording resumes.") }
                if row["dropped_bytes"] != 0 || row["gaps"] != 0 {
                    ChatWarning("Some output is missing. \(chatBytes(row["dropped_bytes"])) dropped · \(row["gaps"].number ?? 0) gaps.")
                }
            }
            meter("All recordings", used: chat["used_bytes"], limit: chat["total_bytes"])
            if chat["full"].flag {
                ChatWarning("Recording stopped for all chats. Live chats can continue. Existing recordings are kept. Missing output will appear as a gap.")
            } else if nearChatLimit(chat["used_bytes"], chat["total_bytes"]) {
                ChatWarning("All recordings are nearly full. At 100% recording stops across all chats. No recording is deleted automatically.")
            }
            if model.page == .chat {
                HStack {
                    Button("Manage recordings") { model.openSettings(.chats) }
                    if let row, nearChatLimit(row["used_bytes"], chat["per_chat_bytes"]) {
                        Button("Increase limit") { model.openSettings(.chats) }
                    }
                }.disabled(!model.terminalOwner.isEmpty)
            }
        }
    }

    private func meter(_ title: String, used: J, limit: J) -> some View {
        let fraction = min(1, Double(used.number ?? 0) / Double(max(1, limit.number ?? 1)))
        let label = "\(title) · \(chatBytes(used)) of \(chatBytes(limit)) · \(Int(fraction * 100))%"
        return ProgressView(value: fraction) { Text(verbatim: label).font(.callout) }
            .accessibilityLabel(Text(verbatim: label))
    }
}

@MainActor
struct ChatRecordingControls: View {
    @ObservedObject var model: DesktopModel
    let row: J
    @State private var saving = false
    @State private var message = ""

    var body: some View {
        let blocked = model.chatBlock() != nil || model.busy || model.confirmation != nil
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                if saving {
                    ProgressView("Saving a copy…").controlSize(.small)
                    Button("Cancel copy") { saving = false }
                } else {
                    Button("Save a copy…") { saving = true }
                        .disabled(row["used_bytes"] == 0 || model.managedDataDirectory == nil)
                    if row["state"] == "open" {
                        Button(row["paused"].flag ? "Resume recording…" : "Pause recording…") {
                            model.changeChat(row["paused"].flag ? "resume" : "pause", row: row)
                        }.disabled(row["paused"].flag && model.state["chat"]["full"].flag)
                    } else if row["state"] == "closed" && row["used_bytes"] != 0 {
                        Button("Delete recording…") { model.changeChat("delete_recording", row: row) }
                            .desktopAction(.destructive)
                    }
                }
            }.disabled(blocked)
            if !message.isEmpty { Text(verbatim: message).fixedSize(horizontal: false, vertical: true) }
            Text("Copies contain saved terminal output, including any echoed text and control sequences. Claude manages its own history.")
                .font(.callout)
        }.task(id: saving) {
            if saving { await save() }
        }
    }

    private func save() async {
        defer { if !Task.isCancelled { saving = false } }
        guard let client = model.chatClient, let root = model.managedDataDirectory,
              model.chatTarget == ChatTarget(row), model.chatBlock() == nil else { return }
        let origin = model.preparationRoute
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "Claude recording.txt"
        panel.allowedContentTypes = [.plainText]
        panel.message = "Choose a new file outside AgentPane data. This copy can contain private text."
        guard panel.runModal() == .OK, let url = panel.url, !Task.isCancelled, model.preparationRoute == origin,
              model.chatTarget == ChatTarget(row), model.chatBlock() == nil else { return }
        message = ""
        do {
            try await ChatRecording.save(row, client: client, destination: url, root: root)
            if !Task.isCancelled { message = "Saved a copy of the recording." }
        } catch {
            if !Task.isCancelled {
                message = "Couldn’t verify a complete copy. Check the destination and recording. Pause recording if the output is changing, then try a new filename."
            }
        }
    }
}

private enum ChatRecording {
    static func save(_ row: J, client: NativeClient, destination: URL, root: String) async throws {
        let target = ChatTarget(row)
        guard let used = row["used_bytes"].number, used > 0, used <= 1024 * J.chatMiB,
              let gaps = row["gaps"].number, let dropped = row["dropped_bytes"].number,
              root.hasPrefix("/"), destination.isFileURL,
              destination.pathExtension.lowercased() == "txt" else { throw DesktopError.invalid }
        // The service binds each continuation cursor to the retained bytes and their gaps.
        var lastDropped = dropped, lastGaps = gaps
        func checkRecording() async throws {
            let current = target.row(in: try await client.read("/api/state"))
            guard current.matches(row, "version", "state", "used_bytes", "paused"),
                  let omitted = current["dropped_bytes"].number, let count = current["gaps"].number
            else { throw DesktopError.stale }
            let growing = row["state"] == "open" && row["paused"].flag && omitted > lastDropped
            // The first omitted output during this pause can open one trailing gap.
            let firstGap = growing && lastDropped == dropped && current["gaps"].follows(row["gaps"])
            guard omitted == lastDropped || growing, count == lastGaps || firstGap else { throw DesktopError.stale }
            lastDropped = omitted
            lastGaps = count
        }
        try await checkRecording()
        let parent = destination.deletingLastPathComponent().resolvingSymlinksInPath().standardizedFileURL
        let directory = Darwin.open(parent.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard directory >= 0 else { throw DesktopError.storage }
        defer { Darwin.close(directory) }
        let data = URL(fileURLWithPath: root).resolvingSymlinksInPath().standardizedFileURL
        let support = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support/AgentPane")
            .resolvingSymlinksInPath().standardizedFileURL
        func outsideData() -> Bool {
            var path = [CChar](repeating: 0, count: Int(MAXPATHLEN))
            let resolved = path.withUnsafeMutableBufferPointer { buffer -> String? in
                guard let pointer = buffer.baseAddress, fcntl(directory, F_GETPATH, pointer) == 0 else { return nil }
                return String(validatingCString: pointer)
            }
            guard let resolved else { return false }
            let components = URL(fileURLWithPath: resolved).pathComponents
            return ![data, support].contains { protected in
                components.starts(with: protected.pathComponents, by: { $0.caseInsensitiveCompare($1) == .orderedSame })
            }
        }
        guard outsideData() else { throw DesktopError.storage }
        let temporary = ".\(UUID().uuidString).partial"
        let fd = openat(directory, temporary, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw DesktopError.storage }
        let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        // Keep the descriptor open across the final state read and inode check.
        defer {
            try? file.close()
            unlinkat(directory, temporary, 0)
        }
        let marker = Data("\n[AgentPane · output missing]\n".utf8)
        if gaps > 0 || row["dropped_bytes"] != 0 {
            try file.write(contentsOf: Data("[AgentPane · incomplete recording at selection, \(chatBytes(row["dropped_bytes"])) dropped, \(gaps) gaps]\n".utf8))
        }
        var cursor: Int64 = 0, count: Int64 = 0, marked: Int64 = 0
        var rotatedPrefix = false, needsTrailingGap = false
        repeat {
            try Task.checkCancellation()
            let request: J = ["chat_id": row["id"], "epoch": row["epoch"], "mode": "recording", "cursor": .int(cursor)]
            let page = try await client.read("/api/chat/read", body: request)
            guard let chunk = page.chatChunk(for: request), let next = page["next"].number,
                  Int64(chunk.count) <= used - count else { throw DesktopError.invalid }
            if page["gap"].flag {
                // Rotation can mark the first page without increasing the service gap count.
                if cursor == 0 { rotatedPrefix = dropped > 0 }
                if marked > gaps {
                    guard rotatedPrefix, row["state"] == "open", row["paused"].flag,
                          page["more"] == false else { throw DesktopError.invalid }
                    needsTrailingGap = true
                }
                try file.write(contentsOf: marker)
                marked += 1
            }
            try file.write(contentsOf: chunk)
            count += Int64(chunk.count)
            cursor = next
            if !page["more"].flag { break }
        } while true
        guard count == used else { throw DesktopError.stale }
        if row["paused"].flag {
            try file.write(contentsOf: Data("\n[AgentPane · recording paused. Later output may be missing.]\n".utf8))
        }
        try file.synchronize()
        try await checkRecording()
        guard !needsTrailingGap || lastGaps > gaps else { throw DesktopError.stale }
        try Task.checkCancellation()
        // Publish only a verified copy and never replace an existing file or symlink.
        var opened = stat(), staged = stat()
        guard outsideData(), fstat(fd, &opened) == 0,
              fstatat(directory, temporary, &staged, AT_SYMLINK_NOFOLLOW) == 0,
              opened.st_ino == staged.st_ino, opened.st_dev == staged.st_dev, opened.st_nlink == 1,
              linkat(directory, temporary, directory, destination.lastPathComponent, 0) == 0
        else { throw DesktopError.storage }
    }
}
