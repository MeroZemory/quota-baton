# quota-baton decision log

## Document status

| Field | Value |
|---|---|
| Role | Decision record: completed and pending decisions, and who made them |
| Lifecycle | Living document |
| Normativity | A decision marked Accepted is authoritative within its stated scope |
| Record dates | See each decision and its amendments. |

Each heading identifies the decision maker. **Accepted** applies within the recorded scope, subject to later amendments. **Proposed** awaits a decision. See [product intent](product-intent.md) for the current reading across decisions.

<a id="d1"></a>
## D1. Product scope — Accepted (user, 2026-10-13)

quota-baton is a personal local proxy and a Windows tray app. It rotates the user's own subscription accounts for genuine Claude Code and Codex CLI. It replaces the user's earlier proxy setup.

The user rejected both tools as buggy and memory-heavy, and rejected patching them because that would mean maintaining a hand-maintained fork.

<a id="d2"></a>
## D2. Pass-through only; no protocol translation — Accepted (user, 2026-10-13)

quota-baton does not translate between protocols. This includes using Claude models from Codex, which will never be supported.

<a id="d3"></a>
## D3. No client impersonation — Accepted (design owner, 2026-10-13)

quota-baton does not implement any of the following:
- TLS or HTTP fingerprint imitation
- header disguise
- identity or device rewriting
- client "cloaking"

It serves only genuine Claude Code and Codex CLI requests and changes only credentials (contract C3/C4).

The user asked for client impersonation, and the design owner declined to build it. The user has been told this.

<a id="d4"></a>
## D4. The orchestrator boundary: option C — Accepted (user direction, 2026-10-13)

The orchestrator does not know quota-baton exists and only chooses the provider. quota-baton does all account selection and switching.

The orchestrator keeps working unchanged in one case: when every account is exhausted, quota-baton returns the native limit errors, and the orchestrator's existing limit handling still applies.

Required the orchestrator changes are separate work in the the orchestrator repo:
- revise ADR-0032 and ADR-0040
- reverse H-0136
- drop per-account homes
- make Claude launches use the default config deterministically

The latter also resolves the Claude adapter env leak at `packages/claude-code-adapter/src/index.ts:147`. quota-baton exposes no orchestrator-specific API.

<a id="d5"></a>
## D5. Where accounts come from — Accepted (user, 2026-10-13; revised the same day at the user's request)

Accounts enter quota-baton in two ways: through its own OAuth login, or through **import from CPA's auth files**.

An import runs in one of two modes, so that a single-use refresh token never has two refreshers:
- **Linked.**
  - CPA stays the refresh owner, and quota-baton never calls a token endpoint for the account.
  - It re-reads CPA's file for that account to follow each rotation.
  - This needs no change to CPA and is usable during the shadow run.
- **Adopted.**
  - quota-baton becomes the sole refresh owner.
  - This is allowed only after CPA can no longer refresh the account: CPA has stopped for good, or the user has removed the file from CPA's auth directory.
  - It is a cutover step. The mechanism is D17.

Evidence behind the rule (2026-10-13):
- CPA refreshes **disabled** accounts as well. Its disabled Claude files were refreshed at 09:14. Disabling an account in CPA therefore does not hand over ownership.
- Rotated refresh tokens are single-use. Reusing one can revoke the whole token family (R1 §2, R2 §2), as in the 10-10 incident.

**Never imported:**
- `~/.codex`, `~/.claude`, Orca and the orchestrator homes. Their CLIs refresh the tokens themselves. Exception since 2026-10-19: an explicit, warned **takeover** from such a home under D18. It is never a silent import and never linked.

<a id="d6"></a>
## D6. Implementation language: Rust — Accepted (user, 2026-10-13)

The core and the tray are both Rust. The reasons:
- the memory target
- long-running stream stability
- a single executable
- first-party Windows bindings (`windows` crate)

Hot patching is handled by architecture rather than language. Config and accounts reload live, the tray is a separate process, and the core upgrades by takeover-and-drain. Python and TypeScript were considered and not preferred.

<a id="d7"></a>
## D7. Two processes: core and tray — Accepted (user, 2026-10-13)

The UI can crash, restart or be rebuilt without cutting live Claude Code or Codex streams.

<a id="d8"></a>
## D8. Providers — Accepted (user, 2026-10-13)

The MVP covers Claude and Codex.

Later, Anthropic-compatible API-key providers will be used from Claude Code: DeepSeek, Z.ai (GLM-5.3) and Xiaomi MiMo (v2.6 Pro). Using them from Claude Code is an assumption stated to the user and not yet contradicted.

pi agent and other non-genuine clients are out of scope.

Orca-managed Codex homes are not wired at cutover; the user does not use Orca (2026-10-13). quota-baton has no Orca-specific code, so a Codex CLI in any home that is pointed at it still works.

<a id="d9"></a>
## D9. Hands-off live configuration; cutover is the user's decision — Accepted (user, 2026-10-13)

Without explicit approval, none of these are modified:
- the live CPA config and auth files
- `~/.codex/config.toml`
- `~/.claude/settings.json`
- `%APPDATA%\herdr\bin\codex.ps1`

The server binds only to 127.0.0.1, and the repo and docs contain no secrets. The previous proxy stays installed until quota-baton is stable.

The herdr shim requires `openai_base_url` to remain a top-section key in `~/.codex/config.toml`.

<a id="d10"></a>
## D10. Mid-session hand-off: relay as the genuine clients do — Accepted (user direction "the way Codex and Claude do it", 2026-10-13)

Codex and Claude Code replay their encrypted or signed conversation items verbatim on every turn and never strip them: Codex reasoning and compaction blobs, Claude thinking signatures. quota-baton does the same. It never strips, rewrites or reorders them, and it has no hand-off rewrite.

**Evidence: V2 HTTP cells, 2026-10-13.**
- Items minted by account A and sent to account B: 200. They are silently ignored, because the input-token count equals the stripped body. This holds inside a tool-use turn as well.
- Tampered items on the minting account: 400. Along with the token-count comparison, this supports validation and dropping in the tested cases; it is not a universal rule about foreign items.
- The tested moved sessions completed, with the first turn cache-cold and earlier hidden reasoning apparently unused. This observation does not guarantee that every later model/account/path or compaction item can resume without loss or rejection.

**Evidence scope clarified, 2026-10-20 (no relay behaviour change).** Local transcript resumption, cache reuse and preserved reasoning are distinct. Current official Claude API documentation describes separate model, account and prefix checks. Those statements do not establish subscription OAuth or Codex behaviour. The [routing design supplement](account-routing-design.md) records sources and routing rationale. Routing controls and churn defaults are accepted under D20; forecasting remains observation-only. D10 continues to require verbatim relay, not stripping or rewriting opaque history to force a hand-off.

**Withdrawn:** C4 exceptions E1, E2, E3 and E2r, and header exception H3.

**Residual risk.**
- Codex remote-compaction blobs may be rejected on another account. The previous proxy logs show 3 such 400s after it lost a session binding, with the minting account unconfirmed (R8 I-16).
- Stripping cannot help there, because the blob is the earlier history. Persistent, sticky bindings (C7) keep a session on its minting account instead.
- The ledger records upstream error codes, so the failure is visible if it happens.

Rejected alternative: keeping full transcripts in the proxy, as earlier proxies do. It is the measured cause of their memory use (R6, R7).

<a id="d11"></a>
## D11. Account-switching policy — Accepted (decided by a P2 blind panel at the user's request, 2026-10-13)

The user delegated this decision to independent reviewers. Three models answered a neutral sheet blind: Opus 5.5 max, Fable 5.1 xhigh and Codex gpt-6.1-sol. The sheet, the answers and the union of conditions are in `.sandbox/reviews/switch-policy-blind-panel.md`. The normative rules are in contract C7.

**Goal:** minimize tokens re-read after cache misses, keep perishable quota from expiring unused, and need no user attention.

1. **New sessions: soonest weekly reset first (unanimous).**
   - The choice is limited to accounts that pass a gate on projected usage (in-flight requests included): 5-hour below 90 %, weekly below 90 %, or below 98 % within about 5 h of its reset.
   - If none passes, the account with the most headroom is used.
2. **Live sessions: move only when forced or free ("staged 1B"; Opus and Fable chose 1B, Codex 1A).**
   - **Forced:** the account becomes unusable (a limit, auth still failing after a refresh, or a user pause). A limit that resets within 60 s holds the request instead.
   - **Lower-affinity heuristic:** after at least 1 h idle (this does not establish cache expiry on every account), but only if the current account fails the gate (D15 adds: or is at its spread threshold). V2 confirmed Codex's objection: the tested move kept that conversation working but did not reuse its earlier hidden reasoning, so a move that is not needed is avoided.
   - **Overload (added by D15):** a bounded rebalance at a request boundary when an account is concentrated and another has room.
3. **Rejected:** restoring immediately when a preferred account recovers (unanimous), and moving warm sessions early to use expiring weekly quota (unanimous). New-session placement serves that goal without a cache cost.
4. **No priority list.** Per-account **drain** rejects new sessions while existing sessions stay. D20 supersedes the old drain-only restriction with project/root `strict`, `recover` and default `rebalance` policies. `allow_credits` remains separate and off by default.
5. **Tuning from data:** the ledger records moves, the weekly quota left unused at each reset, and forced moves per gate crossing.
6. **Caution:** the 88 % post-switch Codex cache figure may reflect shared prefixes rather than true cross-account sharing. Codex rules are not relaxed before a clean test.

<a id="d12"></a>
## D12. WebSocket permessage-deflate — Accepted (user, 2026-10-13): off by default; decide after an M3 A/B measurement

**Loopback leg (Codex ↔ quota-baton): always declined.** Compression saves nothing on loopback.

**Upstream leg (quota-baton ↔ chatgpt.com): a switch, `upstream_deflate`, default off.**
- quota-baton is not a client imitating Codex. It sits inside the address layer that Codex is pointed at, so this upstream connection is its own. Compressing it is purely a bandwidth and latency choice.
- Deflate is negotiated per connection. If the server declines, the connection simply runs uncompressed, so support can be checked safely (V4).

**Expected gain (R7).** Large Codex inputs are large mostly because of screenshots, which are already compressed.

| Input | Size, raw → zstd | Saved upload at 20 Mbps | at 100 Mbps |
|---|---|---|---|
| p95 | 33 MB → about 22 MB (1.5×) | about 4 s | about 1 s |
| Text-only | 3–4 MB → about 1 MB | about 1 s | under 0.3 s |

**Costs:** zlib state per connection, CPU, and a deflate-capable WebSocket library.

**Decision procedure (M3).** An A/B test with genuine Codex through quota-baton:
- Use a synthetic large test conversation of tens of MB, never the user's real conversations.
- A test switch makes the proxy open a new upstream connection every turn, so every turn sends the full input.
- Alternate deflate on and off on each connection, about 10 times each, on a less important account.
- Measure upload time, time to the first response event (which includes server-side decompression), proxy CPU and memory, and the negotiated extension.
- Enable it only if the time saved on the user's own line is clear and A1 still holds.


**Outcome (M3, 2026-10-13):** tokio-tungstenite 0.28 has no permessage-deflate, so enabling it would need a git fork. The switch stays off, and `true` refuses to start. Expected gain is modest (about 1.5x at p95, mostly screenshots). Revisit only if slow full-input uploads become a measured problem.

<a id="d13"></a>
## D13. Phase 0 test accounts — Accepted (user, 2026-10-13)

Log in to quota-baton **one account at a time**, starting with the main accounts the user already uses:
- **Codex:** `acct-alpha@mail.test`, then `hello.sample-acct@mail.test`. Both are plus plans, and both can spend paid credits.
- **Claude:** `acct-alpha@mail.test`. `hello.sample-acct@mail.test` is added when a second account is needed, for example for the V2 pair.

Before the next login, check that the same account still works in CPA. This guards against an unknown effect of a second login (O10).

Before M5's credit hold exists, the Phase 0 credit guard applies (architecture §16.1): no tests at 80 % or more of any window, and stop at 95 %.

<a id="d14"></a>
## D14. Rate limits and role separation — Accepted (user direction "separate each side's role exactly", 2026-10-14)

**Background.** On the night of 2026-10-14, about 16 Codex mains and their sub-agents shared two ChatGPT Plus accounts through the previous proxy. Many sessions stopped with "exceeded retry limit, last status: 429" and stayed stopped for hours. The root cause is in `<audit>/codex-429-recovery-2026-10-14/원인보고서.md`:
- **Capacity.** Upstream request-rate limits started at 60–72 requests per minute.
- **Fail-fast proxy.** The previous proxy answered 429 within 73 ms during a 0–4 s cooldown.
- **Re-binding cascade.** Sessions moved to the other account and re-sent 150–350k uncached tokens each, which pushed that account over its limit too.
- **Retry burn.** Codex stopped and left `/goal` stalled with no automatic resume. Codex 0.162.1 retries a rate 429 only when the response carries retry advice. The previous proxy's synthesized errors carried a ~4 s advice, so the 5 retries went within seconds. Without advice, the same error ends the turn at once.

**Decision. Each layer owns one thing.**

| Layer | Owns | Never does |
|---|---|---|
| quota-baton (proxy) | Account problems: failover for quota, auth and permission; absorbing short rate limits on the same account (rate hold and pacing, contract C6.3); precise native errors with `retry-after`; spreading sessions across accounts (D15) | Moving a session because of a rate limit **alone** (D15 moves a bounded number only when an account is concentrated and another has room); deciding how many sessions run in total |
| Client (Codex CLI, Claude Code) | Its own in-turn retries, unchanged | — |
| Orchestrator (an agent orchestrator, or `/goal` supervision) | How many sessions run in total (quota-baton spreads them across accounts, D15), and when a stopped session resumes: back off with jitter, resume in the same session (a fork loses the cache), never resume everything at once | Choosing accounts (D4) |

**Assignment of the 429 report's proposals:**
- **A (soft-pin on rate limits)** and **F (`retry-after`):** quota-baton, in C6.3. A rate limit never moves a session and never causes failover, whatever its `Retry-After`.
- **B (admission control):** quota-baton, in its simple form, which is per-account pacing in C6.3. Token buckets on uncached input are not adopted, because the upstream limits are not published and a guessed bucket would either throttle needlessly or not protect at all.
- **C (active-session cap with rotation):** spreading across accounts belongs to quota-baton (D15). The total and the rotation of stopped sessions belong to the orchestrator.
- **D (stall watcher with same-session resume):** the orchestrator.
- **E (account health signals):** quota-baton already covers this with the tray badge, the ledger of every health and user-state change, and its own usage polling (C9). The 401s from the quota-watch script belong to the old setup.

**Limit of absorption.** Under a sustained limit, a Codex HTTP turn survives about 5–6 minutes (C6.3 "Ceiling"). The orchestrator's caps and resume rules must take this into account.

**Review.** Fable independent review, `.sandbox/reviews/D14-rate-hold-review.md`. All five must-fix and six should-fix items were adopted into C6.3 on the same day.

<a id="d15"></a>
## D15. Session spreading and bounded overload rebalance — Accepted (user direction, 2026-10-15)

**User direction (quoted).** "a계정 빈도찼다고 무조건 b계정 연결해주면 캐시문제로 매우 불편함. 다만 이미 a계정에 너무 많은 세션이 몰려있었으면 분산을 위해 다른 계정으로 이관하는 것까지 허용해야 된다고 생각함. 이때 캐시 적중 안 하는 건 손해보다 이득이 크다고 생각. 그러나 이미 잘 분산되어 있을 때는 429 떴다고 다른 계정으로 바꿔주면 안 될 거라고 생각함."

This gives three rules:
- A 429 alone never moves a session.
- When sessions are concentrated on one account, moving some away is allowed despite the cache loss.
- When sessions are already well spread, a 429 moves nothing.

**Background.** D11 packs sessions: every new session goes to the account with the soonest weekly reset until its 5 h window projects 90 %, so with two idle accounts all sessions land on one. D14 made rate limits never move a session and never fail over. Together they left no way to relieve a concentrated account except through the orchestrator.

**Evidence.** The 2026-10-14 data (`원인보고서.md`, `proxy-rate-10min.tsv`, `tokload-10min.tsv`) does not yield a per-account capacity:
- On 10-13 (16:20 and 20:00), one Plus account served 61–70 requests per minute with 37–67 rollouts and no rate 429.
- On 10-14 at 03:10, the same account was limited at 13 requests per minute with 7 rollouts.
- In the two-account phase (01:20–02:40), the load was already split and both accounts were limited.

The upstream limit behaves dynamically. The spread threshold is therefore a heuristic for where D11's packing should stop, tuned from the ledger. It is not a capacity.

**Decision** (contract C7.1):
1. **Prevention.** New sessions go first to accounts with fewer than `spread_threshold` (default 5) active session groups, in D11 order within that set. When every account is full, they go to the lowest `active / spread_threshold`. A full account never refuses.
2. **A bounded cure.** An account counts as overloaded only when all of these hold:
   - rate 429s that reached clients hit 3 distinct groups within 10 min
   - the account is above its threshold
   - another eligible account has room, with an imbalance of at least 2

   Then at most 2 groups per 10 min are marked, cheapest (smallest last request) first. Each marked group moves only at its own next request boundary, and only to an account with room. Marks expire, in-flight work is never touched, and the request that got the 429 is never failed over.
3. **Well spread.** When no account has room, nothing is marked. A 429 then only paces (C6.3).
4. **Cold point.** A cold session on an account at or above its threshold is re-placed. The move is free.
5. **Roles (amends D14).** quota-baton spreads sessions across accounts (prevention and the bounded cure) and publishes `active_sessions` per account. The orchestrator decides the total number of sessions and when stopped sessions resume. quota-baton never queues or refuses a session.
6. **Amends D11.** Item 2 gains a third, bounded move cause: the overload rebalance at a request boundary. Item 3 stands, because D15 never moves sessions for quota.
7. **Errors that are not about accounts** never count. Model capacity ("Selected model is at capacity"), 5xx and 529 are the same on every account.

**Tuning from the ledger.** The inputs are:
- `overload_detected`, including the "well spread, no move" case
- `binding_move{overload}` with the next turn's cache result
- `active_sessions` over time

Later candidates: a per-plan default table, once Codex `plan` shows plan-dependent limits, and a lower `active_window_secs` if the count overstates load.

**Review.** Fable independent review, `.sandbox/reviews/D15-review.md`. All six must-fix and seven should-fix items were adopted the same day.

<a id="d16"></a>
## D16. Subscription OAuth only (Claude Code exception in D42) — Accepted (design owner, 2026-10-17)

**Trigger.** The previous proxy mixed four Claude OAuth credentials with four billable Claude API keys in one pool. When the OAuth credentials were rate-limited, session affinity pinned a large session to an API key, which then failed with `Credit balance is too low`. A diagnostic replay of that session cost USD 64.68.

**Decision.**
1. quota-baton serves only the user's **subscription OAuth accounts** (D5: its own login, or a CPA OAuth import). It never imports or uses API keys, so no silent OAuth-to-API-key fallback can exist. This does not make OAuth usage inherently free: a Codex OAuth account can have separately purchased credits. C5's explicit credit permission and observations apply; the local 99% preventive hold is not an upstream-enforced zero-spend guarantee.
2. If API keys are ever wanted, that is a new user decision. It must then follow the cost-safety policy in the incident note:
   - fallback is off by default
   - API keys live in a separate opt-in route or profile
   - existing OAuth sessions are never migrated to an API key
   - a billing error quarantines the credential without retries across other keys
   - the class and cost are visible before a request is sent
   - tests cover the safe default
3. Points from the note that already hold today:
   - provider-native errors pass through unchanged (C6 rows 2–7, C6.2)
   - bindings are reselected after quota, auth, permission or payment failures (C5, C7)
   - tests and diagnostics use testkit fakes and never replay a real session (AGENTS.md, C13)
4. **Candidate, not yet scheduled:** an admin action and tray item to view one session's binding and drop it (redacted session key). The note's item 6 asks for this; it is useful for operators. Today the binding is dropped only on forced moves, at cold points or by the D15 rebalance.

<a id="d17"></a>
## D17. Retire CPA by adopting its accounts; owned accounts always refresh — Accepted (user direction, 2026-10-18)

**User direction (quoted).** "cpa 계정인수기능도 만들고요(더럽지않은 깔끔한방법으로 가능하면), 애초에 qb에 직접등록한계정도 자동 갱신되도록 해야합니다."

The design was independently reviewed (`.sandbox/reviews/D17-review.md`); all six must-fix items are folded in below.

- **Adoption is per account and runs in the lease-holding core** (`POST /accounts/{id}/adopt`, C11).
  - A linked account is adopted from CPA's file when the file exists and its identity matches.
  - When CPA no longer has the file, it is adopted from a newer CPA backup copy the user points at, or else from quota-baton's stored tokens. D5 already allows this.
  - `id`, bindings, quota history and ledger keys never change, and `cooling(link_stale)` becomes `ready`.
- **`retire-cpa` is a journaled, resumable, reversible sequence** (architecture §6). Its steps, in order:
  1. Disable CPA's tasks.
  2. Stop the CPA process, identified by pid file, path, listener and start time. This happens only outside CPA's own refresh window: `expired - now > lead + 5 min` (Claude 4 h, Codex 24 h), and `last_refresh` older than 60 s.
  3. Do the final read under the lease.
  4. Adopt each account.
  5. Make CPA's credential files unloadable: rename them to `*.json.retired` and add a marker file.
  6. Optionally run a verify-refresh.
  7. Report.

  A torn (unparsable) file after the stop is adopted from the store and is never restored to CPA. `retire-cpa` requires the clients to be wired to quota-baton first, so CPA has no traffic and therefore no 401-triggered refresh.
- **`restore-cpa` reverses it.**
  - It stops quota-baton's refresh for the adopted accounts.
  - It is refused while any of them has `refresh_uncertain=true` or a refresh still active.
  - It writes quota-baton's current token pair into each retired file. This is a read-modify-write that changes only the token and time keys and keeps CPA's timestamp shape.
  - It converts the accounts back to linked, un-retires the files, restores the tasks, and starts CPA through its task. Port 10100 must be free.
  - Accounts adopted without a CPA file stay owned.
- **Retired copies and CPA backups must never be loaded into CPA again** while quota-baton owns the accounts. A rotated refresh token presented twice is a reuse that can revoke the family (R1 §2, R2 §2, the 10-10 incident).
- **2026-12-28 수정.** 사용자가 대화를 멈춘 동안에도 외부에서 쓴 한도를 확인할 수 있도록 일시정지 계정의 사용량을 정기 조회한다(C9). 비활성 계정은 사용량을 조회하지 않는다.
- QB가 직접 등록하거나 인수한 계정은 일시정지·비활성 상태에도 인증을 사전 갱신한다는 기존 결정을 유지한다(D5). 새 대화 받기를 중단해도 기존 대화에는 인증이 필요하므로 계정의 `drain`을 사전 갱신 제외 조건에서 뺀다. 수동 갱신 제한과 `needs_relogin` 처리는 유지한다(C5, C11). 공급자가 이미 취소한 인증은 사전 갱신으로 복구할 수 없다.
- **A manual refresh** (`POST /accounts/{id}/refresh`, `quota-baton accounts refresh <id>`) makes refresh observable. It uses the same gate as refresh-ahead.
- **Applying `retire-cpa` changes CPA's auth directory and stops CPA**, so it is a user decision under D9, taken once per `--apply`.

**Evidence (2026-10-18).**
- The two active plus-plan Codex accounts (cx-413c3b, cx-763c46) were removed from CPA on 10-16 21:11 (CPA log `auth file changed (REMOVE)`).
- Nobody refreshes them, and their stored refresh tokens equal CPA's last state.
- They expire on 10-23 and 10-24, so they must be adopted from the store before 10-22, whenever the full retire ships.

<a id="d18"></a>
## D18. Take over an account from another app's home, with a warning — Accepted (user direction, 2026-10-19)

**User direction (quoted).** "경고하고(원래쪽 로그인된다는) 토큰 가져와서 관리주체 바꾸는 기능도 필요합니다." The first case is `acct-delta@mail.test` (Codex, Pro) in an Orca-managed Codex home.

- **What it does.** quota-baton reads the token pair from another app's home and becomes the account's **sole refresh owner** (`source.kind="takeover"`, owned like `oauth`). Sources:
  - a Codex home with a ChatGPT `auth.json`: `~/.codex`, `~/.codex-acct/*`, Orca `codex-accounts/*/home`;
  - a Claude config dir with `.credentials.json`.

  quota-baton has no Orca-specific code. The user points at a directory.
- **The warning is the point.** After quota-baton's first refresh, the source's stored refresh token is consumed. The source app will fail and must log in again. If it refreshes with the old token first, the reuse can revoke the whole token family (D5 evidence, the 10-10 incident). The command and the tray show the warning and the identity before anything is written:
  - email, plan, provider account id;
  - the source path and the source's `last_refresh` and file mtime;
  - whether a process that owns the home looks alive.

  The user confirms each takeover (`--yes` on the CLI, a confirm dialog in the tray).
- **Guards.**
  - Refuse an unknown owner, an active Orca home, or an initial file changed in the last 120 seconds. An active source blocks Codex and `--keep-source`. For full Claude transfers the user accepts that existing sessions may lose authentication when quota-baton rotates the token immediately (2026-12-14).
  - Re-read the file just before commit. Refuse if its bytes changed after the warning was shown.
  - Refuse an identity that is already in the store, unless `--replace` (same rule as `--replace-linked`). The existing `id`, bindings and history are kept.
  - Refuse API-key auth (D16).
- **Retire the source by default.** After a successful takeover, rename the source file to `<name>.taken-over-by-quota-baton-<date>` so the source app cannot present the consumed token again. It then shows "not logged in" rather than revoking the family. `--keep-source` skips the rename and gets a second, stronger warning. Renaming another app's file is a user decision under D9, made per takeover by the confirmation above.
- **Then verify.** Immediately refresh under the D17 gate. On definitive Claude expiry or invalid grant, another session may have written a replacement. Only a full transfer may retry once with a different refresh token verified against the same account, path, source proof and unchanged target generation. The fresh proof replaces the initial age check for this one retry. Keep both retired files and link the second receipt to the first. An ambiguous result never triggers a retry.
- **Not covered.** Reverse hand-back to the source app. To use the source app again, the user logs in there afresh.

**Evidence (2026-10-19).**
- Orca has no service, scheduled task, Run key or startup entry, and was not running.
- Its homes' `auth.json` were last refreshed when Orca was last used: 09-18, 09-30, 10-11 and 10-12.
- Orca refreshes only while it (or a Codex CLI in that home) runs. A takeover while Orca is closed is therefore safe, provided Orca is not started on that home afterwards. The source rename guarantees this.

<a id="d19"></a>
## D19. Codex credit continuation: permission is not proof of funds — Accepted (design owner ratification, 2026-10-20)

**Context.** During the design pause (10-19) the implementer rewrote the C5 and C7 credit rules. No brief or decision covered it, but it followed the user's R4 and tray v2 direction: "유료 크레딧 사용 허용" means a Codex account keeps serving from credits once its subscription window is spent. A Sol max independent review covered it (`.sandbox/reviews/credits-logic-20261019/sol-max-final.md`). The design owner reviewed it on 10-20 (`.sandbox/reviews/pause-merges-review-2026-10-20.md`, MUST-FIX 2) and ratifies it as written in C5 ("Codex credit entitlement and subscription observations") and C7 ("Unusable stays narrow").

- **Permission and funds are separate.** `allow_credits` is the user's permission. Available credits need evidence: unlimited, `has_credits=true` or a positive balance, with no explicit absence. Alternatively, a successful paid response proves entitlement for the life of the process.
- **No subscription-only cooling with permitted credits.** A permitted Codex account with credits available is not cooled only because a subscription window reached 100 % or a usage snapshot reports `limit_reached=true`. The design owner corrected this snapshot-only rule after the 2026-10-21 outage (R12.9 Update 2, hotfix `77ba7f8`): the flag alone must not create a hard hold. An actual upstream request quota rejection, rejected status, and auth or payment holds still apply.
- **Real rejections are not undone by settings.** A hold caused by an actual upstream quota rejection is non-releasable (`quota_credit_releasable=false`). Turning credits on releases only holds that came from observations. This keeps a credit toggle from re-sending traffic into a real rejection.
- **Display needs proof.** "유료 크레딧 사용 중" is shown only after a successful paid response, never from a poll or a capability flag. Proof is not restored after a restart.
- **The 99 % preventive hold** applies only to credit-capable accounts with permission off.

**Follow-ups.** Record `quota_credit_releasable` in AccountView and the account file format (C11, C12).

<a id="d20"></a>
## D20. Routing policies kept, default rebalance; no herding onto accounts with weak usage evidence — Accepted (user direction, 2026-10-20)

[D37](#d37) sets the target optimization preference. D20 remains the implemented movement policy.

**User direction (quoted).** "기본값은 분산허용입니다 (사용량예측기능이 이미 있다면 분산허용이 올바릅니다). 다만 사용한지 얼마안된계정, 막 사용한계정의 사용량예측이 제대로안될 때 사용량이 적다는이유로 한계정에 여러세션이 몰리는문제를 회피하는 분명한 방법을 적용해주세요."

**1. Routing policies.** Keep the `impl/cache-routing` surface: `strict` / `recover` / `rebalance` per project and per root session, plus the admin API and the CLI. This supersedes the D11 §4 rule that drain is the only manual placement setting. The default is `rebalance`. A user who sets no policy MUST get exactly the D15/C7.1 behaviour, including the review fixes below.

**2. Anti-herding.** The problem: usage observations lag behind placements. An account that was just added, just reset or just observed low looks emptiest, so a burst of new sessions all land on it before any observation shows their cost.
- **Placement.** A placement is one of two things:
  - a new session group bound by C7 steps 3–6;
  - a group moved onto the account by C7.1 or by the cold-point rule.

  Steps 1–2, restored bindings and in-place retries are not placements.
- **As-of time.** An observation's as-of time depends on its source:
  - for response headers and WebSocket rate-limit events, the send time of the request that produced it;
  - for a poll, the time the poll started.

  An observation is newer than a placement when its as-of time is after the placement in the account's monotonic sequence. The same instant is not newer.
- **Placement charge.** Each placement adds `placement_allowance_pct` (default 2 points) to that account's projected usage on every gating window. It adds on top of the in-flight allowance.
  - The charge for a window stays until an observation of that window newer than the placement arrives. A response to a request sent before the placement never clears it.
  - The charge is used only for placement, like the in-flight allowance (C7). It never cools an account and never moves a bound session. The cold-point gate check (C7) uses projected usage without the charge.
- **Confidence cap.** An account's usage evidence is **weak** when any gating window has:
  - no observation yet;
  - an observation older than the account's latest placement (an account that has just been used);
  - or a passed `reset_at` with no new observation.

  An account is **capped** when two things hold:
  - its evidence is weak;
  - `placed_since_obs` is at least `weak_evidence_new_sessions` (default 1). `placed_since_obs` counts the placements newer than the oldest observation among the account's gating windows. While a window has no observation, every placement counts.

  Where the cap acts:
  - It applies in C7 step 4 (both branches), in step 5 and in the C7.1 move.
  - It applies after the room partition and the pacing skip. Room (C7.1) is decided before the cap.
  - Uncapped candidates come first, in the C7 order. When every candidate in the set is capped, order them by the fewest `placed_since_obs`, then by the C7 order.
  - A capped account is never a refusal.
- **Fresh evidence soon.** 120 s after any placement, check whether every gating window of the account has an observation newer than that placement. If not, run one usage poll for that account.
  - This poll has its own budget: one per account per 5 min, independent of `poll_min_interval_secs`.
  - It respects the poll backoff and the C9 exclusions.
  - Polls stay read-only GETs with honest headers (C9, C10).
- **Ledger.** `placement` records carry `evidence: fresh|weak`, `capped`, `placed_since_obs` and the charge applied. The triggered poll logs `poll{reason: placement_evidence}`. Together they measure herding and the poll cost.
- **Config keys** (C12): `placement_allowance_pct = 2`, `weak_evidence_new_sessions = 1`, `placement_poll_after_secs = 120`, `placement_poll_min_interval_secs = 300`. The counters, `last_placement_at` and the poll budget live in memory, like the C7.1 marks, and are not exported on takeover.
- **Limits** (from the review `.sandbox/reviews/D20-anti-herding-check-fable.md`):
  - The charge reorders only accounts that are tied on both resets. It mainly matters at the gate.
  - A busy account that is first in the C7 order refreshes its evidence on every response, so it keeps taking sessions up to `spread_threshold`. That is D11 plus D15, and D20 does not change it.
  - The cap bounds a burst: within one observation cycle no account is more than one placement ahead of another.

**3. Review fixes the design owner decided (no user input needed).** References are to `.sandbox/reviews/cache-routing-review-fable-2026-10-20.md` §2.
- **M5, D15 cure for idle targets.** Drop the requirement of a committed success within 300 s. A rebalance target needs eligibility, the gate, room, and C7 non-stale observations. A target with weak evidence takes at most one moved group (§2) until it is observed. If every target with room is capped, the group stays and keeps its mark.
- **M6, rate-hold expiry.** Keep D14 and C6.3: when the 60 s rate hold expires, send once. A locally synthesized 429 is not adopted (C7: projections never synthesize a 429). Local hold expiries do not count toward the C7.1 overload trigger.
- **Churn guards.** The dwell, revisit, group, provider and cost guards are kept as defaults for **discretionary** moves only (rebalance and cold point). Forced moves (C5 ineligibility) are never blocked or budgeted (M3).
- **Availability.** Policy-file failures deny dispatch only to `strict` sessions (M1, M2).

### D20 §4. Merge-review rulings (design owner, 2026-10-20)

These come from the R8 B/C merge review (`.sandbox/reviews/R8-BC-merge-review-2026-10-20.md`).
- **F1, rate-hold expiry everywhere.** "Send once" (D14, C6.3) applies to every hold that ends a request's wait: the initial admission, HTTP retries and WebSocket resends or redials. Restore the dev tests by name and body. C6.3 keeps its dev wording.
- **F2, the destination-quiet guard is removed.** The D20 §2 cap does the same job better: a weak target takes one group until it is observed. A veto by any remaining discretionary guard keeps the overload mark and never converts it to a forced move.
- **F4, deadlines ratified.**
  - **The 300 s pre-commit deadline (504) is ratified.** It stays under Claude Code's 600 s client timeout, and it applies only before response headers.
  - **The 10 s WebSocket envelope is ratified.** It includes refresh and dial, and stays under Codex's 15 s connect timeout.
- **F6, narrowings ratified.**
  - **Cold-point targets.** A cold-point move needs a target that passes the gate, has room and has known quota. The move is discretionary; when no such target exists, the session stays.
  - **Room.** Pending mark reservations count against room.
- **Forced moves are placements.** A group moved off an ineligible account (C5) is a placement on its new account. It takes the charge, and target choice applies the cap. The cap is never a refusal, so a forced move always proceeds when any eligible account exists.
- **Polls.** When the placement-poll budget refuses a poll, the regular poll schedule still runs.
- **Config bounds.** A value outside its bounds logs a `core_warning` and is clamped. It never refuses startup. Unknown keys are ignored with a warning, in every table.

<a id="d21"></a>
## D21. codex-qb keeps a separate Codex home; existing sessions are brought in by hardlink import, automatically on resume — Accepted (user direction, 2026-10-21)

**User direction (quoted).** "기존폴더에서 찾아 자동으로 가져온뒤 여는 기능을 넣죠. 복사도 안하고요". Before that the user had asked whether codex-qb can share conversations with the normal `codex` at all.

**Problem.** `codex-qb` runs Codex with `CODEX_HOME=~/.codex-acct/qb` (R3). That home holds the qb base URL and an API-key auth.json carrying the qb client key. Codex keeps settings, login, rollouts, thread state and goals in one home, so sessions started with `codex`, `codex-mz` and the like are invisible to `codex-qb`. `claude-qb` has no such problem: Claude Code accepts `--settings` per process, so it shares `~/.claude` (R3).

**Options studied** (`.sandbox/research/codex-shared-home-qb.md`, a Codex 0.163 source read with file:line citations):

1. **Shared home with a custom provider id (`qb`).**
   - **How it would work.** The process uses `-c model_provider=qb` with `model_providers.qb.env_key` holding the client key. Auth works per process, and the home's auth.json stays untouched.
   - **Rejected.** Codex records the active provider on a thread when it resumes it.
     - **Provider flip.** A thread resumed once in codex-qb becomes provider `qb`. The normal `codex` then hides it from its picker and fails to resume it by UUID ("Model provider `qb` not found").
     - **Split picker.** codex-qb's picker shows only threads whose provider is `qb`.
   - **Other costs.** The approach also depends on Codex internals: the `name=="OpenAI"` behaviour switches, request compression and the picker filter. Those can change in any Codex release.
2. **Shared home keeping the provider id `openai`.**
   - **Rejected.** The TUI has no per-process API-key override (`CODEX_API_KEY` is honoured by `exec` only), and built-in provider ids cannot be redefined.
   - **What it would cost.** It would mean sending the home's ChatGPT token to qb, routing ChatGPT-only request paths through qb, and changing qb's client-auth contract (C3, C11).
3. **Separate home plus import (chosen).**
   - **Why it works.** The qb home already uses the built-in `openai` provider, with `openai_base_url` and API-key auth. An imported thread therefore keeps provider `openai`.
   - **Hardlinks, no copies.** The rollout files are hardlinked, so the import copies nothing and costs no disk space. Appends made in either home are visible in both.
   - **Two-way.** The session can go back to `codex-mz resume <id>`.
   - **Import contents.** Only the thread metadata rows and the goal row are copied into the qb home's databases (R9).

**Decision.**
- **No copies.** `codex-qb` keeps its separate home. Rollouts are never copied; they are hardlinked. A cross-volume source is refused rather than copied.
- **Auto-import.** `codex-qb resume <uuid>` imports a thread that is missing from the qb home before it starts Codex. It searches `~/.codex`, `~/.codex-acct/*` and Orca homes, prints one Korean line naming the source home, and refuses a live session with the reason.
- **Manual and bulk import.** `quota-baton sessions import` supports both, with a dry run by default, a journal and `unimport`.
- **Provider check.** A thread whose provider is not `openai` is refused.

**Concurrency findings** (`.sandbox/research/codex-session-concurrency.md`, read from the Codex 0.162.1 source; the 0.163 binary contains the same lock names and error string):
- **The lock is a file inside the home.** Codex refuses a second writer only within one home: it holds an OS lock on `<home>/thread-writer-locks/<id>.lock`. A second resume in the same home gets "already has an active writer" and drops to a read-only view. The rollout file itself is never locked; it is opened with full sharing.
- **No guard across homes.** Two processes in different homes that share a hardlinked rollout both append silently. Their line counters collide, and Codex drops the losing writer's turns from history without any warning. **One writer at a time is therefore a hard rule.**
- **Some paths split the hardlink.** Each writes a new file or renames one in one home only, so the homes diverge:
  - revert/backtrack (on by default);
  - cold compression to `.zst`;
  - `migrate-rollouts`;
  - archive and delete.

**Rules that follow (R9).**
- **Before every import and every `codex-qb resume`, check that no process is writing the session.**
  - **Rollout probe:** open the rollout for read with write sharing denied. A sharing violation means a live writer. This works through hardlinks.
  - **Lock probe:** try Codex's thread lock in every home where the thread exists.
  - Command lines and recent writes are hints only.
- **Before reusing an imported session, run a divergence check.** Both names must have the same file id, both homes' `rollout_path` filenames must match, and no `.zst` file may exist beside the rollout. On divergence, refuse and explain; never merge files.
- **What to link and what not to.** Link every file of a paginated thread. Never hardlink sqlite files or `session_index`. Do not copy `thread_history_1` rows; the target rebuilds them.
- **Remaining gap.** Opening a qb session from an old command while qb is running it is not caught by qb. That is the old command's own launch, which qb does not wrap. Possible fix: point every home's `thread-writer-locks` at one shared directory, so Codex's own guard covers all homes. That changes the user's existing homes, so it needs a synthetic test first and then the user's approval.

**Do not revisit without new evidence.** The shared-home options above were rejected on source evidence (Codex 0.163). Re-open them only if a Codex release lets resume keep a thread's provider, or adds a per-process auth override for the TUI.

### D21 amendment: move, not share (user direction, 2026-10-21)

**User direction.** The user asked: "codex-qb로 지정한 세션(codex꺼든 orca꺼든 codex-mz꺼든 codex-ax꺼든... 범용적으로) 재개하기 (재개하는 과정에서 처리 필요한 문제들 e.g. 마이그레이션 후 검사 후 문제없으면 기존것 삭제 등. 일괄 처리)". The day's manual migrations removed the source copy once the session opened in its new home, and the user confirmed that is the wanted behaviour.

**Change.** Import is a **move** by default:
1. **Import.** Hardlink the rollout files and copy the rows, exactly as in D21.
2. **Verify.** Run all of these checks:
   - the target and source names share the same file id;
   - the target thread row points at the target path;
   - the goal row matches;
   - the divergence check passes;
   - no live writer exists.
3. **Remove the source.** On success, remove the session's own rollout name or names from the source home, its `threads` row and its `thread_goals` row. Do not remove fork ancestors: other threads in the source home may still fork from them, and the extra links cost no space. Do not edit `session_index`, which is append-only.

**Why.** After the move only one home can open the session. This closes the cross-home double-writer gap described in the concurrency findings, without changing the user's existing homes. The journal still allows `unimport`, which re-links the source name and restores its rows while the file exists.

**Two-way sharing** remains available with `--keep-source`, together with the warnings above.

### D21 panel: move is the default, confirmed (independent panel, 2026-10-21)

**Mandate.** The user asked the design session to decide between move and share through independent review by Opus max and Astra max (gpt-6-astra, max). The user then challenged the argument that sharing relies on a promise never to open a session twice: Codex's own lock could enforce that if every home shared one lock directory.

**Evidence.** All files are in `.sandbox/reviews/d21-move-vs-share/`:
- `sheet.md` is the blind sheet.
- `answer-opus.md` and `answer-astra.md` are the round-1 answers. `answer-opus.md` also contains the revision after the shared-lock input. `answer-astra-r2.md` is Astra's round 2.
- `lock-experiment.md` is the real Codex 0.163 run with two temp homes and one hardlinked rollout:
  - With separate lock directories, **both homes opened the session**, giving two live writers.
  - With both homes' `thread-writer-locks` junctioned to one directory, the **second open was refused** by Codex itself ("This conversation is open in another app").
  - A first run was invalid, because the herdr codex shim overrides `CODEX_HOME` from its session map. Experiments must call the native binary.

**Outcome.** Both panelists chose **A, move**, in both rounds. Both accepted the user's point: a shared lock directory makes concurrent opens safe, and the "user promise" objection is withdrawn. The deciding reason changed to **sequential consistency**, which no lock provides:
- **Backtrack splits the hardlink.** A backtrack in one home replaces that home's rollout. A later launch from another home then resumes the obsolete file, and the lock is free by then.
- **Separate databases go stale.** Goal and thread rows live in per-home databases. Q cannot share the state database (provider id, D21), and qb never sees launches from the account homes.
- **No shared meaning for archive and delete.** These operations act on one home's names only.

Moving keeps a single authoritative home. The shared lock directory is useful only as **optional hardening during the move's commit window**. It is not adopted now: it changes the user's existing homes, and Codex's per-home managed app-server daemons hold the lock directory open.

**Guarantees R9 must meet.** These merge Opus G1–G11 and Astra's seven acceptance criteria:
1. **Single owner.** After any operation or recovery, exactly one home holds the session's rows. Any other name is a fork-ancestor link with no row.
2. **Inventory first.** Check every known home (the default home, `.codex-acct/*`, Orca) for the id. Refuse conflicting versions: different file ids with different content, or different goal state. List the homes in the refusal. Never pick by timestamp, and never merge.
3. **Never nameless.** Link before unlink. A journal rolls forward or back after a crash at any step. At every interruption point, at most one ordinarily writable location exists.
4. **Exclusion through commit.** Probe first (a deny-write open, then the lock probe in every home). Then hold Codex's thread lock in the source home and in Q until commit.
5. **Verify, then remove.** Before removing the source, all of these must hold: the same file id, the target row pointing at the target path, the goal row matching, no divergence and no writer. If any fails, abort with the source untouched.
6. **Ancestors kept.** A rollout other threads fork from keeps its name in the source home.
7. **Stale paths fail closed.** After a move, resuming in the old home modifies nothing.
8. **Return.** The return command moves Q's **current** rollout and goal state back to an account home under the same rules, and writes nothing from an old snapshot. It works with the proxy stopped.
9. **Bulk.** Each session moves atomically. Live and divergent sessions are skipped and listed. A re-run recognises sessions already committed and sessions still pending.
10. **Safe databases.** Use transactions with a busy timeout. Never replace a database file. Only append to `session_index`. Run `integrity_check` in tests.
11. **Auto-resume follows ownership.** The herdr session map (`%APPDATA%\herdr\session-homes.json`) is updated under the same journal and points at Q after a move. An interrupted move never resumes a fresh session.
12. **Disk.** Hardlinks only. A move that cannot hardlink is refused.

### D21 amendment: a move needs a typed confirmation (user direction, 2026-10-21)

User: "이동은 강제로 시키는 게 아니라 터미널로 사람이 실수 안 하게끔 입력받을거죠? (e.g. move라고 친다거나)".

- **The resume launcher asks before it moves anything.** When `codex-qb resume <id>` finds the session only in another home, it shows what would happen, in Korean:
  - the source home;
  - the rollout size;
  - the goal status;
  - the fork ancestors that stay in the source home;
  - that the session will be removed from the source home;
  - the return command.

  It then asks the user to **type `move`**. Any other input cancels and changes nothing. The launcher may also offer `share` (the `--keep-source` mode), with its warning.
- **No terminal, no move.** Without an interactive terminal it refuses and prints the manual command. It never moves silently.
- **Manual and bulk commands follow the same rule.** `quota-baton sessions import ... --apply` and the return command ask for the same typed word. A bulk run shows one table and one typed confirmation for the whole batch. `--yes` skips the prompt for scripted use only; the launcher never passes it.

### D21 panel 2: guarantees against raw native Codex runs (2026-10-21)

**Question.** The R9 feasibility study (`.sandbox/research/R9-panel-feasibility.md`) found two counterexamples with the real Codex 0.163 binary:
1. A moved root S whose source name is kept for a child T is resumed by raw `codex resume S` in the source home. Codex rebuilds S's row and appends to the shared file.
2. If the importer is killed while both homes have public names, its locks are released and raw resumes succeed in both homes.

**Panel.** Sheet and answers are in `.sandbox/reviews/d21-raw-scope/`. Opus max ran via claude-qb and Astra max via codex-qb. In round 1 they disagreed: Opus chose an amended C, Astra chose A with staging as defence. Per the user's rule, each was sent the other's answer in its own session. In round 2 they **converged**: Astra adopted refusal of moves with descendants, and Opus adopted Astra's precise contract and boundaries.

**Decision (consensus).**
- **Staging protocol.**
  - Link into a non-discoverable staging path in Q (Codex discovers only `sessions/` and `archived_sessions/`).
  - Verify. Then remove **every** discoverable alias of S in the source home: the names first, the rows second. Then publish S into Q. Ancestors are published before S, and the multiplexer map is updated at the commit point.
  - Before removing a name, open the file through it with sharing denied and delete it through that handle. A sharing violation means another process holds the file, so wait or refuse.
  - Never remove a file's last name. Refuse when the hardlink count exceeds the names found in the source home, Q and staging.
- **Descendants block the move by default.** Find descendants (forks and history-base children, transitively) by reading rollout headers, not sqlite rows, and refuse in Korean if any exist. Moving a whole family is deferred; it needs its own protocol and its own decision. Late forks are tested. If one cannot be excluded, it must fail closed and `qb doctor` must report it.
- **A Q-side ancestor alias that already exists is refused.** S may already have a discoverable name in Q because it is an ancestor of an earlier move. The move is then refused with an explanation, and no exception is made.
- **Contract wording.**
  - **G1** holds at successful completion and at completed recovery.
  - **G3** holds continuously, including the interval between a crash and recovery. While a journal is open, every managed entry point refuses its ids or runs recovery first, even after the OS locks are released.
  - Recovery after the commit point only rolls forward; rollback and undo go through staging.
  - If recovery finds conflicting rows, appends the journal did not record, or unknown names, it keeps the evidence, makes no destructive change and does not report success.
- **G7** is reworded to: a resume of a moved id in the old home leaves the moved rollout and rows unchanged. Auxiliary files created by native startup are allowed, and a plain raw startup need not fail.
- **Managed enforcement must cover every resume path:** explicit resume, `--last`, the session picker, automatic resume and the per-home daemon. If ancestor-only ids cannot be blocked on one of these paths, refuse the affected moves.
- **Raw-native claims are evidence-bound.** For moved threads, qb claims protection against raw native runs only for scenarios that pass the protection tests on the pinned Codex version (Opus R1–R3b and R10–R12 in `answer-opus-r2.md`). Counterexamples 1 and 2 must pass as **protection** tests. The raw resume of a Q-side ancestor, and the stale-path case if R3b fails, are documented boundaries reproduced as **boundary** tests.
- **Version gate (superseded by the automatic compatibility amendment below).** Moves were disabled on a native Codex version that had not passed the suite.
- **`qb doctor`.** It detects rows in the wrong home, staging files with no journal, unreferenced Q ancestors and descendants that were missed. It recognises intentional ancestor aliases, so completed moves are not flagged.

### D21 amendment: automatic session compatibility (user direction, 2026-11-05)

Compatible Codex updates must not require a manually maintained version allowlist. Keep the historical 0.163.0 suite evidence, and qualify other installed versions with a bounded, offline native probe before offering an import, share, bulk move or return. The probe uses synthetic private homes and a loopback Responses server with a fake credential. It exercises native session creation, the real metadata adapter, private staging, target resume with physical identity and history-prefix preservation, and stale source resume/last/fork without changing the moved conversation. Actual operations retain all schema, dependency, journal and exclusive-file checks. Unknown database generations must not be treated as absent metadata.

Reuse only successful probes, bound to probe revision, platform, reported version and executable contents (including the actual native npm binary, not just its shim). Unknown executable layouts are probed without persistent caching. Publish a pass only after cleanup; never cache a negative or incomplete probe. A failed inspection is reported as unconfirmed compatibility, not proof that the Codex release is incompatible.

This is observed compatibility for the managed move path. It does not extend the historical raw-native picker, daemon, ancestor or stale-path guarantees beyond their recorded acceptance evidence. No finite runtime probe guarantees every future native behavior; per-operation checks remain mandatory.

<a id="d22"></a>
## D22. The account is chosen at codex-qb launch, and the model catalog is that account's (resolves O13) — Accepted (user direction plus panel, 2026-10-21)

**User direction (quoted).**
- "1번으로하면 모델 변경시 계정변경으로 캐시가 깨질수있지 않나".
- "애초에 codex-qb 실행 시 계정이 결정되고 그 계정에따라 models이 보일순 없는건가".
- From the dashboard design tab: "세션 시작할 때 원하는 계정으로 시작가능하게 … 모델을 지정해서 시작하면 그 모델을 지원하는 최적계정으로 연결".

**Trigger.** `/daybreak` in codex-qb reported "not available for this account". Codex enables it only when its model catalog contains a daybreak model (`tui/src/chatwidget/slash_dispatch.rs:192-204`). qb passed `/models` through one account, acct-d, which lacks it.

**Panel.** Files are in `.sandbox/reviews/o13-launch-account/`. Opus max (via claude-qb) and Astra max (via codex-qb) each answered twice, after exchanging answers.
- Opus held A′: a union catalog with (session, model) bindings and affinity.
- Astra held B: a launch-scoped account.

Both agreed on these points:
- one authoritative binding store;
- `/models` never places or moves anything;
- entitlement maps;
- an explanation before an avoidable unsupported-model request;
- initial placement uses the **effective** startup model;
- concurrency tests.

The disagreement narrowed to two facts, which settle it:
1. **B's catalog isolation holds.** Codex's model cache is keyed by a provider/auth identity that **includes the catalog URL** (`model-provider/src/models_identity_tests.rs` `cache_identity_tracks_catalog_url`, `models-manager/src/cache.rs`). A per-launch base URL therefore never shows another launch's cached catalog. This was Opus's main objection to B, and Opus said B is acceptable if isolation holds.
2. **Cross-account hops are not free.** Evidence V2 (D10, 2026-10-13): encrypted reasoning items made on one account are silently ignored on another, so a move drops earlier hidden reasoning. Opus's own condition was G10, "no stripping, and portability holds". That fails, so his rule falls back to `consent`, which behaves like B. It also matches the user's account-first priority.

**Decision: B, with Opus's corrections.**
- **Launch token.** `codex-qb` obtains a launch token from qb and passes `-c openai_base_url=http://127.0.0.1:<port>/l/<token>/v1`. The token is a routing handle: local client-key authentication still applies, the token is unpredictable, it is redacted from logs, and it expires when idle. The launcher also passes a per-launch `model_catalog_url` if `openai_base_url` alone does not change the cache identity. The source test proves this for `model_catalog_url`, and `cache_identity_tracks_provider_routing…` suggests the base URL counts as well. Release gate: Astra's alternation test (launch on A, then B, then A again, with warm caches and concurrent launches) checks the picker contents and `/daybreak` with the real 0.163 binary.
- **Placement at launch.** Among usable accounts that support the effective startup model (`-m`, else the configured default), choose with the normal C7 and D20 rules. `--account <name>` is a preference inside that set. On `resume <id>`, the existing binding wins.
- **Catalog.** `/models` through a token returns the catalog of the account the session is bound to. qb keeps per-account entitlement maps, refreshed periodically and on "model not supported" responses.
- **Model switches.** Advertised models always route to the bound account. A manually entered model the account lacks gets a clear explanation without an upstream request. Account shopping is never triggered implicitly.
- **Forced moves** (account unusable). Move by current-model compatibility, preferring destinations that support the whole advertised catalog. A later pick that the new account lacks gets the same explanation. Never break a working session to keep the menu accurate.
- **Resume with an explicit `-m` the binding lacks.** It is not refused outright: qb explains, and `--account <name>` or `--move-for-model` is the user's explicit consent to move the session.
- **Unknown or expired tokens** fail explicitly only where the token is needed: `/models` and placing a new session. Requests that carry a bound session key route by the binding.
- **Gap logging.** Every placement and move made for a model choice is logged and shown in the panel.
- **Not chosen:** a union catalog, and routing each request by model.

<a id="d23"></a>
## D23. Image generation through qb: a separate image home Qi with a custom provider, and qb relays the images routes — Accepted (user direction plus panel, 2026-10-21)

**User direction.** "codex-qb에는 이미지 도구가 없습니다 → 이건 우리가 빨리 지원하고 (모델 지정처럼 이미지젠 지정 시 지원하는 계정으로 잡아주도록)". Any imagegen model is fine (gpt-image-2).

**Facts.** The evidence is in `.sandbox/research/codex-image-tool-qb.md` plus a live tool listing. Codex exposes `image_gen__imagegen` only when one of two conditions holds:
- ChatGPT login together with `requires_openai_auth=true`;
- a provider with `requires_openai_auth=false` and a non-empty `x-openai-actor-authorization` header.

Built-in provider ids cannot be redefined. The tool POSTs to `<base>/images/generations|edits` with `gpt-image-2`, and qb relays neither route today.

**Panel.** Files are in `.sandbox/reviews/qb-imagegen/`. Opus max (via claude-qb) and Astra max (via codex-qb) **agreed in round 1**: option C. Both rejected synthetic ChatGPT auth (B), because it forges plan claims and risks refresh calls against the irreplaceable account.

**Decision.**
- **The Qi home.** `codex-qb --images [resume <id>]` runs in a separate home Qi. `wire` generates Qi's config from Q's config plus one provider block, so the two cannot drift. The block (`model_provider="qb"`) contains:
  - `base_url` set to qb;
  - `env_key` set to the client key;
  - `requires_openai_auth=false`;
  - `http_headers.x-openai-actor-authorization="qb-local"`, a local compatibility sentinel, honestly described as such;
  - `wire_api="responses"`, `supports_websockets`, `name="OpenAI"`, and remote compaction as in the shared-home study.
- **The default Q stays on the built-in `openai` provider.** Ordinary sessions are unaffected.
- **qb relays `/v1/images/generations` and `/v1/images/edits`** to the selected account's `…/backend-api/codex/images/*`.
  - Bodies are relayed byte for byte (multipart included).
  - `x-openai-actor-authorization` is stripped in every letter case and every duplicate, and the local client key never goes upstream. The sentinel never authorizes access to qb; the client key still does.
  - Upstream authentication is the selected account's real token.
- **Image account selection.**
  - Only non-Free accounts that are not marked image-exhausted are eligible. The session's bound account is preferred.
  - On an image 429 or quota error, that account is marked image-exhausted until its reset and each other eligible account is tried once.
  - Image traffic never changes the session's binding for responses.
  - Edits that reference a server-side image stay on the account that produced it.
  - A 401 or 403 on an image route only marks the account image-incapable. It **never** deletes, rotates or force-refreshes a token (acct-d has one irreplaceable login).
- **Provider-id round trip.**
  - Moving a thread into Qi sets the copied row's provider to `qb`; moving it out sets the destination's provider (`openai`). The R9 mover gains a destination-provider rule, and an unknown provider aborts the move with the id named.
  - Live test: verify on the real 0.163 binary whether resume reads the provider from rows only, or also from the rollout's session meta or turn context.
  - **Rows only:** keep hardlinks.
  - **Rollout too:** stop and return to the design session. Copying would reopen D21's "never copy", and that needs its own decision.
- **Failure messages** distinguish no eligible image account, bound account unavailable, auth rejected, quota exhausted, endpoint unsupported, and transport errors. Each says whether it was generation or editing, and they are OpenAI-shaped so the Codex tool result shows them.
- **Acceptance gates.**
  - One real generation and one real edit through qb. They cost a little image quota, which is acceptable.
  - The tool is listed in Qi.
  - The full round trip account → Qi → account → Q → Qi → account, with a turn at each stop.
  - Header-strip capture tests.
  - An upgrade canary: on a Codex version change, the launcher checks that Qi still lists `image_gen__imagegen` and points to `codex-mz` if it does not.

### D23 amendment: ship new Qi sessions first; probe the resume path (design owner, 2026-10-21)

**R12 hit the D23 stop** (`.sandbox/reports/R12.md`, checkpoint impl/r12 d58e630). Resuming an existing thread in Qi with native Codex 0.163 rewrote the thread's database provider from `qb` back to `openai`, taking it from the rollout. The next request then carried no actor header and offered no image tool. No rollout was copied or rewritten.

New Qi sessions passed a real built-in image generation and a local PNG edit through a spawned synthetic core.

**Rulings.**
1. **Ship new Qi sessions now.**
   - `codex-qb --images` starts a **new** session in Qi with the image tool.
   - `codex-qb --images resume <id>` and moving into Qi are **disabled**. They print, in Korean: "기존 대화는 이미지 모드로 옮길 수 없습니다. 새 이미지 세션을 여세요".
   - This needs the full gate and the real-profile `launch-client --check`, then a merge. The design session installs it and runs one live generation.
2. **Probe authorized**, bounded and synthetic. In temp homes, using the native binary against a fake upstream, test whether `codex -c model_provider=qb resume <id>` (and/or `-c model_providers.qb…` supplied on the command line) keeps provider `qb` for a resumed thread and exposes the image tool. Report the result.
   - **If it works:** re-enable resume and move into Qi through the launcher, with that override, under all D21 guarantees.
   - **If it does not:** existing sessions stay out of Qi.
3. **Copying stays prohibited** (D21).

<a id="d24"></a>
## D24. Per-account burn rate and projected exhaustion, display only; the dashboard window uses the tray icon — Accepted (user direction, 2026-10-22)

**User direction.** "계정별 소진속도랑(시간기준을 어떻게할지가 중요) 예상소진까지 걸리는 시간, 예상소진시각 등을 알수있으면 좋겠네요" and "대시보드창의 아이콘도 트레이아이콘처럼 일관성있게".

**Facts.**
- Providers report usage per window (5h, 7d; Codex gives `used_percent` with `limit_window_seconds` and a reset time). Inside one window the value only rises, then falls at the reset.
- Codex reports whole percents, so a short span can show no change even under load. Polls run at most every 5 min per account (`poll_min_interval_secs = 300`); response headers add samples between polls.
- `routing/forecast.rs` is an opt-in shadow diagnostic with a 15-min horizon. It is never shown and never used for placement.
- The dashboard window class registers no icon, so Windows shows its default. The tray icon is drawn in code (`tray_icon/win_icon.rs`).

**Decision: the time basis.**
1. **Wall-clock time, not active time.** A window resets on the clock, so exhaustion has to be predicted in clock time. Idle minutes inside the measuring span correctly lower the rate.
2. **The recent rate** is the change in used percent over the **last 30 minutes** of wall-clock time, divided by 30 minutes. The start value is the sample at or interpolated just before now − 30 min.
   - 30 minutes is 10% of a 5h window and covers at least 6 polls.
   - Shorter spans are dominated by the whole-percent steps. Longer spans react too slowly when qb moves sessions between accounts.
   - Inside the first 30 minutes of a window the span starts at the first sample. On restart, recover recent display samples from the private, atomically replaced `state/usage-forecast-v1.json` checkpoint. The existing writer saves changes once per minute and flushes before handover or shutdown. Missing, invalid or expired samples start cold. This cache never establishes paid serving or routing eligibility. It needs at least 10 minutes and a change of at least 2 steps; until then the value is "측정 중".
3. **The window average** is used percent divided by the time elapsed since the window started (reset time − window length). It needs no history.
4. **Which basis gives the projection.**
   - **5h windows** project with the recent rate. The window average is a fallback only while the recent rate is unavailable.
   - **7d windows** project with the window average. Extrapolating 30 minutes of work over days ignores nights and idle days. The recent-rate projection is shown beside it as a second figure ("지금 속도면").
5. **Low confidence.** When the number of sessions bound to the account changed inside the measuring span, the estimate is marked as changing. That happens when qb placed sessions on the account or moved them away.

**Decision: outputs.** For each account and window:
- the rate in %/h;
- the time to exhaustion;
- the projected exhaustion clock time in local time (with the date when it is not today).

When the projection falls at or after the reset, it shows "초기화 전 소진 없음" with the reset time. An exhausted window shows "소진됨" with the reset time. Per account, the window that runs out first is named. For accounts serving from permitted credits, the line says that service continues on credits after exhaustion. If the credit balance is observed over time, the same method gives a credit burn rate and a projected credit exhaustion time.

**Boundaries.**
- **Display only.** Placement, health and D20 anti-herding are unchanged; feeding these numbers into routing would need its own decision.
- The numbers are estimates, labelled as such, never promises.
- They are computed once in qb-core and exposed through the existing status API, so the dashboard and CLI show the same values.

**Decision: icon.**
- The dashboard window uses the same generated icon as the tray for its title bar, taskbar and Alt-Tab (big and small sizes). It follows the theme and the current state badge, and is updated when the tray icon changes.
- Both executables embed an `.ico` resource made by the same pixel generator, so Explorer and shortcuts show the same glyph. A test checks that the embedded icon matches the generator.

**Order.** R13, right after R11 lands. The frozen dashboard-polish backlog stays frozen apart from these two user-directed items.

<a id="d25"></a>
## D25. Hold instead of moving when the limit resets within the prompt-cache lifetime — Accepted (design owner, 2026-10-22; prompted by a user question)

**User question.** "클로드 5시간한도 도달했다고 다른계정으로 옮겨서처리하면 캐시미적중으로 비용엄청나오지 않을지? 긴급세션개념 도입해서 긴급세션아니면 기본적으로 5h한도같은건 기다리게하면 안되나요". Also: "codex, claude 둘다 세션관리방법이 다르다면 다르게 동작해야합니다", and the prompt cache is isolated per account and cannot be migrated.

**Facts.**
- The prompt cache belongs to the account (organization) on both providers and cannot be moved. Our V2 evidence: the first turn after a move is cache-cold.
- The cache does not survive a long wait either. Claude's cache lives 5 min (1 h with the extended-TTL marker), and Codex's cache retention is short and not published. A 5h limit usually resets tens of minutes to hours later. After such a wait, the first turn on the **same** account is cold as well. Moving and waiting then cost the same single cold turn, and waiting adds idle time.
- Waiting saves the cold turn only when the reset falls inside the cache lifetime. C7 holds a request only when the limit resets within 60 s.
- **Codex differs from Claude.** A cross-account hop also drops earlier hidden reasoning (D22, V2), so a Codex move costs some quality on top of the cold turn. A project or root session that should never move already has the D20 `strict` policy.

**Decision.**
1. Replace the 60 s hold with a **cache-lifetime hold**. When a live session's account hits a limit that resets within the hold bound, qb holds the request until the reset instead of moving.
   - **Claude:** the bound is 5 min, or 60 min when the request body uses 1-hour cache markers.
   - **Codex:** the bound stays 60 s until the ledger shows how long Codex caches survive. Measure `cached_tokens` on the first turn after idle gaps of 1, 5, 15, 30 and 60 min on the same account, then set the bound to the longest gap that still hits.
2. A hold must not break the client. Before raising any bound, test how long Claude Code and Codex wait for a held request (response headers or the first stream event). Cap every bound below the shortest client timeout found, with a margin. A hold that would exceed it moves instead.
3. **Long waits.** No change: a session moves when forced (C7). The cost of moving equals the cost of waiting, and qb spreads forced moves (D15/D20) so one exhausted account does not cascade onto another.
4. **The "urgent session" idea** is decided in D26 (the user meant the 5h-limit choice between moving and waiting, not credits).

**D24 amendment (user, 2026-10-22): the active-session count is not shown as a fraction.** "활성세션이 왜 1/5 2/5 이런식으로 잇는지도 모르겠네요 5개 제한할이유도 없는데". The 5 is D15's `spread_threshold`: a soft point where new-session packing stops preferring that account, never a cap (a full account still accepts sessions). Showing "2/5" reads as a limit. The dashboard and tray show the plain count ("활성 2"). They mark the account as crowded ("몰림") only when the count reaches the threshold, with a tooltip explaining that it is a spreading guide, not a limit. Routing is unchanged.

**D24 amendment 2 (user, 2026-10-22; split decided by the design owner): the usage chart is a rolling window, not the calendar day.** "그래프그릴때 0시~24시 고저보다는 n시+24-n시 보여주는게 낫지않나 (e.g. 최근22시간+향후2시간)". The usage chart now spans the calendar day (`day_start..day_end` in `dashboard_usage_geometry.rs`), so in the morning most of the plot is empty future and yesterday evening is gone. The chart instead spans **now − 19 h to now + 5 h** (the user gave 22 h + 2 h only as an example and left the split open). The future band equals the 5h window length, because a 5h window always resets within 5 h. Its next reset and any projected exhaustion before that reset are therefore always on the chart; 2 h would cut most of them off. 19 h of history still reaches back to the previous evening. A 7d reset beyond the band appears as an edge label ("초기화 월 09:00 →"). A "지금" line marks now, and hour ticks keep clock labels, with the date at midnight. The 2-hour future area shows reset markers and, once Part A lands, the projected usage as a dashed line to the projected exhaustion or the window edge. The history fetch covers the full 19 h across midnight. The "오늘" filters of the session and event lists keep calendar-day meaning; only the chart changes.


<a id="d26"></a>
## D26. Urgent sessions move at a 5h limit; other sessions wait for the reset — Accepted (user direction, 2026-10-22)

**User direction.** "긴급세션개념 도입해서 긴급세션아니면 기본적으로 5h한도같은건 기다리게하면 안되나요". Clarified: "긴급세션개념은 … 5h제한달았을때 계정바꿔서라도 재개할지 기다릴지".

**Why waiting is worth it** (D25: it does not save the cache when the reset is far):
- other accounts' quota stays free for urgent work;
- a Codex session keeps its hidden reasoning (D22);
- no cascade of cold re-reads onto the next account (D15).

The cost is that the session pauses until the reset.

**Decision.**
1. **Urgency is a per-session setting.** It extends the D20 project and root policies with `on_5h_limit = wait | move`. The default is `wait` (not urgent).
   - Mark a session urgent at launch with `codex-qb --urgent` or `claude-qb --urgent`.
   - Mark it later from the dashboard session row or with `quota-baton sessions urgent <id> on|off`.
   - A project can set the default for its sessions.
2. **At a 5h limit:**
   - A non-urgent session **waits** on its bound account until the reset.
   - An urgent session **moves** at once (C7 forced move, D20 anti-herding; inside the D25 cache-lifetime bound it holds instead).
3. **Weekly (7d) and other long limits:** every session moves, urgent or not, because waiting days is not a pause. `strict` sessions keep their D20 meaning and never move.
4. **Credits.** An account that serves from permitted credits is not at a limit (D19), so its sessions just continue.
5. **How a session waits.**
   - **Preferred:** qb holds the request and keeps the client alive until the reset, then sends it to the same account.
   - **Fallback:** when a client cannot be kept waiting that long, qb returns the provider's limit response with the reset time. The launcher then resumes the session after the reset: Codex `/goal resume` for a goal that was running (D21 goal rule); Claude continues the turn.

   Which path each client gets is decided by the R13 Part C measurement of hold tolerance. A session must never stay stopped after its reset without a resume.
6. **Visibility.** The dashboard shows waiting sessions with "초기화 HH:MM까지 대기" and a one-click "지금 옮기기" that marks the session urgent.

**D24 amendment 3 (design owner, 2026-10-22; question collected by the main at the Part A gate).** The 7d-only rule generalizes by window length. A window **longer than one day** (7d, Free 30d and any other) projects with the window average and shows the recent-rate projection beside it. Windows of one day or less project with the recent rate (fallback: average). The reason is D24's: extrapolating 30 minutes of work over days ignores nights and idle days. Durations of 24 h or more read "n일 m시간" instead of "60시간 0분".

<a id="d27"></a>
## D27. Make the server-to-client contract a compiled type, and accept UI only through the real path — Accepted (design owner, 2026-10-22; prompted by a user question)

**User question.** "프로그램의 로직버그로인한 실수를 막기위한 하드게이트가 필요할까요 아니면 그런 로직버그를 ast 등으로 논리적으로 검사하는 … 검사기를 두는방법은 없을까요?"

**The incident (R13.A1).**
- The server computed `usage_forecast`, and the CLI printed it. The tray's hand-copied admin DTO (`qb-tray/src/client.rs`) had no such field, so serde dropped it silently, and the installed dashboard showed nothing.
- The gate passed because its UI captures fed the view model through FakeBridge, which bypasses the HTTP client.

**Facts.**
- Admin responses are built with untyped `json!` literals (about 65 in qb-core). The tray re-declares them by hand with 56 `#[serde(default)]` fields, and the CLI reads raw `Value`s.
- A field added on one side and missing on the other is therefore invisible to the compiler, and `serde(default)` turns the gap into silent data loss.
- `qb-proto`, the crate meant for shared wire types, holds four small types and is not used for the admin state.

**What a checker can and cannot do.**
- No AST checker can prove in general that code matches intent.
- What works is making whole bug classes impossible by construction, then checking the remaining rules as executable invariants:
  - **Types** for contracts between processes.
  - **Real-path acceptance** for anything a user sees.
  - **Property tests** for rules such as routing.

**Decision.**
1. **One compiled contract.**
   - The admin state and accounts responses become `qb-proto` structs.
   - The server serializes those structs instead of `json!` literals, and the tray and CLI deserialize the same structs.
   - The hand-copied tray DTO is removed.
   - A field added to the contract then fails to compile wherever it is not handled.
2. **Contract test.** For every admin route, take a real server body through the client type and serialize it back, then assert that no key was dropped. In tests the client types use `deny_unknown_fields`.
3. **Static guard (a small AST/grep check run in the gate).** It refuses:
   - new `json!` response construction in admin handlers;
   - new `#[serde(default)]` on contract fields unless the field is listed as optional in the contract.
4. **Hard gate rule for UI.** A user-visible change is accepted only with at least one capture through the real path: spawned core, real AdminClient, real tray process. FakeBridge captures remain useful but do not count alone. This goes into the gate check in `docs/milestones.md`.
5. **Post-install smoke (design session).** After each install, open the live dashboard and compare one value per new feature with `quota-baton accounts list`. A mismatch rolls back.
6. **Routing invariants as property tests.** Examples:
   - a forced move never targets an account whose projected window is past the gate;
   - one capacity rejection does not move a session twice in a minute.

   Prompted by the 12:01 ping-pong, where WebSocket capacity pushed sessions onto sample-acct, which hit its weekly limit a minute later.

**Order.** R15, after R13 Part F (renumbered by D29). Item 4 applies from now on.

<a id="d28"></a>
## D28. Provider-wide exhaustion forecast from measured accounts, labelled with its coverage — Accepted (user direction, design owner on the coverage rule, 2026-10-22)

**User direction.** "프로바이더별 통합 소진예측도 필요해 (얘는 전계정 예측이 가능할때만 제공할지 가능한계정정보만 취합해서 제공할지 고민하고 적용)".

**Facts.**
- Percent used is relative to each account's plan (Free, Plus, Pro, Max 20x), so percentages cannot be added across accounts.
- When one account runs out, qb moves its load onto the others, so the provider runs out sooner than the latest single-account projection.
- The ledger records per-request input and cached tokens (2,964 of 12,892 rows today carry usage). That is enough to estimate how many tokens one percent of each account's window is worth, but not for every route.
- After a restart, and for a new or idle account, the recent rate is "측정 중" for at least 10 minutes. Requiring every account to be measured would hide the provider figure most of the time.

**Decision: coverage.** Aggregate the accounts that can be measured, and always label the result with its coverage ("측정 n/m 계정"). Do not wait for every account.
- Accounts that are paused, drained or exhausted are not counted as capacity. Each exhausted one contributes its reset time to the recovery line.
- The pooled figure counts **all observed load** but only the **measured capacity**. A partial result can therefore only be early, never late, and it reads "최소 약 …".

**Decision: what is shown per provider.**
1. **Always available**, using only per-account forecasts (D24):
   - the number of accounts usable now;
   - the next account to run out and when;
   - the earliest recovery (soonest reset of an exhausted account, or of the account that runs out next);
   - whether permitted credits keep service going after the subscription windows.
2. **Pooled runway** ("Codex 전체 소진 예상 HH:MM"). It requires a common unit:
   - **Unit:** per account and window, tokens per percent, calibrated from ledger token usage against observed percent changes (bounded history, regime-aware like D24).
   - **Load:** the provider's total token rate over the last 30 minutes.
   - **Simulation:** run the measured capacity down under that load, moving load to the remaining accounts as each runs out and adding capacity back at each reset inside the horizon.
   - **Result:** either "모든 계정 소진 HH:MM", or "초기화로 회복되어 소진 없음 (다음 회복 HH:MM)".
   - **Credits:** when credits are permitted, the line adds credit runway separately (credits are money, not capacity).
   - **When to omit it:** when no account is calibrated, or token coverage of the load is too low to trust (the threshold comes from the backtest). It then reads "보정 중".
3. **Backtest before display.** Replay the last 24 h of ledger and quota observations, and report the error of the predicted per-account percent changes and of the pooled runway at 1 h and 3 h. Show the pooled runway only if the 1 h error is within a bound the report justifies; otherwise ship part 1 alone and say so.

**Boundaries.** Display only, like D24. Placement and D20 are unchanged.

<a id="d29"></a>
## D29. Guard against qb's own logic errors burning tokens through needless account moves — Accepted (user direction, design owner on the mechanism, 2026-10-22)

**User direction.** The concern behind D27's question: "우리 로직실수로 (패치 등의 과정에서) 토큰을 녹이는 (계정스위치 등으로 캐시날아가거나) 문제가 생겨버릴때". A patch with a routing mistake can move sessions needlessly. Every move makes the next turn re-read the whole context uncached; at 100–350k tokens per session (D15 incident) that is real money and quota. Tests alone cannot be trusted to catch every such mistake.

**Facts.**
- Move reasons are free strings (`"forced"` in `bindings.rs`), and a binding's account is assigned at several sites (`b.account = …`).
- Nothing at run time limits how often qb moves sessions; only the per-decision rules do.
- 2026-10-22 12:01: a WebSocket capacity rejection moved sessions from acct-d to sample-acct, which hit its weekly limit a minute later, and the sessions came back. That is two cold re-reads with no benefit. It did not come from a patch, but a patch could cause the same thing at scale.

**Decision: four independent layers, so that no single mistake can burn tokens unnoticed.**
1. **One choke point, proof-carrying (compile time).**
   - A binding's account field becomes private. The only way to change it is `Bindings::rebind(session, to, MoveReason)`.
   - `MoveReason` is an enum whose variants carry evidence values. The evidence can be constructed only by the module that owns the fact:
     - `Forced { unusable: UnusableEvidence }` comes from health;
     - `Capacity { rejection: WsCapacityEvidence }` comes from the WS capacity tracker;
     - `UserMove`, `ColdPoint { idle }`, `Overload { mark }`, `Urgent { policy }`.
   - A patch that moves a session without evidence does not compile. A static check in the gate refuses any other write to the field.
2. **Run-time circuit breaker (last line, independent of the logic that decided).** `rebind` enforces budgets before it acts:
   - **Per session:** at most 1 move in 10 minutes and 3 in an hour, unless the current account is unusable with fresh evidence.
   - **Ping-pong:** never back to an account the session left in the last 30 minutes, unless that account's evidence changed (for example a reset). R13.H adds a bounded recovery exception: if the current source became unusable after arrival and the prior account is the sole eligible destination, allow one emergency return in retained one-hour history, label it ping_pong_return_forced_by_unusable_source, and charge it. That first rescue may cross the soft session budget; subsequent moves must satisfy ordinary session limits. Never bypass the global incident breaker. If another eligible destination exists, choose it instead.
   - **Global:** more than N moves in 10 minutes (default 6; tuned from the ledger) trips the breaker. When it trips:
     - non-forced moves stop;
     - forced moves wait for the D26 hold path instead of moving;
     - the tray raises a notice with the move list;
     - the breaker stays tripped until the user or a timeout clears it.
   - Every refusal is ledgered with the reason the logic gave.
3. **Cost accounting and alarm.** The ledger attributes each move's cost: the next turn's uncached input tokens minus the session's typical uncached input.
   - The dashboard shows "계정 이동으로 다시 읽은 토큰" per hour and per day.
   - Crossing a threshold raises a tray notice. This makes a burn visible within minutes even when every move was individually allowed.
4. **Differential replay gate before merge (catches patch mistakes before install).**
   - A deterministic replay harness feeds the last 24 h of real traces (ledger, activity, quota observations; bodies are never needed) through the router of the candidate build and of the installed build.
   - It compares the number of moves, ping-pongs and estimated re-read tokens.
   - Any routing change that increases them by more than a set margin fails the gate unless the brief declares the increase intended.
   - The replay also runs the D27 property invariants on the real traces.

**Why not a general AST "logic = code" checker.** It cannot decide whether a move was needed. Layers 1 and 4 cover what a checker can cover: structure, and behaviour compared with a known-good build. Layer 2 bounds the damage of whatever slips through.

**Order.** R14 (this guard) runs right after R13 C+E, before R13 Part F, because it protects money. D27's contract work becomes R15.

**D29 amendment (design owner, 2026-10-22, R14 runtime gate review).**
1. **The global budget counts incidents, not sessions.**
   - Problem: one account becoming unusable can force many moves at once (12 sessions sat on acct-d at 12:25). Counting each session, the seventh legitimate move trips the breaker.
   - Within the 300 s request deadline the remaining sessions then wait and fail, recreating the mass stoppage this project fixed on 10-21. The 6.2-day inventory already shows 9 moves in 10 minutes.
   - Rule: moves that share one source account and one piece of evidence (the same unusable observation) count as **one** global incident. Per-session limits and the 30-minute return guard still apply to each session.
   - A flapping or buggy health signal still trips the breaker after six distinct incidents.
2. **Waiting requests wake at trip expiry,** not only on recovery, clear or drain.
3. **The trip lasts less than the request deadline,** with a margin (default 240 s against 300 s). A request blocked by a trip therefore re-evaluates before it fails.
4. **Replay input.** The opt-in, body-free metadata recorder proposed at the gate (`.sandbox/r14-prep/replay-capture-inputs.md`) is accepted.
   - It records pseudonymous owner metadata, the initial-state reconciliation and loss manifests, keeps a bounded 7-day rolling window and has an off switch.
   - The design session reviews its schema, enables it on the real install and supplies the sanitized 24 h export.
   - The real-24 h replay gate of delivery 2 waits for that export; nothing synthetic substitutes for it.

**D24 amendment 4 and D28 schedule (user, 2026-10-23): forecasts are too dense, and the provider view is missing.** "예측메시지가 너무 과하고 (밀도높음) 프로바이더별 예측정보는 정작 없거나 안보여서 고쳐야함".
1. **One line per account, outcome first.**
   - The card face shows only the window that limits the account, as one of four short states:
     - "Runs out ~12:05 (weekly)";
     - "Lasts until reset 07:16";
     - "Out until Oct 26 21:00";
     - "Measuring".
   - Korean: "약 12:05 소진 (주간)", "초기화(07:16)까지 충분", "10/26 21:00까지 소진", "측정 중".
   - Rates (%/h), the basis (recent rate or window average), the second window, the "지금 속도면" projection and the "changing" flag move to the hover tooltip and to `quota-baton accounts list --detail`. The default CLI list uses the same one line.
   - Emphasis (warning colour plus text) appears only when the account runs out before its reset within the next 5 hours.
2. **Provider summary, visible.** D28 part 1 (the lines that need no calibration) ships now, ahead of R13 C+E. Each provider gets one line in the dashboard top bar and the tray flyout header:
   - "Codex · 2 of 4 usable · next runs out ~12:05 (max) · earliest recovery 04:13";
   - Korean: "Codex · 4개 중 2개 사용 가능 · 다음 소진 약 12:05 (max) · 가장 빠른 회복 04:13".
   
   When credits keep an account serving, it adds "credits continue on max". The pooled runway (D28 part 2) still waits for its backtest.

**D24 amendment 5 (user, 2026-10-23): show the time left first.** "소진까지 몇일 몇시간 몇분남았는지도 간단하게 보여주면 좋을듯". The one-line forecast leads with the remaining time, then the clock time and the window:
- "9h 38m left · runs out 12:05 (weekly)" / "9시간 38분 남음 · 12:05 소진 (주간)";
- over a day: "2d 3h left · runs out Oct 25 14:20" / "2일 3시간 남음 · 10/25 14:20 소진";
- under an hour: "42m left · …" / "42분 남음 · …".

Minutes are dropped once the remainder is a day or more. The provider summary uses the same form for "next runs out".

**D28 amendment (user, 2026-10-23): provider usage charts with a pace line.** "사용량에 claude통합, codex통합 (프로바이더별) 그래프도 있었으면좋겠음 (전체사용그래프는 권장선도 같이 표시)".
- **Where.** The Usage tab gets one chart per provider above the per-account cards, on the same rolling 19 h + 5 h axis (D24 amendment 2).
- **Unit, until D28 part 2 calibration exists.** Remaining capacity counts account-equivalents: the sum over accounts of each account's remaining share of its weekly (or Free 30-day) window. The chart is labelled, for example, "2.4 of 4 accounts' weekly quota left (not weighted by plan)". Paused and disabled accounts are excluded and listed in a footnote. When calibration ships, a toggle adds a token-weighted view; the account-equivalent view stays the default until the backtest bound holds.
- **Pace line.** For each account, the ideal remaining share falls linearly from 100% at its window start to 0% at its reset. The provider pace line is the sum of those lines, piecewise linear with a jump back up at each reset. Being above the line means quota will expire unused at the reset; being below it means the provider runs out before the reset.
  - The chart shades the gap between the actual line and the pace line.
  - A one-line verdict sits beside it, e.g. "0.6 accounts ahead of pace" or "running 0.4 accounts behind", using the D24 amendment 5 wording style.
- **5-hour windows.** They are not aggregated: they reset too often for a pace line to inform a decision. They stay on the account cards.

<a id="d30"></a>
## D30. qb protects accounts that are also used outside it, automatically — Accepted (user direction, 2026-10-23)

**Incident.** acct-alpha (Codex Plus) reset its 5-hour window at 12:19 KST. Between 12:19 and 12:42, qb spilled 4 Codex sessions onto it from acct-d, whose concurrent WebSocket cap was full, and the window went from 0% to 100% in 24 minutes. The user's own session on acct-alpha's direct home (another project's main session) was then blocked until 17:19.

**User direction.** No per-account reservation: "유저는 이런걸 신경안쓰면좋겠는데. 예약없어야하지 않을까요". The protection must need no setting.

**Decision.**
1. **Spill anti-herding.** A session over its account's learned WebSocket cap first waits for a slot on its own account, within the upgrade deadline. A spill to another account takes the D20 placement charge and the weak-evidence cap. After a spill, at most one spilled session may land on a given account until fresh usage evidence for that account arrives. A freshly reset account counts as weak evidence.
2. **Automatic outside-use detection.** qb knows which requests it sent to each account. When an account's usage rises with no qb traffic on it (beyond a noise band), qb marks the account "also used elsewhere" for the rest of that window and the next.
   - qb never moves running sessions onto such an account.
   - It places new sessions there only when no other account can serve.
   - The dashboard notes "also used outside qb" next to the account.
   - The mark clears after a full window with no outside rise.
3. There is no setting and no user action. The user's direct homes (codex-mz, codex-ib and the others) keep working, and qb gives way to them.

**Amendment 1 (2027-01-01): a stopped session may use such an account as a last resort.**
- **Incident.** At 07:34 KST one write of the detector's record failed on a nearly full disk. The failure was latched until restart, every account counted as unknown, and every Codex and Claude conversation whose own account was exhausted was refused, although a ready account existed and no account was really marked. The user asked for an urgent fix: a conversation must not stay on an account without usage while another account has some.
- **Change.** "qb never moves running sessions onto such an account" now holds only while the session's own account can serve. When it cannot, the session follows the order of a new session: an unmarked account first, a marked one last. This also follows D26 amendment 1, under which a stopped session moves.
- **What is given up.** When every other account is exhausted, qb can now add a running conversation to an account the user is also using directly, and that account's limit is reached sooner. A short hold of the session's own account (minutes, for a sign-in or store error) counts too, and the session does not return by itself when that hold ends; only ordinary rebalancing brings it back. The spill of the original incident stays blocked: there the source was healthy and only its WebSocket cap was full.
- **State errors.** A failed write no longer changes placement. Lost evidence (an unreadable record) still protects sources that can serve, but no longer strands stopped sessions.

<a id="d26-fallback"></a>

**D26 amendment 1 (design owner, 2026-10-24; incident reported by another project's supervisor).** A non-urgent Codex goal main stopped for good at a 5h limit, and its supervisor had to restart it by hand.
- **What the ledger shows.** At 03:18 KST its account hit the 5h limit, with the reset at 07:41. The session's 8 WebSocket reconnects each got a 504 from qb after 10 s with no upstream attempt. Its HTTP fallback then got the far-wait limit response in 3 ms, and Codex ended the turn with "Exceeded retry limit, last status: 429". The manual `codex-qb resume` at 03:21 then moved the session anyway: the launch path re-places a binding whose account is unusable. The session paid for the stop, the restart and the cold turn.
- **Cause.** Item 5 requires that a session never stays stopped after its reset without a resume. The resume half (N5d-native) is disabled in ordinary builds, but the far-wait fallback shipped. So "wait" currently means "stop until someone notices".
- **Decision.** Until native resume is accepted and active in ordinary builds, a non-urgent session whose 5h reset lies beyond the hold bound **moves, as an urgent session does**. The move keeps D20 anti-herding and the D30 protections. The D25 cache-lifetime hold (reset inside the bound) is unchanged, and so is `strict`. When N5d-native is active, the item 2 default (wait) comes back on its own, without another decision.
- **WebSocket path.** An upgrade whose session has no eligible account must get its decision (hold within the bound, move, or the limit response) at once, not a 504 after 10 s. Repeated 504s use up Codex's reconnect budget before any decision is made.

**D26 amendment 2 (design owner, 2026-10-24; N5d-native gate questions).**
1. **Claude interactive TUI: no native continuation.** No supported non-user command resumes the same quota-stopped Claude Code TUI. qb does not type into it, guess keystrokes or restart it (D3, and the rule that agents never type into the user's own Claude sessions). Claude far 5h waits therefore stay on the amendment 1 path (move) permanently, and the dashboard labels Claude sessions "이동 (Claude는 자동 재개 미지원)" where it would otherwise offer waiting. A separately specified owned-client mechanism is out of scope until a supported interface exists.
2. **Codex WS quota errors: an independent full-poll producer, not frame inference.** A wrapped quota error on a WebSocket does not by itself register a reset wait. On such an error, qb runs one usage poll (C9) for that account. It registers the wait only when the poll reports the 5h window as exhausted, with a reset time, and the error arrived on a qb-owned connection that had exactly one qb-forwarded `response.create` in flight. That in-flight request is the attempt identity. It is qb's own relay state, not timing or adjacency. Verify in the Codex 0.163/0.164 source that a connection never has two responses in flight. If it can, decline registration on WS, which then keeps the amendment 1 move. Incomplete or unlabelled frames never register.
3. Until a path is accepted, the far wait on it keeps the amendment 1 move, so no session stops without a resume.


<a id="d31"></a>
## D31. Linux headless core for the home server — Accepted (user direction, 2026-10-24/25)

**Request.** The user is moving coding-agent work to a home server (Ubuntu Server 24.04, Tailscale). Agents run inside per-project Incus system containers ("boxes"). The server must have its own quota-baton before any agent runs there. No tunnel from the server to the PC's core is allowed.

**User decisions (2026-10-25).**
- Accounts are **not moved** from the PC. The server qb logs in to the accounts it uses **on its own**, which gives it separate OAuth sessions and refresh tokens. The PC qb and CPA keep theirs.
- The PC keeps the irreplaceable Codex login; the server does not log it in.
- The CPA-linked Claude accounts stay as they are on the PC. Retiring CPA (R2 Part B) is not needed for this.

Two cores then use some of the same accounts. Each sees the other's use as outside use, so D30 makes it give way automatically. Usage polls show the combined use, so forecasts stay honest.

**Code structure (user direction 2026-10-25).** One codebase made of common code, a Windows part and a Linux part; never a separate Linux copy. Conditional compilation (`#[cfg]`) is used only at module boundaries:
- a `platform` module per crate exposes one API, with `windows` and `unix` implementations;
- common code contains no cfg;
- whole OS-only features (tray, launchers, conversation moves, CPA cutover) are gated once at their module root.
A static test enforces this, and both targets are checked at every gate.

**Scope.**
1. **Portable core.** `windows` becomes a target-specific dependency and Windows modules sit behind `cfg(windows)`. Platform traits:
   - secrets: DPAPI on Windows. On Linux, a file encrypted with a key delivered by systemd `LoadCredentialEncrypted=` (systemd-creds: TPM2 if present, else the host key). A 0600 file is allowed only with an explicit config flag.
   - lease: a named mutex on Windows, `flock` on Linux.
   - atomic replace: MoveFileExW on Windows, `rename(2)` plus fsync of the file and its directory on Linux.
   - process liveness.
   The tray, Windows launchers and conversation moves are not built for Linux.
2. **Headless service.** A systemd unit runs as a dedicated `quota-baton` user, with `StateDirectory` and `RuntimeDirectory` and hardening. `serve --takeover` upgrades with no refused connects, as on Windows.
3. **Browserless login.** `accounts login <provider> --no-browser` prints the URL. Claude uses its paste-the-code flow. Codex accepts the final redirect URL pasted back, or the callback port forwarded with `ssh -L`.
4. **Per-box access.**
   - Each box gets its own Unix-socket listener (`/run/quota-baton/boxes/<box>.sock`) and its own labelled, revocable client key, bound to that socket.
   - An Incus proxy device maps the box's `127.0.0.1:<port>` to that socket. The Host header stays loopback, so the C2 Host check holds, and no host TCP port is exposed to boxes.
   - The admin API stays host-only for the orchestrator. Boxes never get the admin credential.
   - The orchestrator registers launches through the admin API and passes the lease base URL into the box.
5. **Lineage hint.** An orchestrator header `x-qb-root-session` is a placement preference (keep related sessions on the root's account when it has room). qb strips it before upstream, like other C3 credential and routing headers.
6. **Out of scope.** Gemini and Antigravity (D8). Moving accounts between cores.

**Acceptance (real path on the server).**
- Codex and Claude sessions run from inside a box through the proxy device.
- A per-box key is revoked, and the box loses access.
- A takeover upgrade has 0 refused connects.
- The core survives a reboot.
- A browserless login works for each provider.
- Concurrent use of a shared account with the PC is detected as outside use.

**D29 amendment 5 (design owner, 2026-10-29; blind Opus max + Fable xhigh panel after the GOAL stagnation rule fired).** The minimum recorder could never feed a replay. It captured only account and collection events, and it stopped at its cap on 10-23. Its consumer was built for six days without a producer. Replay acceptance now rests on a **decision tape** recorded at the router's selection entries, with identity and power checks (GOAL "Outcome series" item 2). Data-fed gates need their producer installed first, and an end-to-end run on 1 h of real capture on day one. The N7 pooled-forecast acceptance is pre-registered in account-equivalents (p90 <= 0.20 at 1 h, <= 0.40 at 3 h, >= 100 origins over >= 7 days, not worse than persistence) and waits for live forecast logs. Brief: `.sandbox/briefs/N6r-decision-tape.md`.

<a id="d32"></a>
## D32. Reset-credit inventory and explicit use — Accepted (user direction, 2026-11-07)

The user requested reset-credit counts and a use action with confirmation, consuming the earliest-expiring credit first, and explicitly prohibited real consumption during testing. This is distinct from the paid-credit continuation permission in D16/R5. The behavior is normative in contract C9.1; the implementation assignment is R26. Initial Codex scope follows the existing captured field, not an assumption that its current redemption protocol is known. UI additions preserve the existing account layout and confirmation pattern. Design/planning remains in `<pane>`; the existing development Codex `<pane>` owns implementation. The paused Claude sessions stay paused.

**Execution amendment (user correction, 2026-11-07).** Dispatch alone is insufficient task management. Replace the obsolete paused development Goal with an active R26 native Goal; keep a separate active design-supervision Goal. The design owner verifies actual Goal state and progress evidence at protocol, implementation, synthetic acceptance and final gate boundaries, resolves or routes impediments, and reviews the final result. A brief, a started turn or a synthetic-only unsupported adapter is not completion. This changes execution management, not permission to consume real credits or deploy.

<a id="d33"></a>
## D33. Provider format resilience, Claude reset UI cleanup, dashboard polish and public history hygiene — Accepted (user direction, 2026-11-27)

**Incident.** On 2026-11-26, a Claude account hit its 7-day quota limit on a 429 response (`7d` status `rejected`, `unified_status = rejected`). After the user reset usage on `claude.ai`, `/api/oauth/usage` reported `0%` utilization with `resets_at: null` for unstarted windows. Because both `is_complete_snapshot` and `claude_poll_retires_rejection` required a non-null `reset_at` timestamp, every refresh updated `used_pct` to `0%` while still inheriting the old 429 `rejected` status, keeping the account stuck in `cooling(quota)` ("Account limit reached").

**Decisions and rationale.**

1. **Recover unstarted zero-usage windows (`resets_at: null`).** An explicit `utilization == 0.0` with explicit `resets_at: null` (or `reset_at: null`) and no malformed reset fields is a valid unstarted window in both Claude and Codex completeness checks and in Claude poll rejection retirement. Non-zero usage with `resets_at: null`, omitted reset keys, or invalid date strings stay rejected fail-closed so partial/broken responses can never clear real holds.
2. **Typed `limits[]` fallback for Claude.** Anthropic has already begun migrating `/api/oauth/usage` from legacy top-level keys (`seven_day_opus: null`) into `limits[]` rows. Legacy top-level keys still win whenever non-null, and `limits[]` now provides a typed fallback for `session` (`5h`), `weekly_all` (`7d`), `weekly_scoped` `Fable`/`Opus` (`7d_oi`) and `Sonnet` (`7d_sonnet`), including in `is_complete_snapshot`. Claude header parsing also adds `7d_sonnet`/`seven_day_sonnet` to match the existing health and recovery tables.
3. **Explicit fail-closed boundary (what cannot be generalized).** Unknown field names, unit/scale changes (e.g. 0..1 vs 0..100), unattributed 429 holds (no window headers / unknown claim names) and truncated responses are intentionally NOT guessed. Misreading a `1.0` exhaustion ratio as `1%` or clearing an unknown limit would cause 429 retry storms. Instead, when a low-usage Claude poll (`<= 95%`) cannot retire an older rejection, the core logs a structured diagnostic reason code (`incomplete_poll`, `unknown_claim`, `paid_claim`, etc.) with no secrets so any future schema change is diagnosed immediately.
4. **Hide unusable Claude reset-credit UI; expose universal tray `release-hold`.** Live reads confirm Anthropic's OAuth surface returns `eligible: false, ineligible_reason: "surface"` for Claude reset credits. Showing `"리셋권 없음"` on cards or a permanent `"리셋권 사용…"` button in Claude menus when no eligible grants exist is misleading. Claude now hides reset-credit card lines and menu entries unless Anthropic actually returns eligible grants. Conversely, the tray menu's `"한도 해제 후 다시 시도"` (`release-hold`) escape hatch is opened for every account-scoped `cooling(quota)` account (Claude and Codex alike; the core still enforces the Codex unpaid-credit guard), giving operators a one-click recovery path if an unseen upstream format change ever sticks a hold.
5. **Dashboard UX, English grammar and README refresh.** Fixed the `Now` label overlapping its reference line on Usage provider charts, eliminated vertical Direct2D subpixel seams in `Gap` fills, fixed English singular/plural wording (`1 account ready`, `1 hour ago`, `1 min ago`, `1 bound session`), rewrote `README.md` with clear, concise prose and no internal links, and regenerated clean light/dark dashboard and flyout screenshots.
6. **Public repository hygiene (`v0.8.0`).** Internal agent-orchestration files (`AGENTS.md`, `GOAL.md`, `docs/questions-for-supervisor.md`, `docs/milestones.md`), internal-only commits, and personal author email metadata are stripped from the public export in `.sandbox/publish/build_public.sh` before publishing `main` and releasing `v0.8.0`.

<a id="d34"></a>
## D34. Show pace against each deadline — Accepted (user direction, 2026-12-12)

A user deciding whether to start more work needs a reference for each quota window. Show a white vertical line for even use by natural reset and a distinct marker with hover details for earlier reset-credit expiries. Pink, grouping and independent projections from the window start are implementation choices. These references do not predict a redemption sequence or authorize a routing change. See [C9.2](contract.md#pace).

<a id="d35"></a>
## D35. Separate inspection from spending — Accepted (user direction, 2026-12-12)

An entry labelled as consumption discouraged inspection. Let the user read the effect first. The user chose typed agreement followed by an explicit one-credit action. See [C9.1](contract.md#reset-credits).

<a id="d36"></a>
## D36. Let independent Codex moves make progress — Accepted (user direction, 2026-12-13)

A user starting several moves should not have to restart a valid operation just because another move is committing. The implementation overlaps preparation and waits for the shared writer lock. Concurrent changes to the same store could invalidate both plans. Revalidation and the recovery journal remain necessary. This decision concerns home migration, separate from D29 account routing. See [C12.1](contract.md#moves).

<a id="d37"></a>
## D37. Compare the value of expiring quota with the cost of switching — Accepted product intent (user, 2026-12-13)

**Decision.** Offer three preferences in settings. Default to **자동** (Auto). Also offer **작업 연속성 우선** (prioritize continuity) and **구독량 활용 우선** (prioritize subscription use). In Auto, switching a healthy session to use otherwise expiring quota requires a positive net gain even after allowing for estimation error, cache loss and retransmission. For this purpose, ties, inconclusive comparisons and missing evidence keep the current account.

**Safety across all preferences.** An optimization must never move a batch of healthy sessions at once and consume the available quota by resending their histories. Prevent cumulative loss before dispatch. Monitor actual moves and their cost independently, and give the operator a way to stop further moves if the decision logic is wrong. D29 incident counts and a warning after a costly turn alone cannot establish a safe spending bound.

**Emergency stop (user direction, design choice A).** Stop discretionary switches for healthy sessions. Continue same-account traffic. Allow individually proven necessary recoveries one at a time, subject to the existing hard policy, eligibility and incident checks. Protect forced recovery from optimizer starvation. The operator controls resumption after a manual stop.

**Scope.** This changes the design goal for quota optimization. The [proposed mechanism](account-routing-design.md#auto) still needs validation. The current [routing contract](contract.md#c72-explicit-root-session-routing-intent) retains D20 permissions and observation-only forecasting. No reset-credit redemption, additional paid usage, or change of model or effort is authorized by this decision.

<a id="d38"></a>
## D38. Expiring reset credits with standing per-account consent (2026-12-13)

A user missed an early morning expiry. Allow a user to protect future expiring grants on selected accounts while keeping manual inspection read-only. The user chose a single tray settings view for all accounts, default off, warnings, typed consent, a ten-minute notice and a five-minute recheck. A second attempted use in quick succession must be blocked, disable automation and warn the user.

The initial engineering thresholds are 5% used in at least one affected window that resets after expiry, and a rolling hour across accounts. A nearly full short window can coexist with substantial weekly usage. A regular reset before the grant expires cannot by itself justify spending it. These are conservative product choices. Provider billing, grant effects and future work cannot be inferred from a meter. [C9.1](contract.md#reset-credits) defines eligibility, identity, timing and recovery. The [settings guide](user-guide.md) gives examples.

<a id="d39"></a>
## D39. Do not pull conversations back when credits are enabled — Accepted (user direction, 2026-12-17)

Two short Codex detours in December followed the same sequence. Account B reported 99–100% weekly use with credit use off, so the C5 preventive hold rested it and moved its conversations to A. Seconds later the user enabled credits on B, which released the hold. The conversations returned to B only when A hit its five-hour limit. The investigation (`.sandbox/reports/rca-short-detours-20261217.md`) found no misclassification. Raising the 99% threshold would risk unconsented credit spending.

The user kept the current behavior. Enabling credits on a resting account does not pull back conversations that recently left it. Free subscription quota on the destination is used before paid credits on the origin. The cost is one uncached first request per moved conversation on the destination. Upload volume is not part of the cost, because Codex HTTP resends the full input on every turn on either account.

<a id="d40"></a>
## D40. Match the official one-hour main-conversation cache in claude-qb — Accepted (user direction, 2026-12-17)

Claude Code requests a one-hour prompt cache for the main conversation only when it is signed in to a Claude subscription and within plan usage. claude-qb connects with `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN`, so Claude Code treats it as an API-key client and requests five minutes ([official page](https://code.claude.com/docs/en/prompt-caching)). Requests that resume after a 5–60 minute pause on the same account therefore recompute their context, which costs far more than the recomputation after an account change.

The user chose parity with direct subscription use. On Windows, the claude-qb launcher sets `CLAUDE_CODE_PROMPT_CACHE_TTL=1h` for the child at each launch, together with the marker `QB_PROMPT_CACHE_TTL_SOURCE=launcher`. It does so only when the user has made no TTL choice in any source Claude Code honours and the decision recorded in the wiring manifest is `1h`. QB writes no settings file. Subagents keep the official five-minute default. QB first records one-hour and five-minute cache writes separately in the ledger, then compares the same aggregates after two weeks. It reverts to five minutes if they are worse.

The user also dropped the proposed rule that prefers an account whose cache is still warm when a move happens. It would have changed no routing result in the measured period and returns only if moves start to land on accounts whose cache is still warm. Sending only the new turns to a previous account is not built: Claude and Codex HTTP keep no provider-side state to append to.

<a id="d41"></a>
## D41. A reserve-blocked account answers like a genuine limit — Accepted (supervisor, 2026-12-18; plan review `.sandbox/reviews/2026-12-18-reserve-incident-plan.md`)

Incident 2026-12-18 01:45 KST (`.sandbox/incident-20261218/report.md`). Sessions bound to a Claude account with `reserve_5h = 30` got 400 "no usable claude account" when its 5h remainder reached the reserve. C7.5 made the account ineligible, but a bound group had no move reason for it (`rebind_move_proof`), the 30-minute ping-pong guard refused the return to the account the groups had just left, and the answer fell to C6 row 15, which asks the user to act. At 16:56Z a second failure appeared: the 5h window showed 0 % used with a reset time already past. C7.5 required a future reset, so with no traffic the account could never become eligible again. The interim mitigation set the reserve to 0.

Decisions:
- A reserve that alone blocks a bound account is a move reason (`reserve_blocked`) under the hold-or-move rule of a genuine limit on that window, with an evidence identity that excludes the remaining percentage so all groups leaving one account share one incident. Stale or missing evidence does not move a session by itself; `strict` never moves. No automatic move back.
- A request that cannot be served because of a reserve gets C6 row 14 (429, synthesized only, retry at the reset, the next poll or the guard's end), never row 15. Accepted consequence: for a far reset the client waits on a long `retry-after`, as with a genuine all-accounts limit.
- Idle windows count as reset: a reading taken before a passed reset (any age), `used 0` with no reset, and a window absent from a fresh observation. A reading taken after the reset is still judged by its percentage.
- Placement and cold rebalance keep 10 percentage points above an enabled reserve when another candidate exists. This would not have prevented the incident: the four cold moves landed 32–56 points above the reserve and the groups then used about one point per minute. It is not the fix; a useful margin needs a burn-rate forecast (D37 work).
- Reserve transitions are visible as activity events with cause, remaining, reserve and overshoot, and as log lines; the tray marks a reserve-blocked account.

The reserve stays a soft stop: requests already running and usage outside QB can take the window below it. The cost of the reserve is one batch of rereads per 5h window when groups leave the account at the reserve.

Follow-up after the implementation review (`.sandbox/reviews/2026-12-18-reserve-move-fix.md`, 2026-12-18):
- Stale or missing evidence moves a bound group only after the request's own usage pre-poll left it insufficient (review M1, option a). Before this, a reload after PC sleep or a stop longer than 15 minutes made every persisted reading stale, and the first request of each bound group moved it with a full reread although the account was still above its reserve. A Codex launch, which has no request pre-poll, keeps the earlier rule.
- When both reserves block, the longer block decides, so a near 5h reset is no hold while the 7d reserve still blocks.
- A reserve of 100 is permanent for routing: the account is unusable (row 15 when nothing else is eligible), not a limit answered with a 429 every 30 seconds or at each reset.
- Clock skew. `observed_at` comes from the local clock and `reset_at` from the provider. With the local clock behind by d seconds, a lagging reading taken in the first d seconds after a reset counts as taken before it and unblocks the account; with the clock ahead by d, the reserve ends d seconds early. Both are bounded by the system clock synchronisation (normally under one second), so no margin was added.

<a id="d42"></a>
## D42. Optional paid fallback for Claude Code (2026-12-18)

The owner chose one launcher for new and existing conversations. When a subscription can serve the request, claude-qb uses it. After subscription exhaustion, a supported messages request can use a separately registered Anthropic key. This exception to D16 covers automatic use on the next request after consent. It does not move session ownership, replay a failed paid request across keys or override a policy hold.

Registration leaves the key off. Enabling paid use requires a verified organization, explicit consent and a user-entered daily USD limit. No amount is preselected. Show the spending limits before activation. A pending reservation counts against the budget. Keep the reservation and block further use on an uncertain outcome. Disabling stops new paid dispatches and leaves sent requests in the ledger.

QB estimates spend across its requests for the organization. It cannot establish which balance Anthropic charged or account for spending outside this installation. A provider invoice can differ. Refuse unsupported pricing and requests whose estimated maximum does not fit. The user accepts this estimate as a local control, with no claim of a provider-enforced cap.

## D43. Keep the last eligible account available on launch and resume (2026-12-21)

The weekly placement threshold ranks destinations. A reserve protects capacity for other work. For example, if the owner has 70% left and a 70% reserve, and the only other eligible account has 4% left and no reserve, both a fresh launch and a resume can use the second account. Raising a global threshold would not repair a resume that skipped selection.

Check the owner's reserve before reusing its model catalog or taking the resume shortcut. Keep its session metadata for model selection. Use ordinary C7 destination selection and final admission, including catalog, consent, strict policy and move protection. A refusal must not trigger automatic retries or release a reserve.

Let users change the ordinary weekly threshold in Conversation routing. Save it with the settings revision and publish the validated pair of ordinary and near-reset values to the next placement. Leave existing sessions alone. Use the actual refusal evidence for the local explanation and log. Never forward a provider error body as a launch diagnostic.

<a id="d44"></a>
## D44. Explain an in-session refusal inside the client (2026-12-22)

Incident 2026-12-21: a running codex-qb conversation on cx-39db1e (weekly 70% left, reserve 70%) got "You've hit your usage limit. Try again at Dec 27th 11:20 AM" for every turn. QB had sent row 14 with a reserve sentence in `error.message`, but Codex never shows that field for `usage_limit_reached`. The user could not tell that their own reserve was the cause and closed the conversation. User direction (2026-12-22): build and release the in-session explanation, simple and true to the intent.

Decisions:
- Move first. A crossed reserve holds only when the request can wait for its reset. On a WebSocket upgrade beyond the 10-second budget, on launch or resume, and after a hold that ended early, it moves under the ordinary move guard. Before this, a reset 10–60 s away refused a WebSocket turn or gave a resume "check the routing policy".
- When nothing can take the conversation because of a reserve or a genuine usage limit, the Codex row 14 answer that QB synthesizes carries `x-codex-promo-message`, the one server text Codex 0.179.0 renders for a usage limit. It names the account, the cause and the action. Other row 14 holds (an auth probe, or auth, payment or rate cooling) carry no header and are logged as `answer=hold`, so an auth problem is never described as a usage limit. The status, error type, reset time and replay rules are unchanged. A 400 or a spend-limit code would show the text too, but each relabels a quota stop. The 400 also lets queued turns fail at once.
- The in-Codex text is English: Codex drops a header value that is not visible ASCII. QB-rendered surfaces (launch output, Claude refusals, the tray) keep the PC language.
- Every local data-plane refusal is logged with per-account reasons, for Codex as for Claude.

Not changed (user decisions pending): the move guard may still keep a conversation on a reserve-blocked account while another is eligible (F1), and a reserve on an account that was never read never moves it (F4). Evidence: `.sandbox/research/launch-refusal-explain/formal-check.md`, `in-session-design.md`.

<a id="d45"></a>
## D45. Reopen a conversation on its limited owner (2026-12-22)

Incident 2026-12-22: after a PC restart, 11 of 15 `codex-qb resume` launches were refused. Their owner account had reached its weekly limit, six days before its reset; the other accounts were draining or disabled. Conversations on the same owner that had stayed open remained readable, but a closed one could not be opened until the reset. The refusal said "Model verification did not complete. Retry after the model list refreshes", which no retry could fix, and it came only after the launcher had read every rollout header in the home (up to 17 minutes under that morning's load).

Decisions:
- Opening is not dispatching. When no eligible destination exists and only a usage limit or its own reserve blocks the bound owner, the resume opens there. The binding does not move and no placement is charged. Request-time selection is unchanged: the first request moves if an account has become eligible, or gets the limit answer with its reset time (D44).
- An eligible destination still takes the conversation as before, and the owner's catalog is then not requested. A move held by the move guard counts as no destination for the launch.
- The owner needs a menu, because the client reads it at start. Fetch it with at most half of the remaining issue budget, else use the last known one within the 24-hour bound for existing launches. With no menu, refuse with the limit and its reset.
- Refuse as before when the owner is disabled, paused, waiting for a login, on a stale link or in a payment hold, when an auth or rate hold blocks it, when an explicit model is not in its menu, and for every fresh launch.
- Name the real reason. An unusable owner's missing catalog is not a catalog failure. A failed catalog on another usable account is.
- Read only the conversation. Resume opens the requested rollout and its ancestors, not the whole home.

Alternative considered: keep refusing and only correct the message. Rejected because the user could then not even read a conversation until the reset, while an identical one that was never closed stays usable.

## D46. Offer the training choice per account (2026-12-24)

Claude Code's `/privacy-settings` refuses to open behind quota-baton: "needs a Claude subscription. This session uses ANTHROPIC_AUTH_TOKEN instead." The command needs a Claude login held by Claude Code. It then asks `api.anthropic.com` directly, not `ANTHROPIC_BASE_URL`, about that one login.

Making the command work would mean signing Claude Code in as well, which can bypass quota-baton, or handing it a credential it would send to Anthropic. It would also show one account, while a conversation can move between several.

The choice belongs to the account, so it is on the account: in the app window's account page and in `quota-baton accounts training`, which also shows every account at once and runs inside Claude Code with `!`. See C9.3. The provider does not document this endpoint, so a missing or changed answer is shown as unknown, never as a value.
