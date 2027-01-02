import Foundation

actor PreviewChat {
    private final class Conversation {
        var output: Data
        var revision: Int64
        var presented: Int64?
        var recordingNext: Int64?
        var remaining = Data()
        var nextReply = 0
        let native: J?
        var line = 0

        init(output: Data, revision: Int64, native: J?) {
            self.output = output
            self.revision = revision
            self.native = native
        }

        // Only echoes the sample's own typing. Nothing leaves the Preview.
        func echo(_ input: String) {
            let shell = native?["mode"] == "shell"
            let prompt = shell ? "tides % " : "❯ "
            var shown = ""
            for scalar in input.unicodeScalars {
                switch scalar.value {
                case 13:
                    shown += "\r\n" + (line == 0 ? "" : shell ? "Sample only. No command ran.\r\n" :
                        "Sample only. Claude wasn’t contacted.\r\n") + prompt
                    line = 0
                case 3:
                    shown += "^C\r\n" + prompt
                    line = 0
                case 127 where line > 0:
                    shown += "\u{8} \u{8}"
                    line -= 1
                case 32...126:
                    shown.unicodeScalars.append(scalar)
                    line += 1
                default: break
                }
            }
            remaining.append(Data(shown.utf8))
        }

        func reviewed(_ frame: J) -> Bool {
            let end = Int64(output.count)
            return end > 0 && presented == end && frame["expected_output"].number == end
        }
    }

    private let identity: DesktopIdentity
    private var seed: J
    private var threads: [ChatTarget: Conversation] = [:]
    private var owner: (target: ChatTarget, binding: UUID, sequence: Int64)?
    private var usedBindings = Set<UUID>()

    init(snapshot: PreviewSnapshot) throws {
        identity = snapshot.identity
        seed = snapshot.state
        for (target, output) in snapshot.chatOutput {
            let row = target.row(in: snapshot.state)
            guard let revision = row["attachment_revision"].number,
                  row["used_bytes"].number == (row.nativeChat == nil ? Int64(output.count) : 0)
            else { throw DesktopError.invalid }
            threads[target] = Conversation(output: output, revision: revision, native: row.nativeChat)
        }
    }

    func invalidate() {
        seed = .null
        owner = nil
        threads.removeAll()
        usedBindings.removeAll()
    }

    private func check(_ caller: DesktopIdentity) throws {
        try Task.checkCancellation()
        guard !seed.isNull else { throw CancellationError() }
        guard caller == identity else { throw DesktopError.changed }
    }

    func state(_ request: DesktopRequest, identity: DesktopIdentity) throws -> J {
        try check(identity)
        guard request.path == "/api/state", request.body == nil else { throw DesktopError.unsupported }
        var page = seed
        var rows = seed["chat"]["rows"].items
        var used: Int64 = 0
        for index in rows.indices {
            guard let thread = threads[ChatTarget(rows[index])] else { throw DesktopError.invalid }
            rows[index]["attachment_revision"] = .int(thread.revision)
            guard thread.native == nil else { continue }
            rows[index]["used_bytes"] = .int(Int64(thread.output.count))
            used += Int64(thread.output.count)
        }
        page["chat"]["rows"] = .array(rows)
        page["chat"]["used_bytes"] = .int(used)
        guard page["chat"].validChatProjection else { throw DesktopError.invalid }
        return page
    }

    private func conversation(_ body: J, target: ChatTarget) throws -> Conversation {
        guard body["chat_id"] == .string(target.id), body["epoch"] == .string(target.epoch),
              let thread = threads[target] else { throw DesktopError.stale }
        return thread
    }

    func read(_ request: DesktopRequest, identity: DesktopIdentity, target: ChatTarget) throws -> J {
        try check(identity)
        guard request.path == "/api/chat/read" else { throw DesktopError.unsupported }
        guard let query = request.body, query.validChatRead, let cursor = query["cursor"].number,
              let offset = Int(exactly: cursor) else { throw DesktopError.invalid }
        let thread = try conversation(query, target: target)
        let live = query["mode"] == "live"
        guard live || thread.native == nil, offset <= thread.output.count else { throw DesktopError.stale }
        if live {
            guard target.row(in: seed)["state"] == "open", cursor == 0 || cursor == thread.presented else {
                throw DesktopError.stale
            }
        } else {
            guard cursor == 0 || cursor == thread.recordingNext else { throw DesktopError.stale }
        }

        // At the live end each poll releases one chunk. Reloading or reading a recording cannot advance playback.
        let streaming = live && offset == thread.output.count && !thread.remaining.isEmpty
        let bytes = streaming ? Self.chunk(thread.remaining, limit: 64)
                              : Self.chunk(thread.output.dropFirst(offset), limit: 65_536)
        let next = cursor + Int64(bytes.count)
        let more = offset + bytes.count < thread.output.count
        var page: J = ["chat_id": query["chat_id"], "epoch": query["epoch"], "cursor": query["cursor"],
                       "data": .string(bytes.base64EncodedString()), "next": .int(next), "more": .bool(more), "gap": false]
        if live, thread.native != nil {
            page["job"] = .int(Self.job)
            page["input_ready"] = true
        } else if live {
            page["turn_pending"] = .bool(thread.remaining.count > (streaming ? bytes.count : 0))
        }
        guard page.chatChunk(for: query) == bytes else { throw DesktopError.invalid }
        try Task.checkCancellation()
        if streaming {
            thread.output.append(bytes)
            thread.remaining.removeFirst(bytes.count)
            thread.recordingNext = nil
        }
        if live {
            thread.presented = next
        } else {
            thread.recordingNext = more ? next : nil
        }
        return page
    }

    private static func chunk(_ data: Data, limit: Int) -> Data {
        var end = data.startIndex + min(data.count, limit)
        while end > data.startIndex && end < data.endIndex && data[end] & 0xc0 == 0x80 {
            end -= 1
        }
        return data.prefix(upTo: end)
    }

    func terminal(_ request: DesktopRequest, identity: DesktopIdentity, target: ChatTarget) throws -> J {
        try check(identity)
        guard request.path == "/api/chat/terminal" else { throw DesktopError.unsupported }
        guard let frame = request.body, frame.validChatTerminal, let sequence = frame["sequence"].number,
              let binding = UUID(uuidString: frame["binding"].text),
              binding.uuid.6 >> 4 == 4, binding.uuid.8 & 0xc0 == 0x80 else { throw DesktopError.invalid }
        let thread = try conversation(frame, target: target)
        let row = target.row(in: seed)
        let native = thread.native != nil
        guard native || seed["chat"]["available"].flag, row["state"] == "open", row["keyboard_available"].flag else {
            throw DesktopError.unavailable
        }
        guard request.kind != (native ? "message" : "input") else { throw DesktopError.unsupported }
        try Task.checkCancellation()
        if request.kind == "attach" {
            guard frame.fields["expected_job"] == (native ? J.int(Self.job) : nil),
                  frame["expected_attachment_revision"].number == thread.revision, thread.reviewed(frame),
                  usedBindings.count < 8192, !usedBindings.contains(binding) else { throw DesktopError.stale }
            // A lost detach on a switch cannot leave a second keyboard owner.
            if let old = owner, old.target != target, let other = threads[old.target] {
                other.revision += 1
            }
            usedBindings.insert(binding)
            thread.revision += 1
            owner = (target, binding, 0)
        } else {
            guard let current = owner, current.target == target, current.binding == binding else {
                throw DesktopError.stale
            }
            let isMessage = request.kind == "message"
            // Refusing a send during a pending turn leaves the binding usable for resize and detach.
            if isMessage, !thread.remaining.isEmpty { throw DesktopError.stale }
            guard sequence - 1 == current.sequence, !isMessage || thread.reviewed(frame) else {
                owner = nil
                throw DesktopError.stale
            }
            switch request.kind {
            case "message":
                let answer = Self.replies[thread.nextReply].replacingOccurrences(of: "\n", with: "\r\n")
                let bytes = Data(("\r\n" + answer + "\r\n❯ ").utf8)
                // Stop before the live tail would rotate. The seed's recording limits are larger.
                guard Int64(thread.output.count + bytes.count) <= J.chatMiB else { throw DesktopError.tooLarge }
                try Task.checkCancellation()
                thread.remaining = bytes
                thread.nextReply = (thread.nextReply + 1) % Self.replies.count
            case "input":
                guard let bytes = Data(base64Encoded: frame["data"].text),
                      Int64(thread.output.count + thread.remaining.count + 64 * bytes.count) <= J.chatMiB
                else { throw DesktopError.tooLarge }
                thread.echo(String(decoding: bytes, as: UTF8.self))
            case "resize", "detach":
                break
            default:
                throw DesktopError.unsupported
            }
            owner = request.kind == "detach" ? nil : (target, binding, sequence)
        }
        return ["kind": frame["kind"], "chat_id": frame["chat_id"], "epoch": frame["epoch"],
                "binding": frame["binding"], "sequence": frame["sequence"]]
    }

    private static let job: Int64 = 1
    private static let replies = [
        "Try “North Pier · 00:15”. Keep the date on its own line.",
        """
        A passenger standing at the pier needs the date on the clock above the gate. Put “Saturday, 00:15” \
        beside the ferry name. Keep Friday on the timetable heading so the last boat is easy to find after midnight.
        """,
        """
        Here is a draft for the night crossing.

        At the ticket desk
        ------------------
        Start with the date of travel. Someone looking at
        a ticket on Friday evening may be catching a boat
        that leaves on Saturday morning.

        North Pier
        Friday service
        Gate 4
        Board Friday, 23:45
        Depart Saturday, 00:15

        At the gate
        -----------
        Show the departure first. A narrow display can
        stack the pier and time without hiding the gate.

        | Gate | Pier     | Local time |
        |------|----------|------------|
        |  4   | North    | Sat 00:15  |
        |  2   | Lantern  | Sat 01:30  |
        |  7   | East     | Sat 02:59  |
        |  1   | Market   | Sat 03:00  |

        On the timetable
        ----------------
        Keep the overnight boats together. Read each
        departure in the time zone of the port before
        deciding which timetable should list it.

        | Port clock | Service day |
        |------------|-------------|
        | Fri 23:59  | Friday      |
        | Sat 00:00  | Friday      |
        | Sat 00:15  | Friday      |
        | Sat 02:59  | Friday      |
        | Sat 03:00  | Saturday    |
        | Sat 03:01  | Saturday    |

        The boundary in Kotlin
        ----------------------
        val local = sailing.atZone(port)
        val date = local.toLocalDate()
        val serviceDay = if (local.hour < 3) {
            date.minusDays(1)
        } else {
            date
        }

        A useful check
        --------------
        Set two phones to different time zones and look
        up the same departure. Both should show Gate 4,
        Saturday at 00:15, under Friday service.

        Then look up the Market boat. At exactly 03:00
        the heading and the departure both say Saturday.
        """,
        """
        A bell across the harbor rings,
        A gull folds up its silver wings.
        The clock ticks on, the lights stay bright,
        And Friday sails to morning light.
        """
    ]
}
