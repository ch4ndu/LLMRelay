# AgentPane Mobile rollout

The numbers preserve the original roadmap. Ship the local workflow first.
See [architecture](MOBILE_ARCHITECTURE.md) and the [phone setup guide](../mobile/README.md).

| Order | User outcome | Boundary |
| --- | --- | --- |
| Mobile 1A | Pair on the same LAN and see selected projects, active roles and waits. | Monitoring is the default. The Mac runs the work. |
| Mobile 1B | Guide the current Manager or decide an individual tool request. | Enable each action separately on the Mac. Unsupported requests stay there. |
| Mobile 3 | Catch up on alerts, decisions and history. | Define delivery guarantees and privacy before adding notifications. |
| Mobile 4 | Inspect scoped reports, checks, diffs and selected output. | Review what each device can read before exposing artifacts. |
| Mobile 5 | Start a separate Chat and leave feedback tied to what was reviewed. | Keep discussion distinct from Manager instructions. |
| Mobile 6 | Delegate using saved configurations, then supervise the work. | Each new lifecycle action needs its own authority and recovery rules. |
| Mobile 2 | Reach the same Mac over Tailscale. | Add an explicit route while retaining device authentication and project scope. |

Mobile 1A and 1B share one delivery. Before rollout, verify both phone
platforms against an awake Mac. Check pairing and trust rejection first,
then filtered results, recovery after Wi-Fi loss, guidance delivery,
competing permission decisions and revocation. Host tests and unsigned
builds alone cannot establish device readiness.
