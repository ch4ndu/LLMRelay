import SwiftUI

extension J {
    var checksHeld: Bool { self["run_controls"]["enabled"].flag && self["run_controls"]["hold_checks"].flag }
}

struct QueueLimits: Equatable {
    var enabled: Bool
    var paused: Bool
    var starts: Int64
    var failures: Int64
    var concurrency: Int64
    var holdChecks: Bool

    init?(_ value: J) {
        guard case .bool(let enabled) = value["enabled"], case .bool(let paused) = value["paused"],
              case .bool(let hold) = value["hold_checks"],
              let starts = value["start_limit"].number, (1...100).contains(starts),
              let failures = value["failure_limit"].number, (1...20).contains(failures),
              let concurrency = value["concurrency_limit"].number, (1...2).contains(concurrency) else { return nil }
        self.enabled = enabled
        self.paused = paused
        self.starts = starts
        self.failures = failures
        self.concurrency = concurrency
        holdChecks = hold
    }

    func command(project: J, reset: Bool) -> J {
        ["kind": "set_run_controls", "project_id": project["id"], "expected_version": project["version"],
         "operation_id": .string(UUID().uuidString), "enabled": .bool(enabled), "paused": .bool(enabled && paused),
         "start_limit": .int(starts), "failure_limit": .int(failures), "concurrency_limit": .int(concurrency),
         "hold_checks": .bool(enabled && holdChecks), "reset": .bool(enabled && reset)]
    }

    static func status(_ value: J) -> String {
        guard let limits = QueueLimits(value) else { return "Run limits unknown" }
        guard limits.enabled else { return "Run limits off" }
        var parts: [String] = []
        switch value["stop_reason"].text {
        case "paused": parts.append("Automatic starts paused")
        case "start_limit": parts.append("Start limit reached")
        case "failure_limit": parts.append("Failure limit reached")
        default: parts.append("Run limits on")
        }
        if limits.holdChecks { parts.append("New checks on hold") }
        return parts.joined(separator: " · ")
    }

    static func counts(_ value: J) -> String {
        guard let limits = QueueLimits(value), limits.enabled else { return "" }
        let starts = value["starts"].number.map(String.init) ?? "?"
        let failures = value["consecutive_failures"].number.map(String.init) ?? "?"
        let active = value["active_tasks"].number.map(String.init) ?? "?"
        return "\(starts)/\(limits.starts) starts · \(failures)/\(limits.failures) consecutive failures · \(active)/\(limits.concurrency) active tasks"
    }

    func effect(previous: J, reset: Bool) -> String {
        if !enabled {
            return "Remove this project’s run limits and clear both counts. Eligible tasks and approved checks can start now and use credits."
        }
        let clear = reset || !previous["enabled"].flag
        guard let used = clear ? 0 : previous["starts"].number,
              let failed = clear ? 0 : previous["consecutive_failures"].number else {
            return "Current counts are unknown. Eligible tasks and approved checks could start now and use credits."
        }
        let remaining = max(0, starts - used)
        let stopped = paused || remaining == 0 || failed >= failures
        let pickup = stopped ? "Automatic starts will wait." : "Up to \(remaining) more tasks can start automatically and use credits."
        let checks = holdChecks ? "Hold new AgentPane checks, including approved checks." : "Approved AgentPane checks can run."
        return """
        \(pickup) \(clear ? "Start both counts at zero." : "Keep both counts.")
        \(starts) automatic starts · \(failures) consecutive failures · \(concurrency) active at once
        \(checks)
        """
    }
}

@MainActor
struct QueueLimitEditor: View {
    let project: J
    let original: QueueLimits
    let canSave: Bool
    let cancel: () -> Void
    let review: (QueueLimits, Bool) -> Void
    @State private var draft: QueueLimits
    @State private var reset = false

    init(project: J, original: QueueLimits, canSave: Bool, cancel: @escaping () -> Void,
         review: @escaping (QueueLimits, Bool) -> Void) {
        self.project = project
        self.original = original
        self.canSave = canSave
        self.cancel = cancel
        self.review = review
        _draft = State(initialValue: original)
    }

    var body: some View {
        let current = project["run_controls"]
        VStack(alignment: .leading, spacing: 14) {
            Toggle("Use run limits for this project", isOn: $draft.enabled).font(.headline)
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if draft.enabled {
                        Stepper("Automatic starts · \(draft.starts)", value: $draft.starts, in: 1...100)
                        HStack {
                            Stepper("Consecutive failures · \(draft.failures)", value: $draft.failures, in: 1...20)
                            DesktopHelp("Consecutive failures", "Each automatic task counts once when an agent, workspace or check fails, or the task needs recovery. Reaching review without a failure breaks the streak. Once the limit stops starts, review the failures before resetting the counts or raising the limit.")
                        }
                        Text("Reaching either limit stops new automatic starts. This includes automatic agent checks and tasks with Full access. Individual starts are separate.")
                        Picker("Active tasks at once", selection: $draft.concurrency) {
                            Text("1").tag(Int64(1))
                            Text("2").tag(Int64(2))
                        }.pickerStyle(.segmented).frame(width: 280)
                        Text("This limit also applies to individual starts. Folder and service limits still apply.")
                        Divider()
                        Toggle("Pause automatic starts", isOn: $draft.paused)
                        Toggle("Hold new AgentPane builds and tests", isOn: $draft.holdChecks)
                        Text("This holds all new checks that AgentPane runs, even with approval. Agents can still run their own permitted commands. Running work continues.")
                        if original.enabled {
                            Divider()
                            Toggle("Reset start and failure counts", isOn: $reset)
                            Text(QueueLimits.counts(current))
                        }
                    } else {
                        Text(original.enabled
                             ? "Turning limits off clears both counts and releases any holds set here."
                             : "Set a limit on automatic starts, stop after consecutive failures, reduce parallel work or hold new checks.")
                    }
                    Text("Run limits do not change permissions, switch Manual to Automatic or cap spending.")
                        .foregroundColor(.secondary)
                }.frame(maxWidth: .infinity, alignment: .leading).fixedSize(horizontal: false, vertical: true)
            }
            Divider()
            HStack {
                Button("Cancel") { cancel() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button("Review changes…") { review(draft, reset) }
                    .desktopAction(.primary)
                    .disabled(!canSave || (!draft.enabled && !original.enabled) || (draft == original && !reset))
            }
        }
    }
}
