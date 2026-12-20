# Third-party notices

AgentPane uses the Rust dependencies pinned in `Cargo.lock`.

The current TRIP Explorer package in `resources/trip-explorer/0.15.3/` contains
verbatim templates, runtime scripts and the adaptation contract from the local
`trip-explorer-workflow` checkout at `01f14352da164d508a10432fbacfd18a49b76a3f`.
The source manifest records the SHA-256 of each file. AgentPane maintains its
own workflow definition and transport overlay separately.

The TRIP Explorer skills, references, and optional helper scripts bundled under `resources/trip-explorer/0.9.0/` come from the selected local `trip-explorer-workflow` v0.9.0 checkout. That checkout contained local changes, so the bundled content hashes identify the snapshot; the upstream Git commit alone does not. These resources are preserved verbatim. AgentPane's transport and enforcement overlay is maintained separately in `resources/prompts/trip-overlay.md` and `resources/workflows/trip-explorer-0.9.0-agentpane-1.json`. The selected source checkout did not include a license file; this notice does not assign a license to its contents.

The direct Rust dependency `toml` 0.8.23 is dual-licensed under MIT or Apache-2.0. The additional resolved crates are equivalent 1.0.2, hashbrown 0.17.1, indexmap 2.14.2, serde_spanned 0.6.9, toml_datetime 0.6.11, toml_edit 0.22.27, toml_write 0.1.2, and winnow 0.7.15. These use MIT or Apache-2.0 licensing, except winnow, which uses MIT. The exact inventory is recorded in `Cargo.lock`.

Before distributing outside this machine, regenerate the dependency inventory from the lockfile and include the corresponding license texts. The packaging script only creates local files.
