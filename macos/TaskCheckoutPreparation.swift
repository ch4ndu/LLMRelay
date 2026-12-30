import SwiftUI

let retiredCheckoutNotice = "New work needs a separate workspace. Create a new draft and choose a starting branch. Existing edits stay in the original folder."

extension J {
    var mainCheckout: Bool {
        self["workspace_mode"] == "main_checkout" || self["workflow"]["workspace_mode"] == "main_checkout"
    }

    func recordedCheckout(in project: J) -> J {
        let workflow = self["workflow"]
        let checkout = workflow["checkout_scope"]
        guard mainCheckout, workspaceCurrent, checkout["workspace_mode"] == "main_checkout",
              checkout["task_id"] == self["id"], checkout["project_id"] == project["id"],
              checkout["selection_revision"] == workflow["selection_revision"],
              checkout["repository_identity"] == project["repository_identity"],
              checkout["checkout_root"] == project["repository_path"],
              checkout["checkout_root"].text.hasPrefix("/"), checkout["checkout_root"] != "/",
              checkout.has("scope_hash", "selection_hash", "configuration_hash", "writer_policy_hash", "repository_identity")
        else { return .null }
        return checkout
    }
}

extension PreparationScope {
    var supportsWorkspace: Bool {
        !main && (projectSetup ? task.isNull : task.isolatedTask)
    }
}

struct SeparateWorkspaceChoice: View {
    let select: () -> Void

    var body: some View {
        Text("This draft uses the original folder. Choose a separate workspace to continue. Review the starting branch before queueing.")
            .fixedSize(horizontal: false, vertical: true)
        Button("Use a separate workspace", action: select)
    }
}
