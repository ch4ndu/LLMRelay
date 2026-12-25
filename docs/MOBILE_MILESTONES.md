# AgentPane Mobile rollout

The numbers preserve the original roadmap. Ship the local workflow first.
See [architecture](MOBILE_ARCHITECTURE.md) and the [phone setup guide](../mobile/README.md).

| Order | User outcome | Boundary |
| --- | --- | --- |
| Mobile 1A | Pair on the same LAN and see selected projects, active roles and waits. | Monitoring is the default. The Mac runs the work. |
| Mobile 1B | Guide the current Manager or decide an individual tool request. | Enable each action separately on the Mac. Unsupported requests stay there. |
| Mobile 3 | Check missed activity, decision history, local alerts and a widget. | Explicit review markers, best-effort checks and expiring counts. |
| Mobile 4 | Inspect scoped reports, checks, diffs and selected output. | Grant saved work and output separately. |
| Mobile 5 | Start a separate conversation and comment on saved lines. | Neither action sends Manager guidance. |
| Mobile 6 | Draft, start and supervise tasks, schedule drafts and deliver an approved result. | Review the starting revision and the task branch. Confirm push, open, update and merge separately. |
| Mobile 2 | Reach the same Mac over Tailscale. | Select the tunnel explicitly. Both routes share one grant. |

The implementation covers these slices. Before rollout, verify both phone
platforms against an awake Mac. Check pairing and trust rejection first,
then filtered results, recovery after Wi-Fi loss, guidance delivery,
competing permission decisions and revocation. Host tests and unsigned
builds alone cannot establish device readiness.
