# Third-party notices

AgentPane uses the Rust dependencies pinned in `Cargo.lock`.

The TRIP Explorer 0.19.0 snapshot in `resources/trip-explorer/0.19.0/`
contains verbatim templates, runtime scripts and the adaptation contract
from `trip-explorer-workflow` commit `1351972ddf48d1fde2e7d3f4900eb0a8a1f1aa4f`.
Its source manifest records the SHA-256 digest of each file. The app's
workflow definition, prompts and transport overlay are maintained separately.

The local TRIP Explorer 0.17.0 development snapshot in
`resources/trip-explorer/0.17.0/` contains verbatim templates, runtime scripts
and the adaptation contract from `trip-explorer-workflow` with local changes
on top of `47a05f5b88ea1e3491abee1195a24b369ff64bd8`. Its source manifest
identifies the local inventory and pins each included file by SHA-256.
The earlier 0.16.0 snapshot came from
`3a5a25066b800dfe1baf3de7a19c6e7d085618ff`. AgentPane maintains its
workflow definition and transport overlay separately.

The TRIP Explorer skills, references, and optional helper scripts bundled under `resources/trip-explorer/0.9.0/` come from the selected local `trip-explorer-workflow` v0.9.0 checkout. That checkout contained local changes, so the bundled content hashes identify the snapshot; the upstream Git commit alone does not. These resources are preserved verbatim. AgentPane's transport and enforcement overlay is maintained separately in `resources/prompts/trip-overlay.md` and `resources/workflows/trip-explorer-0.9.0-agentpane-1.json`. The selected source checkout did not include a license file; this notice does not assign a license to its contents.

## Local package inventory

The root [MIT license](LICENSE) covers AgentPane’s own code. Third-party
materials retain their original terms. In a local package, consult
`licenses/index.json` beside this file for the target’s locked Cargo graph,
declared licenses and the original texts collected under `licenses/`.
The graph can include build and test dependencies.

Before distribution, review entries flagged `review_required`, bundled
upstream components and any additional notice obligations. Confirm
redistribution rights for each TRIP snapshot separately. The manifests
document provenance and do not establish a license grant.
