# Documentation map

Start with [제품 의도와 설계 기준](product-intent.md) for the user outcomes, trade-offs, decision history and [remaining verification](product-intent.md#plan). The [Linux guide](linux.md) covers headless operation.

| Document | Role | Read when |
|---|---|---|
| [decisions.md](decisions.md) | Records each decision and who made it | Before you change scope or direction |
| [architecture.md](architecture.md) | Explains how the system is built and why, including the verification plan and the milestones | When you first start on the project |
| [contract.md](contract.md) | Normative externally observable behaviour: routes, headers, body invariance, state machine, error mapping, selection, and file formats | Before implementing or testing any behaviour |
| [user-guide.md](user-guide.md) | Korean user guide: install, tray, app window, accounts, cutover with `wire`, troubleshooting. Non-normative. | Before using quota-baton day to day or running the cutover |
| [account-routing-design.md](account-routing-design.md) | D20 routing controls and [D37 planned Auto preference](account-routing-design.md#auto). The current contract C7 and C12 retain observation-only forecasting. | When evaluating cache preservation, reset waits or new-session placement changes |
| [routing-recorder.md](routing-recorder.md) | Optional default-off metadata capture, its bounds and incomplete replay coverage. Non-normative operator notes. | Before enabling capture or interpreting an export |
| [forecast-log.md](forecast-log.md) | Optional live forecast inputs, pending observations, storage bounds and collection health. Non-normative operator notes. | Before collecting or exporting the seven-day N7 log |
| [tray-v2.md](tray-v2.md) | Approved R5 tray visuals and interactions, including the later every-time credits confirmation decision. Supersedes the old tray layout in architecture §10. | Before changing tray presentation, input, theme or notification wording |
| [architecture-overview.html](architecture-overview.html) | Korean visual overview of the three documents above, for the owner. It is non-normative: where it differs, the documents above win. | To grasp the design quickly; open it in a browser |

Rules:
- A normative statement lives in exactly one place. Behaviour belongs in `contract.md`; design rationale belongs in `architecture.md`.
- When two documents conflict, stop and resolve the conflict in the document that owns the statement.
- Research evidence lives under `.sandbox/research/`. It is git-ignored, may hold sensitive local detail, and is never normative.
