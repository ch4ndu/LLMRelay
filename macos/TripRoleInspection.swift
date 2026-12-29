import Foundation

private struct TripRoleInspection {
    let issue: String?
    let requiresWorktree: Bool
    let taskAccess: Bool
    let managerTerminal: Bool

    init?(_ row: J, installation: J) {
        let version = row["executable_version"]
        guard row.matches(installation, "executable_version"),
              let profile = row.fields["profile_version"], profile.isNull || profile.present,
              let issue = row.fields["issue"], issue.isNull || issue.present,
              case .bool(let worktree) = row["requires_worktree"],
              case .bool(let access) = row["task_access"],
              case .bool(let terminal) = row["manager_terminal_supported"],
              version.present || (version.isNull && installation["executable_path"].isNull && profile.isNull && issue.present),
              profile.present || issue.present, !access || issue.isNull,
              !terminal || (row["role"] == "manager" && profile.present) else { return nil }
        self.issue = issue.isNull ? nil : issue.text
        requiresWorktree = worktree
        taskAccess = access
        managerTerminal = terminal
    }
}

struct TripSessionProbe {
    let profile: J
    let role: String
    private let main: Bool
    private let fullAccess: Bool

    init?(retrying session: J, task: J) {
        let launch = session["launch"]
        guard task.workspaceCurrent, launch["provider"] == session["provider"],
              let access = task.fields["task_access"] else { return nil }
        let active = access["state"] == "active"
        guard access.isNull || (active && access["grant_id"].present) ||
                (access["state"].oneOf("revoked", "expired") && access["grant_id"].isNull) else { return nil }
        self.init(launch: launch, role: session["role"].text, main: task["workspace_mode"] == "main_checkout",
                  fullAccess: active)
    }

    init?(unversionedLaunch launch: J) {
        self.init(launch: launch, role: launch["role"].text, main: false, fullAccess: false)
    }

    private init?(launch: J, role: String, main: Bool, fullAccess: Bool) {
        let choice = TicketRole(launch)
        guard RunRole.tripOrder.contains(role), launch["role"].text == role, choice.complete,
              launch["actor"].isNull || launch["actor"] == launch["role"] else { return nil }
        profile = choice.config
        self.role = role
        self.main = main
        self.fullAccess = fullAccess
    }

    func issue(in inspection: RuntimeInspection) -> String? {
        inspection.issue(profile, role: role, main: main, fullAccess: fullAccess)
    }
}

struct RuntimeInspection {
    let preview: J
    private let selections: [TicketRole: Selection]
    private let agyIssue: String?

    private struct Selection {
        let installation: J
        let check: J
        let roles: [String: TripRoleInspection]?
    }

    init(preview: J, agyStatus: J = .null) {
        self.preview = preview
        let checks = preview["checks"].items
        let installations = preview["installations"].items
        // Only a uniformly old response can use installation-wide compatibility.
        let legacy = checks.allSatisfy { $0.fields["trip_roles"] == nil }
        selections = Self.parse(checks, installations: installations, legacy: legacy) ?? [:]
        agyIssue = installations.first { $0["provider"] == "agy" }.flatMap {
            agyProbeIssue($0, status: agyStatus, exactTripRole: !legacy)
        }
    }

    private static func parse(_ checks: [J], installations: [J], legacy: Bool) -> [TicketRole: Selection]? {
        var selections: [TicketRole: Selection] = [:]
        var tools: [String: J] = [:]
        for tool in installations {
            let provider = tool["provider"].text
            guard providerIDs.contains(provider), tools[provider] == nil else { return nil }
            tools[provider] = tool
        }
        for check in checks {
            let key = TicketRole(check)
            guard key.complete, selections[key] == nil, let tool = tools[key.provider] else { return nil }
            var roles: [String: TripRoleInspection] = [:]
            if !legacy {
                let rows = check["trip_roles"].items
                guard rows.count == RunRole.tripOrder.count else { return nil }
                for row in rows {
                    let role = row["role"].text
                    guard RunRole.tripOrder.contains(role), roles[role] == nil,
                          let result = TripRoleInspection(row, installation: tool) else { return nil }
                    roles[role] = result
                }
            }
            selections[key] = Selection(installation: tool, check: check, roles: legacy ? nil : roles)
        }
        guard Set(selections.keys.map(\.provider)) == Set(tools.keys) else { return nil }
        return selections
    }

    func installation(_ profile: J) -> J {
        selections[TicketRole(profile)]?.installation ?? .null
    }

    func issue(_ profile: J, role: String, expectedVersion: String = "", main: Bool = false,
               fullAccess: Bool = false) -> String? {
        let invalid = "The service could not confirm compatibility. Check the service version and inspect again."
        guard RunRole.tripOrder.contains(role), let selection = selections[TicketRole(profile)] else { return invalid }
        let cli = selection.installation
        if fullAccess, let issue = taskAccessIssue(main: main, providers: [cli["provider"].text]) { return issue }
        if let roles = selection.roles {
            guard let result = roles[role] else { return invalid }
            if let issue = result.issue { return settingsIssue(selection.check, issue: issue) }
            if let issue = tripVersionIssue(cli, expectedVersion: expectedVersion) { return issue }
            if role == "manager" && !result.managerTerminal {
                return managerTerminalIssue(provider: cli["provider"], supported: false)
                    ?? "This version can’t open an interactive Manager here. Check for compatibility updates or choose another Manager."
            }
            if main && result.requiresWorktree { return separateWorkspaceIssue(cli, single: false) }
            if fullAccess && !result.taskAccess { return taskAccessPromptIssue(cli) }
        } else {
            do {
                if let issue = try tripProbeIssue(cli, check: selection.check, expectedVersion: expectedVersion) { return issue }
                if role == "manager", let issue = managerTerminalIssue(cli) { return issue }
                if main, let issue = try mainCheckoutIssue(cli, check: selection.check, single: false) { return issue }
                if fullAccess, let issue = taskAccessProfileIssue(cli, single: false) { return issue }
            } catch { return invalid }
        }
        return cli["provider"] == "agy" ? agyIssue : nil
    }
}
