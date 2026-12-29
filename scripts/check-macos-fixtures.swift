import Foundation

@main
struct MacFixtures {
    @MainActor static func main() async {
        let arguments = Array(CommandLine.arguments.dropFirst())
        do {
            if arguments == ["background"] {
                try await BackgroundFixture.run()
            } else if arguments == ["trip-roles"] {
                checkTripRoles()
            } else if arguments.count == 2, arguments[0] == "slack", !arguments[1].isEmpty {
                try await OfflineFixture.run(fixtureURL: URL(fileURLWithPath: arguments[1]))
            } else {
                let usage = "Usage: check-macos-fixtures background | trip-roles | slack <fixture.json>\n"
                FileHandle.standardError.write(Data(usage.utf8))
                exit(2)
            }
        } catch {
            let message = "check-macos-fixtures: \(error.localizedDescription)\n"
            FileHandle.standardError.write(Data(message.utf8))
            exit(1)
        }
    }

    @MainActor
    private static func checkTripRoles() {
        let manager: J = ["provider": "codex", "model": "example", "effort": "high", "trip_profile_issue": .null]
        var worker = manager
        worker["effort"] = "medium"
        let cli: J = ["provider": "codex", "executable_version": "1.0", "ready": false,
                      "trip_unavailable_reason": "Explorer unavailable", "manager_terminal_supported": false,
                      "trip_task_access": false, "trip_requires_worktree": true]

        func check(_ profile: J, only selected: String, version: J = "1.0", ordinal: J = 0) -> J {
            var result = profile
            result["ordinal"] = ordinal
            result["plan"] = "unavailable"
            result["trip_roles"] = .array(RunRole.tripOrder.reversed().map { role -> J in
                let eligible = role == selected
                return ["role": .string(role), "executable_version": version,
                        "profile_version": eligible ? "fixture" : .null, "issue": eligible ? .null : "Choose another tool.",
                        "requires_worktree": .bool(role != "manager"), "task_access": .bool(eligible && role == "manager"),
                        "manager_terminal_supported": .bool(eligible && role == "manager")]
            })
            return result
        }

        let first = check(manager, only: "manager"), second = check(worker, only: "explorer", ordinal: 1)
        func matches(_ a: J, _ b: J) -> Bool {
            let preview: J = ["model_calls_required": 0, "checks": [a, b], "installations": [cli]]
            return matchesLocalPreview(preview, [TicketRole(manager).config, TicketRole(worker).config], trip: true)
        }
        precondition(matches(second, first))
        var swapped = first, other = second
        swapped["ordinal"] = 1
        precondition(!matches(swapped, second))
        other["ordinal"] = 0
        precondition(!matches(swapped, other))
        swapped["ordinal"] = "0"
        precondition(!matches(swapped, second))

        let opus: J = ["provider": "claude", "model": "claude-opus-5-6", "effort": "high"]
        var claude = cli
        claude["provider"] = "claude"
        claude["writer_unavailable_reason"] = "Writer unavailable"
        let observed = ProviderObservation(installation: claude, checks: [check(opus, only: "manager")], hash: "fixture")
        precondition(observed.claudeSuggestions(for: "manager").choices == [TicketRole(opus)])
        precondition(observed.claudeSuggestions(for: "explorer").issue == "Choose another tool.")
        precondition(observed.claudeSuggestions(for: "single_agent").issue == "Unavailable · Writer unavailable")

        var refused = observed.checks[0]
        refused["trip_roles"] = .array(refused["trip_roles"].items.map { row in
            guard row["role"] == "manager" else { return row }
            var manager = row
            manager["issue"] = "Sign in through Claude Code."
            manager["task_access"] = false
            return manager
        })
        let setup = ProviderInspections(), standalone = ProviderInspections()
        setup.record(ProviderObservation(installation: claude, checks: [refused], hash: "signed-out"))
        let editor = ClaudeModelLookup(setup: setup, standalone: standalone)
        precondition(editor.suggestions(for: "manager")?.issue == "Sign in through Claude Code.")
        editor.inspections.record(observed)
        let recovered = editor.suggestions(for: "manager")
        precondition(recovered?.choices == [TicketRole(opus)] && recovered?.issue == nil)
        standalone.record(observed)
        setup.invalidateChecks()
        precondition(editor.suggestions(for: "manager") == nil)
        let outside = ClaudeModelLookup(setup: nil, standalone: standalone)
        precondition(outside.suggestions(for: "manager")?.choices == [TicketRole(opus)])

        func inspect(_ checks: [J], tools: [J]? = nil) -> RuntimeInspection {
            RuntimeInspection(preview: ["checks": .array(checks), "installations": .array(tools ?? [cli])])
        }
        let mixed = inspect([second, first])
        checkFreshRetry(mixed, worker: TicketRole(worker).config)
        precondition(mixed.issue(manager, role: "manager", main: true) == nil)
        precondition(mixed.issue(manager, role: "manager", fullAccess: true) == nil)
        precondition(mixed.issue(manager, role: "explorer") == "Choose another tool.")
        precondition(mixed.issue(worker, role: "explorer") == nil)
        precondition(mixed.issue(worker, role: "manager") != nil)
        precondition(mixed.issue(worker, role: "explorer", main: true) != nil)
        precondition(mixed.issue(worker, role: "explorer", fullAccess: true) != nil)
        precondition(mixed.issue(manager, role: "manager", expectedVersion: "2.0") != nil)
        var wrong = manager
        wrong["model"] = "other"
        precondition(mixed.issue(wrong, role: "manager") != nil)
        precondition(inspect([first]).issue(worker, role: "manager") != nil)

        var old = cli
        old["ready"] = true
        old["trip_unavailable_reason"] = .null
        old["trip_supported_versions"] = ["1.0"]
        old["manager_terminal_supported"] = true
        precondition(inspect([manager], tools: [old]).issue(manager, role: "manager") == nil)
        precondition(inspect([manager]).issue(manager, role: "manager") == "Explorer unavailable")
        precondition(inspect([first], tools: [old, old]).issue(manager, role: "manager") != nil)
        for checks in [[first, first], [first, worker], [manager, second]] {
            precondition(inspect(checks, tools: [old]).issue(manager, role: "manager") != nil)
        }
        let rows = first["trip_roles"].items
        var broken = first
        let remaining = Array(rows.dropFirst())
        for value in [J.null, .array(remaining), .array([rows[1]] + remaining)] {
            broken["trip_roles"] = value
            precondition(inspect([broken], tools: [old]).issue(manager, role: "manager") != nil)
        }
        let changes: [(String, J?)] = [("executable_version", "2.0"), ("profile_version", .null),
                                       ("task_access", 1), ("issue", " "), ("issue", nil),
                                       ("requires_worktree", nil), ("manager_terminal_supported", false)]
        guard let index = rows.firstIndex(where: { $0["role"] == "manager" }) else { preconditionFailure() }
        for (key, value) in changes {
            var changed = rows
            var fields = rows[index].fields
            fields[key] = value
            changed[index] = .object(fields)
            broken["trip_roles"] = .array(changed)
            precondition(inspect([broken], tools: [old]).issue(manager, role: "manager") != nil)
        }

        let agy: J = ["provider": "agy", "model": "example", "effort": "high"]
        func agyIssue(_ version: J, installed: J, signIn: J) -> String? {
            let status: J = ["state": "installed", "version": installed, "runtime": "unqualified", "sign_in": signIn]
            let preview: J = ["model_calls_required": 0, "checks": [first, check(agy, only: "explorer", version: version, ordinal: 1)],
                              "installations": [["provider": "agy", "executable_version": version, "ready": false], cli]]
            precondition(matchesLocalPreview(preview, [TicketRole(manager).config, agy], trip: true))
            return RuntimeInspection(preview: preview, agyStatus: status).issue(agy, role: "explorer")
        }
        precondition(agyIssue("1.6.0", installed: "1.6.0", signIn: "cli_available") == nil)
        precondition(agyIssue("1.6.0", installed: "1.6.1", signIn: "cli_available") != nil)
        precondition(agyIssue("1.6.0", installed: "1.6.0", signIn: "authentication_required") != nil)
        precondition(agyIssue("1.6.0", installed: "1.6.0", signIn: "unchecked") != nil)
        precondition(agyIssue("1.5.20", installed: "1.5.20", signIn: "cli_available") != nil)
        print("TRIP role inspection checks passed")
    }

    private static func checkFreshRetry(_ inspection: RuntimeInspection, worker: J) {
        var session: J = ["role": "explorer", "provider": worker["provider"], "launch": worker]
        session["launch"]["role"] = "explorer"
        var task: J = ["workspace_mode": "isolated_worktree", "task_access": .null]
        guard let ordinary = TripSessionProbe(retrying: session, task: task) else { preconditionFailure() }
        precondition(ordinary.issue(in: inspection) == nil)
        task["task_access"] = ["state": "active", "grant_id": "fixture"]
        let granted = TripSessionProbe(retrying: session, task: task)
        precondition(granted?.issue(in: inspection)?.contains("usual prompts") == true)
        task["task_access"]["state"] = "blocked"
        precondition(TripSessionProbe(retrying: session, task: task) == nil)
        task["task_access"] = .null
        task["workspace_mode"] = "main_checkout"
        task["workflow"] = ["family": "trip", "workspace_mode": "main_checkout"]
        let original = TripSessionProbe(retrying: session, task: task)
        precondition(original?.issue(in: inspection)?.contains("Separate workspace") == true)
        session["launch"]["role"] = "manager"
        precondition(TripSessionProbe(retrying: session, task: task) == nil)
    }
}
