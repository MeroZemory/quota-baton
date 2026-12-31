# quota-baton architecture

## Document status

| Field | Value |
|---|---|
| Role | Architecture (how the system is built and why) |
| Lifecycle | Living design with historical MVP plans and verification notes. |
| Normativity | [Product intent](product-intent.md) explains priorities. [Decisions](decisions.md) record amendments. [Contract](contract.md) owns observable behaviour. |

## 1. Purpose and scope

quota-baton is a personal, local proxy. It lets the user's genuine Claude Code and Codex CLI sessions run across several of the user's own subscription accounts per provider. The core selects an eligible account within the requested provider and preserves affinity subject to policy. Windows has a separate tray and dashboard. Linux can run the [headless core](linux.md) independently.

In scope (MVP):
- Clients: genuine Claude Code (Anthropic Messages API) and genuine Codex CLI (OpenAI Responses API over HTTP SSE and WebSocket). This includes Codex CLI homes managed by Orca.
- Upstreams: `api.anthropic.com` with Claude OAuth accounts, and `chatgpt.com/backend-api/codex` with ChatGPT OAuth accounts.
- N accounts per provider, session affinity, quota-aware selection, refresh and re-login handling, and a tray flyout.

[D16](decisions.md#d16) retired the D8 API-key expansion plan. Upstream accounts use subscription OAuth.

Out of scope, permanently:
- Protocol translation, for example Claude models inside Codex ([D2](decisions.md#d2)).
- Clients other than genuine Claude Code and Codex CLI. A generic multi-provider gateway.
- Client impersonation of any kind: TLS fingerprint imitation, header or identity rewriting, cloaking ([D3](decisions.md#d3)).
- Remote or multi-user access. Auto-update. An orchestrator-specific API ([D4](decisions.md#d4)).

## 2. Design goals

The design goals are stated in the sections they govern: session affinity and failover before the first byte (§5, §7), single-flight refresh and a generation-guarded store (§6), quota-aware selection (§8), the tray and admin API (§10, §11), the journaled cutover tool (§12) and the metadata-only ledger (§13).

### 2.1 What quota-baton adds

- **Truthful health.** An account in the tray is green only if it can actually serve, and it shows why when it cannot.
- **Bounded memory by construction.** Nothing holds conversation history.
  - Each in-flight HTTP request keeps at most one retained copy of its body.
  - Each in-flight WebSocket message is held only until it is written.
  - Both count against one shared in-flight budget, enforced by backpressure.
- **Zero-drop UI and upgrades.** The tray can crash or restart freely. A core upgrade hands over the listener and drains live streams.
- **Native "all exhausted" errors.** The client receives the provider's own limit error with the earliest real reset time, so Claude Code, Codex CLI and the orchestrator keep their existing limit handling.
- **Right-click usage flyout** instead of a context menu.

### 2.2 Is a proxy's memory use irreducible? (R6, from Codex CLI 0.162.1 source)

No. Neither the provider's caching nor its conversation model requires a proxy to hold conversation state.

- **Prompt caching lives upstream.**
  - The cache matches on the rendered prefix and on `prompt_cache_key`.
  - The Codex `session-id` header carries the root session id, which subagents share.
  - A proxy keeps the cache warm by forwarding bytes unchanged and keeping a session on one account. It stores nothing.
- **The Codex client owns the conversation.**
  - Over HTTP it sends the full input on every turn with `store:false`. It never sends `previous_response_id` over HTTP.
  - Over WebSocket it sends incremental input (`previous_response_id`) only on the same socket. That continuation state lives in the upstream connection's memory.
  - On any close, drop, `previous_response_not_found` or connection-age limit, the client reconnects and **resends the full input** by itself.
- **Irreducible proxy state:**
  - per open socket: the glue to one upstream socket and its pinned account, plus small stream buffers that do not grow with conversation length
  - a session → account map, tens of bytes per session
- **Optional state, which we choose:** one retained request body per in-flight HTTP request, so that a limit or auth error can fail over before the first response byte without the client noticing (§5).
- **Not needed by genuine clients, so dropped:**
  - per-socket transcripts (the previous proxy)
  - synthetic prewarm
  - body rewriting
  - multiple body copies

**Measured on this machine (R7, 126 h of the previous proxy logs plus local transcripts).**

| Measure | Value |
|---|---|
| Concurrent model HTTP requests | peak 32, p95 13 |
| Open client WebSockets | peak 776, p50 309. Idle sockets pile up because Codex never closes them and the previous proxy never ages them out. |
| Codex request bodies, raw | p50 1.4 MB, p95 33 MB, p99 51 MB |
| Codex request bodies, zstd | p95 22 MB. Screenshots compress poorly. |
| Claude Code request bodies | p50 ~0.8 MB, p95 ~6 MB; API ceiling 32 MB; always uncompressed |

What a design needs follows from those numbers:
- One compressed body per in-flight request needs about 33 MB typically and about 290 MB at p95 load. Bodies are released at the first response byte, which makes the real figure lower still.
- Adding one decompressed transcript per open WebSocket, which is the previous proxy's behaviour, needs 0.7–3.9 GB at the current socket count. That reproduces the previous proxy's observed 3.6–4.2 GB.

**The real constraint is correctness, not memory.**
- Codex replays these items verbatim on every turn and never strips them: encrypted reasoning (`reasoning.encrypted_content`), remote-compaction blobs and file ids.
- If another ChatGPT account rejects them, every later turn of a session that changed account fails.
- The evidence is contradictory.
- For Claude, thinking-block signatures carry the same question. The previous proxy never stripped them across accounts and saw almost no 400s, which is weak evidence that they are portable.
- **New evidence (R8 I-16):** three Codex compaction blobs were rejected with `thinking_signature_invalid` after the previous proxy lost a session's binding and served it from another account. Compaction at least appears to be account-bound.
- **V2 result, HTTP cells, day 1 (2026-10-13; `.sandbox/g1/G1-log.md`).**
  - Codex encrypted reasoning items and Claude signed thinking blocks from account A are **silently ignored** by account B: 200, and the input-token count equals the stripped body. This holds inside a tool-use turn as well.
  - The negative controls (tampered blob or signature on the minting account) are rejected with 400, so validation exists.
  - The first request after a switch is cache-cold.
  - **Scope of that result:** the tested moves completed, with token counts consistent with earlier hidden reasoning being ignored. This is not a guarantee that every model, account, reasoning or compaction item remains usable after a move. Remote-compaction blobs were not tested; R8 I-16 suggests they are rejected.
  - The WebSocket cells and the second-day repeat were pending at that HTTP checkpoint; it must not stand in for evidence about another transport or later client/model version.
- **Decision ([D10](decisions.md#d10)): relay as the genuine clients do.** Both CLIs replay these items verbatim and never strip them. quota-baton preserves them and has no hand-off rewrite. Server-side acceptance or dropping depends on the item, model and authentication path; pass-through does not manufacture cross-account compatibility.
- **Evidence clarification (2026-10-20).** Local transcript resumption, prompt-cache reuse and preserved reasoning are separate properties. Current Claude API documentation describes model, account and prefix checks; it does not certify subscription OAuth or Codex hand-offs. See the sourced [routing design supplement](account-routing-design.md#1-서로-다른-세-가지-문제). Routing controls and churn defaults are accepted under D20; forecasting remains observation-only.

## 3. Principles

- **P1 Pass-through.** Request and response bytes are forwarded unchanged. The only exceptions are the credential headers listed in contract C3 and the registered body exceptions in C4. Each exception must be justified by Phase 0 evidence.
- **P2 Bounded memory.**
  - The core holds at most one retained copy of each in-flight HTTP request body.
  - It holds each in-flight WebSocket message only until the message is written.
  - Both count against one in-flight budget (§13).
  - Response bodies are never buffered beyond the bounded commit hold (§5).
  - Conversation state is never stored.
- **P3 Stable core, volatile edges.**
  - The data plane rarely restarts.
  - The tray, config and accounts change without touching live streams.
  - Upgrades use takeover-and-drain.
- **P4 Truthful account health.** State changes are driven only by explicit upstream signals (contract C5/C6). Token expiry alone never proves health.
- **P5 Quota-aware and cache-aware.**
  - Sessions stick to their account.
  - Usage thresholds steer only new sessions.
  - A forced move happens only when the bound account becomes ineligible.
- **P6 Single owner of credentials.**
  - Accounts come from quota-baton's own OAuth flow, or from CPA in linked or adopted mode (D5).
  - Exactly one refresher exists per token family: quota-baton for owned and adopted accounts, CPA for linked ones.
  - There is one writer per account file.
  - Rotated tokens are persisted atomically before use.
- **P7 Small surface.** Two subscription provider families. No translation.
- **P8 Local only.**
  - Bound to 127.0.0.1.
  - Client-key authentication and a Host-header check.
  - The admin plane is separate from the data plane.

## 4. Processes and components

```
 Claude Code ─┐                       ┌─► api.anthropic.com        (Claude OAuth accounts)
 Codex CLI ───┼─► quota-baton core ───┼─► chatgpt.com/backend-api/codex (ChatGPT OAuth accounts)
 (Orca homes)─┘   127.0.0.1:<data>
                       ▲  127.0.0.1:<admin> (token)
                       │
                 quota-baton tray  (flyout UI, client of the admin API)
                 quota-baton CLI   (status, login, pause, takeover, wiring)
```

- **`quota-baton` binary (core + CLI).**
  - `quota-baton serve` runs the core: data plane, admin API, account manager, quota tracker and ledger. It runs as a windowless background process.
  - The other subcommands are thin admin-API clients: `status`, `login`, `pause`, `resume`, `takeover` and, later, `wire`/`unwire`.
- **`quota-baton-tray` binary.**
  - A native Win32 tray icon and flyout. It holds no business logic and talks to the core only through the admin API.
  - At startup it ensures the core is running and spawns it detached if needed.
  - Quitting the tray never stops the core unless the user chooses "stop proxy" explicitly.
- **Inside the core:**
  - `http` — data-plane listener, routing and authentication
  - `relay` — HTTP/SSE and WebSocket relays
  - `providers::{claude, codex}` — upstream URLs, credential headers, limit-signal parsing, OAuth parameters and the usage endpoint
  - `accounts` — store, state machine and refresh
  - `select` — session bindings and the selection policy
  - `quota` — usage snapshots and polling
  - `admin` — admin API and event stream
  - `ledger`
  - `guard` — in-flight budget and memory guard

The provider interface (`trait Provider`) covers:
- login parameters and token exchange
- refresh
- building the upstream request (URL and credential headers)
- classifying upstream responses and stream events
- parsing usage headers and events
- polling usage

The provider boundary keeps credential refresh and quota semantics specific to each provider.

## 5. Data-plane request lifecycle (HTTP)

1. **Accept and authenticate** (contract C2).
   - Reject non-loopback peers.
   - Reject a `Host` other than `127.0.0.1:<port>` or `localhost:<port>`; this blocks DNS rebinding.
   - Reject any request that carries an `Origin` header.
   - Require the client key.
2. **Route** by method and path (contract C1). Unknown paths get 404 and are never forwarded.
3. **Admission and body retention.**
   - The body is forwarded exactly as received; `Content-Encoding` is never decoded for forwarding.
   - A **retained copy** is kept so that a limit or auth error can be retried on another account before commit.
     - Codex in API-key mode sends uncompressed bodies of 1–45 MB. Only clients using ChatGPT auth with a provider named "OpenAI" use zstd (R6).
     - So when a body larger than 1 MiB is not already `Content-Encoding: zstd`, its retained copy is zstd-compressed in memory (level 1). A body that is already zstd is retained as is.
   - **Target shape (M7b):** the body streams to upstream while its retained copy is compressed alongside ("tee"), so no full raw copy is ever held.
     - If upstream answers before the client body has been fully read, keep draining the body into the retained copy before failing over. If that copy would exceed its cap, forward the response without failover.
   - **Interim shape (M2):** read the whole body, then send it, retaining it raw. The raw bytes count against the budget.
   - Retained bytes count against the shared in-flight budget (§13). A body over `retain_max_per_request_mib`, or arriving while the budget is exhausted, is still forwarded. It just has no retained copy, so it cannot fail over. It is not rejected.
4. **Classify the session** (contract C8). The key comes from headers. The bounded body peeks that C8 allows apply to Claude bodies only. Codex bodies are never decoded on this path.
5. **Select an account** (contract C7). If its access token is near expiry, refresh it first (single-flight; §6).
6. **Build the upstream request.**
   - Copy the client headers, minus those that C3 removes.
   - Add the credential headers from C3.
   - Send the body unchanged (C4).
7. **Commit point.** Commit is the first upstream event that is not an error: the first SSE `data` event, or a non-SSE 2xx body.
   - Response headers and leading events wait in a bounded hold, at most 64 KiB and 10 s. Then they are released together.
   - This hold is separate from the rate hold (contract C6.3) and the reset hold (C7). Those wait **before** an attempt is sent, not after its headers arrive.
   - Before commit, a failover-eligible outcome (C6) may retry on another account from the retained copy. That includes an error status or an error event that arrives first.
   - After commit, nothing is retried, and errors are relayed in-stream unchanged.
   - What counts as SSE and which encoding applies is decided by one shared rule (`relay/sse_shape.rs`) for both this hold and the response observer in step 8. A `text/event-stream` body is SSE. A body with no content type or `application/octet-stream` and identity encoding is SSE when its first non-empty line, after one leading UTF-8 BOM, starts with `event:`, `data:`, `:`, `id:` or `retry:`; the hold waits for that first line within its usual bounds and decides at once when the bytes cannot start an SSE field (for example `{`). `identity` content-coding tokens are no-ops, so a repeated `identity` is identity and `identity, gzip` is gzip; two real codings are unsupported. One BOM at the very start of the stream is ignored, as the WHATWG SSE parser does.
8. **Stream the response** chunk by chunk.
   - A line scanner watches SSE events for limit and error signals (C9). It skips lines longer than 1 MiB.
   - If the response has a `Content-Encoding`, the scanner reads a bounded, streaming-decoded side copy. The relayed bytes are never changed.
   - Error bodies read before commit are decoded the same bounded way, at most 64 KiB, for classification.
   - Upstream response headers are forwarded, so the clients' own limit displays keep working.
9. **Release and record.**
   - The retained copy is released at commit, or at the end for non-stream responses.
   - The ledger, quota and binding `last_used` are updated.

## 6. Accounts, credentials, refresh

**Store.** One file per account under `%LOCALAPPDATA%\quota-baton\accounts\`.
- Non-secret metadata (provider, label, email, external IDs, plan, user state, health, generation and token timestamps) is stored in clear JSON.
- Tokens are stored in a DPAPI (CurrentUser) encrypted blob inside the same file.
- Writes go to a temp file, then `FlushFileBuffers`, then `MoveFileExW(REPLACE_EXISTING | WRITE_THROUGH)`.
- Each write increments `generation`. A writer that started from an older generation fails instead of overwriting.
- DPAPI is called with `CRYPTPROTECT_UI_FORBIDDEN` and an application entropy value. This protects tokens at rest from other users, but not from malware running as the same user.

**Credential lease, the single owner across processes.**
- A core must hold an exclusive lease before it loads accounts.
  - The lease is a named mutex plus a locked `accounts\.lock`.
  - The mutex is **per data home**: `Local\quota-baton-credentials-<h>`, where `<h>` is the first 16 hex digits of the SHA-256 of the lowercased canonical home path.
  - The lease protects one home's account files. Two homes never share owned tokens, and linked accounts only re-read CPA files.
  - A single global name made isolated test homes and the real core block each other: `LeaseBusy` failures whenever tests ran concurrently (M6a merge check, 2026-10-14).
- Only the lease holder may refresh tokens or write account and state files. A second `serve` without the lease refuses to start.
- On takeover the old core hands the lease over during drain (§14). That way the two cores never refresh the same single-use token.

**Login.**
- OAuth 2.0 with PKCE, using each provider's public CLI client registration (contract C10).
- The callback server binds the loopback addresses only, `127.0.0.1` and `::1`. The redirect URIs say `localhost`, and some browsers try IPv6 first.
- The OAuth `code` and the callback query string are redacted from all logs.
- The login is started from the tray or the CLI. The core returns an auth URL, and the tray opens the browser.
- A re-login for an existing identity (same `account_uuid`, or same `chatgpt_account_id` plus user) replaces that account's tokens and clears `needs_relogin`.
- If the Codex callback port 1455 is busy (e.g. a native `codex login`), the login fails with a clear message. There is no fallback port, because the redirect URI is fixed.

**Refresh.**
- **When it runs.**
  - Refresh-ahead: when less than 20 % of the token lifetime remains, with jitter.
  - On a 401: a refresh happens **only if the failed request used the account's current access token** (the failed-token guard). Otherwise another request has already refreshed, and the request is retried once with the current token.
- **Single-flight.** Refreshes are single-flight per account, keyed by the token that failed. They run detached from the requesting client, with a 30 s timeout.
- **Write-ahead ordering.**
  1. Persist `refresh_uncertain=true`.
  2. Send the refresh request.
  3. Persist the new tokens, then clear the flag.
  4. Only then use the new tokens.
- **Persist failure.** Keep the new tokens in memory, keep retrying the write, and never reload an older generation. The account goes to `cooling(store_error)` and the tray shows a critical warning.
- **Write-ahead save failure** (the `refresh_uncertain=true` write fails, M1b review SF2): do **not** send the refresh. Keep serving with the current access token while it is valid, and show the attention badge. Requests are never failed because of this. The account goes to `cooling(store_error)` only when the current token can no longer serve.
- **A 401 while a rotated token is pending persistence** carries a token that is no longer current. It changes nothing (SF4).
- **Errors are typed by the JSON error code.**
  - **Terminal:** `refresh_token_invalidated`, `refresh_token_reused`, `refresh_token_expired`, `refresh_token_revoked`, `invalid_grant`, or any 401 from the token endpoint. The account becomes `needs_relogin` at once, with no retry.
  - **Uncertain:** a transport failure after the request was sent, or a crash while `refresh_uncertain` is set. The refresh token may already be consumed.
    - Keep serving with the current access token.
    - **Retry only when the current access token can no longer serve** (M1b review MF1/SF1). That means it is within 10 min of expiry, or a 401 arrives for the current token. There is no fixed-interval retry, and no immediate retry after a restart, even when the original refresh-ahead point has already passed. The possibly consumed refresh token is thereby used as late as possible.
    - A terminal code on that retry means `needs_relogin`.
  - **5xx or 429:** back off and retry while the access token stays valid and is not rejected.
  - **Unknown 4xx:** back off like 5xx. After 3 in a row, the tray shows an attention badge. These never trigger an automatic `needs_relogin`.
- **A 401 after a successful refresh** is not proof of death. The account goes to `cooling(auth)` for 15 min, doubling up to 4 h, and a probe request runs when the cooldown expires. Only the terminal conditions above, and revocation 401s (C6 row 4), demand a browser re-login.

**Import from CPA** ([D5](decisions.md#d5)).
- `quota-baton accounts import cpa` reads `~/.cli-proxy-api/auths/*.json`. It maps the fields as follows:
  - Claude: `access_token`, `refresh_token`, `expired`, `email`, `account_uuid`, `organization_uuid`
  - Codex: the same tokens plus `id_token`, `account_id` and `plan_type`
- It writes one quota-baton account per identity: DPAPI-encrypted, `user_state=disabled` unless listed in `--activate`.
- **No token rollback.** A re-import compares the file's `last_refresh` (tie-break `expired`) with the stored token.
  - Newer → update.
  - Equal → may update.
  - Older → skip the token write and report why.

  An explicit `--activate` still applies its `user_state`. No path, linked reload included, ever replaces a token with an older one.
- It prints metadata only, never token values.
- **Linked mode** (default).
  - The account never refreshes. Before the access token is within 10 min of expiry, and once on any 401, the core re-reads the CPA file with the same identity.
  - It matches by `account_uuid`/`account_id` + email, not by filename, because CPA renames files on re-login.
  - CPA writes files non-atomically, so a partial or unparsable read is retried up to 3 times, 200 ms apart.
  - If the file holds no newer token by expiry, the account goes to `cooling(link_stale)`. The tray then shows "CPA is not refreshing this account".
- **Adopt** (`POST /accounts/{id}/adopt`, driven by the `retire-cpa` command; D17).
  - It runs in the core under the credential lease. The tokens come from the first of these that applies:
    1. CPA's file for the same identity, matched as in linked mode, when it exists and parses
    2. the newest copy the user points at (CPA backups), ordered by `last_refresh`, with ties broken by `expired`
    3. the stored tokens
  - The id never changes. `cooling(link_stale)` becomes `ready`, and `auth_failures` and `auth_probe_pending` reset.
  - It is refused while CPA can still refresh the account: the CPA process is running and the file is loadable (`*.json` in CPA's auth dir).
  - From then on the account is owned like an OAuth login. A verify-refresh may run at once; otherwise refresh-ahead runs normally.
- 사전 갱신 대상은 QB가 직접 등록하거나 인수한 계정이다. 스케줄러와 갱신 직전 검사 모두 계정의 `user_state`나 `drain`으로 대상을 거르지 않는다. 새 대화 받기를 중단한 계정도 기존 대화에 유효한 인증이 필요하기 때문이다. `linked`와 `needs_relogin`은 제외한다. 수동 갱신과 인수 검증에서는 계속 계정의 `drain`을 확인한다. 코어가 갱신을 중단하거나 후속 코어에 권한을 넘기는 절차는 별도로 적용한다.
- **retire-cpa and restore-cpa** are part of the cutover tool, with the journal `journal\retire-cpa.json`, resumable per step. D17 gives the order and the safe-stop rule.
  - CPA writes files with truncate-then-write, so a file that fails to parse after the stop is a torn write: adopt from the store and warn.
  - The retired files are renamed `*.json.retired`, because CPA loads and watches only `*.json`.
  - They are never restored except by `restore-cpa`, which writes quota-baton's current tokens first.
- **Never silently imported:** other apps' homes. Native Codex/Claude homes require the separately confirmed D18 takeover below; they are never linked.

**Warned account takeover** (D18, C11).
- The lease-holding core inspects native `auth.json` or `.credentials.json`, then commits only the confirmed unchanged source. Claude's native token envelope has no identity: the existing access token makes a bounded, non-refresh OAuth profile GET. Failed identification refuses the operation. Owner detection is best effort; it cannot prevent another app from starting after the check. The warning and 120-second file-age guard remain required.
- A durable per-operation journal records the source file identity/hash, target generation and DPAPI-protected candidate. The account record carries a private receipt: installed, ready, started, finished, or superseded. Ordinary credential reads and refreshes are fenced until verification has a durable outcome. Source retirement uses the proven file handle and never replaces an existing destination.
- Verification runs through the same detached D17 gate and shared client. Started is written atomically with refresh uncertainty; rotated credentials and finished are written atomically together. Commit replay and startup never present a started operation's token again. An unknown result keeps its fence; a fresh, same-user OAuth login can atomically supersede it while preserving the original id, bindings and history. Late responses and pending writes from the superseded operation are discarded even if access-token bytes are unchanged. This takeover recovery fence is separate from ordinary D17 uncertainty retries.
- A never-published intent does not pin a later inspection to a stale account generation. Published/consumed operations retain replay tombstones, including a kept source. Re-login retains the persisted identity and id after independently resolving the same canonical user; it never merges different known users merely because workspace and email match.

## 7. Selection and session affinity

**Session key.**
- Derived from client headers (contract C8).
- **Claude Code:** session and agent ids. A subagent's key carries its parent, and an unbound child inherits the parent's account.
- **Codex:** the `session-id` header. It carries the root session id for subagents too, which is also the prompt-cache key, so one key covers the whole session family.

**Binding table.**
- Maps a session key to its account and `last_used` time. The LRU cap is 20 000.
- Every HTTP request and every relayed WebSocket `response.create` updates `last_used`.
- A binding that an open pinned socket references is never expired or evicted.
- Lifetime follows the cold-point rule in contract C7. The idle time is measured from the end of the last response.
- Persisted write-behind (at most 60 s late) to `state\bindings.json`, . Flushed on drain and exit, and exported to the successor on takeover.
- A WebSocket connection is additionally pinned to one account for its whole life.
- **Unbound requests** (no key derivable, C8) stay on their family's last-used account until it becomes ineligible. They never move per request.

**Policy.** The full algorithm is contract C7.
1. If the bound account is eligible for this request, use it.
2. Otherwise, if the parent's account is eligible, use it and bind.
3. Otherwise choose among eligible accounts:
   - Placement is serialized. It applies the gate to projected usage: the last observed usage plus an allowance for each request in flight.
     - 5-hour usage must stay below 90 %.
     - Weekly usage must stay below 90 %, or below 98 % within about 5 h of that account's weekly reset.
   - Among accounts that pass, the **soonest weekly reset** comes first ("use it before it resets"; the same ordering as the orchestrator's ADR-0040). Resets within 3 h of each other count as tied and are broken by the soonest 5-hour reset.
   - If none passes, take the account with the most headroom.
   - Bind the session to the chosen account.
4. If no account is eligible, return the all-exhausted response (C6).

No user-maintained priority order exists. The only manual placement setting is **drain**, which takes no new sessions while existing ones stay.

The gate never moves a bound session. This avoids gate-driven oscillation; it is not a general guarantee against moves under changing failures or load. C7 is authoritative: a bound session can move in three cases:
- **Forced:** its account enters `cooling`, `needs_relogin`, `paused` or `disabled`. A quota limit that resets within 60 s holds the request instead of moving it.
- **Idle review:** at the cold point, only when its current account fails the gate or is at its spreading threshold (C7, D15). One hour idle is an operational threshold, not proof of expired cache or safe opaque-state portability.
- **Overload:** bounded moves at the next request boundary under C7.1. Discretionary moves are subject to the C7.1 dwell, revisit, group and provider guards. A remaining guard veto retains an unexpired overload mark; forced moves are recorded and unbudgeted (D20 §4).

Why not switch a session back as soon as the preferred account recovers? Each switch makes one turn re-read the whole context without cache.
- Claude API documentation describes workspace/organization cache isolation. Subscription-account sharing is not established by that API rule; the tested V2 moves were cache-cold.
- API cache-read/write price comparisons illustrate why cold input can be expensive, but do not determine subscription quota debits or establish a fixed number of warm turns per move. Actual cache fields, model/path and quota observations must be measured separately.
- Codex switches measured cheaper on this machine: 88 % cache hits after a switch versus 95 % before (R6 §3.2).

These are cache-preservation heuristics, not a proof of a token-optimal policy. Routing new sessions toward soon-expiring quota is intended to reduce unused allowance, but does not account for all future demand. The [routing design supplement](account-routing-design.md) proposes bounded churn controls and shadow forecasting before any placement change.

Tuning items, revisited with shadow-run data rather than designed up front. The ledger logs every move, the weekly % left unused at each reset, and the forced moves per gate crossing (C7).
- A 5-hour gate informed by burn-rate observations. Subscription percentage points cannot be assumed to have a stable token or dollar conversion; forecasting needs uncertainty, account-level attribution limits and a fallback.
- The herd of cold turns when a busy account exhausts.
- Whether the actual Claude Code/authentication path uses a known cache lifetime. Do not shorten the idle threshold or call rebalance free based only on API TTL examples.

## 8. Quota tracking

Each account keeps a usage snapshot: one entry per window (`5h`, `7d`, and named buckets such as Claude `7d_oi` or Codex metered limits). Each entry holds `used_pct`, `reset_at` and `status`, plus `plan`, `credits`, `source` and `observed_at`.

**Passive sources.** These are free and arrive with traffic:
- Claude `anthropic-ratelimit-unified-*` response headers
- Codex `x-codex-*` response headers
- Codex WebSocket `codex.rate_limits` events

**Active polling.** Codex uses `wham/usage`; Claude uses the OAuth usage endpoint, pending verification V5.
- **When to poll.**
  - C9의 정기 조회 대상에는 일시정지 계정도 포함한다. 대화 배정과 같은 요금제·결제·상태 검사를 공유하되, 대화 배정에만 `active`를 요구한다. 기본 조회 간격은 300–330초에 스케줄러 지연을 더한 값이다. 최근 관측값이 있으면 첫 조회 시각을 분산하고, 대화 배정 확인에 쓴 조회도 주기 계산에 반영한다.
  - 관측값이 없거나 10분 넘게 지났을 때는 정기 조회 대상 또는 대기 중인 활성 계정을 확인한다. 트레이나 이벤트 구독이 열려 있으면 아래의 제외 조건에 걸리지 않는 계정도 확인한다.
  - Every `cooling(quota)` account **at least hourly**, to catch early resets. One really happened on 10-10 (R3 Q2).
  - Immediately before answering C6 row 14 or row 15, for every candidate account.
- **Limits.** The minimum interval per account is 5 minutes, with jitter and backoff.
- **Exclusions.** Never poll accounts in `needs_relogin` or `disabled`.
- **No usage endpoint.** If V5 finds no usable Claude usage endpoint, a Claude `cooling(quota)` simply ends at `until` and is confirmed by the next real request.

**Proactive exhaustion.**
- Any window at or above 100 %, or `limit_reached`, moves the account to `cooling(quota, until=reset_at)` even before upstream rejects anything.
- **Credits hold:** a Codex account that would keep answering from paid credits is held unless `allow_credits` is set for it. This replaces `Watch-CodexQuota.py`.
- **Early reset:** if a poll shows a different `reset_at` and the usage is below 100 %, the account returns to `ready`. This applies the 10-10 watcher lesson.

**Claude plan metadata (R4).** The existing background scheduler separately reads `GET /api/oauth/profile` at startup, after a successful import/adopt, and no more than once per 24 hours otherwise. This metadata read includes paused and disabled Claude accounts; the usage-poll exclusions above remain unchanged. It uses current credentials and the C9 poll-401 path, an honest UA and `anthropic-beta: oauth-2025-04-20`. A separate bounded permit prevents profiles from occupying usage-poll slots. Relay requests never wait for profiles. A daily reservation survives errors and cancellation; explicit lifecycle events coalesce independently of token rotations and metadata writes.

위의 주기는 독립적으로 실행하는 프로필 조회 기준이다. 일시정지 계정도 사용량을 조회하면 그 직후 요금제를 확인한다. 다만 클라이언트 업데이트가 필요하다는 응답을 받았거나 재로그인이 필요해진 경우에는 후속 조회를 건너뛴다.

The profile identity must match the account and organization. A token/generation/source-conditional metadata transaction stores the plan without replacing concurrent edits. Account ledger events include the canonical plan. The shared login/background mapper recognizes `pro`, `max_5x`, `max_20x`, `team`, and `enterprise`; unknown tiers become null with a bounded debug label. The subscription fields and tier aliases are candidate shapes from the R4 brief, pending live verification; the official clients confirms the identity fields only. Max without a known multiplier stays null.

**Dedicated launcher admission (R4).** `wire --apply` in dedicated Codex/Claude mode also accepts an active account with account-scoped quota cooling and a persisted future quota reset, printing the local reset time in Korean. This only permits launcher creation; it does not alter health or selection. Default modes still require a currently eligible account. Missing, disabled, relogin, drain, auth/payment-blocked, and reset-less accounts do not gain this exception.

## 9. WebSocket relay (Codex `GET /v1/responses`)

Facts from Codex 0.162.1 source (R6):
- One socket per thread, reused across turns and kept open while idle indefinitely. Subagents use their own sockets.
- One in-flight response per socket.
- Every message is `response.create`. The only other client message is `response.interrupt`.
- The server ends connections at 60 minutes.

Codex's retry budget matters for every rule below:
- A handshake failure or a close during a response counts as one retry.
- After 5 retries in one request, the session switches to HTTP for the rest of its life (`responses_retry.rs:120-139`).
- A handshake answered with 429 `usage_limit_reached` or with 400 is **terminal**: no retry and no fallback (`responses_websocket.rs:559-571`, `api_bridge.rs:175-206`).

Relay design:
- **Upgrade: dial first, then answer.**
  1. Authenticate the client upgrade as in §5.
  2. Select an account from the upgrade request's session headers.
  3. Dial `wss://chatgpt.com/backend-api/codex/responses` *before* answering the client.
  4. Classify the upstream handshake response with C6 rows 2–7. Update that account's health, and fail over to the next eligible account.
  5. Only then answer the client:
     - 101 when an upstream socket is open.
     - A native 429 `usage_limit_reached` body with the earliest reset (row 14) when every account is exhausted. This is terminal.
     - 400 (row 15) when no account is usable. Also terminal.
     - 502 for a pure network failure. Codex retries it.
  - quota-baton never answers 426, because a 426 sends that Codex session to HTTP permanently.
- **Per-hop handshake.**
  - `Sec-WebSocket-*`, `Connection` and `Upgrade` belong to each leg; they are never copied (C3). Each leg negotiates its own extensions.
  - Codex offers permessage-deflate (`responses_websocket.rs:538-541`).
  - Per [D12](decisions.md#d12):
    - **Loopback leg:** deflate is always declined.
    - **Upstream leg:** a switch, `upstream_deflate`, default **off**. It is decided by an A/B measurement in M3. The expected gain is modest, because large inputs are mostly screenshots (about 1.5×). Enabling it needs a deflate-capable client, such as the tungstenite fork Codex itself uses.
- **Pin.** One client socket maps to exactly one upstream socket, pinned to one account for its life.
- **No WebSocket-over-HTTP emulation mode exists**, so there is no setting to forget. The previous proxy's default emulation mode is what made it keep a transcript per socket (R6 §5). A WebSocket client is always served by a WebSocket upstream, and an HTTP client by HTTP.
- **Relay messages in both directions with unchanged payloads.**
  - This covers text, binary, ping, pong and close, including `response.interrupt`. Frames themselves are per-hop: masking and deflate differ on each leg.
  - The relay parses upstream text messages of 1 MiB or less to read:
    - `type`
    - `status` and `error` on `error` events
    - the `codex.rate_limits` fields (C9)
    - `response.created` / `response.completed`, which mark the commit point
  - **No transcript, no `previous_response_id` state.**
- **Message memory.**
  - Codex sends full-input messages uncompressed: p95 33 MB, p99 51 MB (R7).
  - Every in-flight message counts against the shared in-flight budget (§13) until it has been written.
  - The budget is checked before the relay reads the next message from a client socket. While it is exhausted, the relay stops reading, so TCP backpressure holds the bytes instead of the heap.
  - A message already being read is completed, so one message of at most 192 MiB can overshoot the budget. The memory guard is the hard backstop.
  - Both `max_message_size` **and `max_frame_size`** are set explicitly to 192 MiB on both legs, above the largest measured body (132 MB).
    - Codex sends a full input as a single frame, and tungstenite's default `max_frame_size` is 16 MiB.
    - So both limits are needed; otherwise oversized input loops through a close, the client's retries, and a sticky HTTP switch.
  - Per-socket buffers shrink back after a large message.
- **Commit point for a WebSocket response.** The response is committed by the first upstream message for the current `response.create` that is not an error, normally `response.created`.
  - Messages that arrive before commit, such as `codex.rate_limits` or a metadata event, may be relayed. Codex discards a failed stream.
- **Failover before commit.**
  - If an `error` from rows 2 or 4–7 arrives before commit, the frame is not relayed.
  - The account's health is updated **first**, and then the client socket is closed (1012).
  - Codex retries on a new connection with full input, and the upgrade path above selects another account.
  - Each such close costs one retry. With the user's 4 Codex accounts, k exhausted accounts cost k retries and about 0.2·(2^k − 1) s of backoff. That stays within the budget because the all-exhausted case is answered terminally at the upgrade.
- **After commit,** error frames are relayed as is. A synthesized error frame MUST include `status`, because Codex ignores error frames without one.
- **The pinned account becomes ineligible while idle:** close the client socket. Codex reconnects silently on its next request.
- **Timeouts.** The upstream idle read timeout is 10 min.
  - Upstream pings reset it; Codex itself only answers pings. For Codex 0.179.0 the CLI's independent 300-second timer requires an application event. The downstream-only wait notice (C4) repeats every 240 seconds even when only pings arrive. Its 60-minute window begins with the response and cannot be renewed by pings or notices.
  - Pings are answered promptly and never wait behind large writes.
- **Idle pairs.**
  - A socket pair idle for more than `[websocket] idle_close_secs` (default 1800) is closed. The server's 60-minute limit also applies. This value must stay below `rebalance_idle_secs`.
  - Codex reconnects on its next request and resends full input. Preserving the account and session identity is intended to retain cache affinity. A new socket does not by itself prove a cache miss or a hit; upload bandwidth and observed cache/input usage must be measured separately.
  - This keeps the socket count near "sessions active in the last 30 minutes" instead of the 776 that the previous proxy accumulated.
- **Session moves to HTTP:** a proxy outage longer than about 6 s during an active request switches that Codex session to HTTP for the rest of its life.
  - So HTTP SSE support is mandatory.
  - Takeover gaps must stay in the millisecond range. Whether Windows allows that is spiked in M3; see §14.

## 10. Tray

The approved [tray v2 specification](tray-v2.md) owns the visual and interaction rules, replacing the old dual-meter layout. Korean text, native Direct2D/DirectWrite and shared HWND/WIC rendering remain.

- **Icon.** A Win32 notify icon. Error means core unreachable. Attention means a provider is unavailable or an account needs user action. Its tooltip uses the same provider verdicts as the flyout.
- **Flyout.** Left or right click opens a 360-DIP, Per-Monitor V2 popup with Windows 11 rounded corners. Light is the default; `[tray] theme` can opt into dark or system. The header and footer stay fixed, only the list scrolls, and height is capped at 80% of the work area. Esc/focus loss closes it.
- **Content.** Provider summaries lead. Each account has a short name, plan, optional semantic chip and one remaining-based binding-window meter. Other windows and model buckets appear in tooltips/menu info. Credits distinguish balance, permission and actual spending. Disabled accounts have a disclosure and enable action. Every credits enable attempt requires explicit confirmation; disabling does not.
- **Actions.** The whole row opens its menu; inline buttons take precedence, and menu icons/checkboxes share the full item target. Checkbox menus remain open. Footer settings opens a menu for the config file, logs and version. Login/delete panels retain their workflows. Notification clicks reveal the row with its menu closed.
- **Implementation.** Complete typed core state survives the client DTO. Pure projection, open-lifetime order/expansion/consent state and shared DIP geometry drive drawing, pointer/keyboard targets and UIA names. Account controls keep nonce-guarded pending state until checked metadata reloads; failures show a short row error. Admin/filesystem/shell work runs on the worker, not the window thread. A disconnected core keeps the last rows dimmed with actions disabled and settings available.
- **Updates.** The flyout subscribes to the admin event stream while open and refreshes on a slow timer otherwise.
- **Toasts** appear only for actionable events:
  - an account needs re-login
  - an account hits its limit
  - all accounts of a provider are exhausted
  - **a burst**: one client (`originator`/UA) opens more than `burst_new_sessions` (default 30) new sessions within 10 minutes. This is the signature of a runaway loop draining the pool (R8 I-40).
  - a linked account goes stale
  - the core restarted unexpectedly
- **Account notification context.** The core exposes optional `quota_notice` on each account view and emits a flat `core_warning` with `kind: "quota_notice"` when it resolves a situation. Fields are `action` (`credits`, `failover`, `exhausted`), limiting `window`, real `reset_at`, `next_account`, `earliest_account`, `observed_at`, and `model_limited`. Account references are IDs; the tray resolves their display names under the v2 label/collision rules from the same snapshot. `has_alternative` supplies the core's non-quota recovery context.
  - Failover names the actual C7 placement; an unresolved reset hold never produces a quota toast. Deferred committed-response failures resolve on later real placement. Fresh usage alone waits for traffic to resolve the action.
  - Credits require actual successful serving evidence from C9 as well as capability and permission. Preference changes alone do not notify. Model-scoped exhaustion is qualified as such.
  - The tray refreshes authoritative state after the event, uses shared names, calendar formatting and core context across row reasons and balloons, and debounces each account/action for 30 minutes. "All accounts reached their limit" is the exception: it is announced once per provider per unchanged state, and the last announced state survives a tray restart (`docs/tray-v2.md` §15). Queued text follows updated authoritative targets and resets; delivered messages stay debounced.
- **Supervision.**
  - The tray polls the core's health every 10 s.
  - If the core is unreachable for 30 s and its process is gone, the tray restarts it with backoff (5 s doubling to 5 min) and shows a toast. The previous proxy died silently three times with no supervisor (R8 I-03).
  - The tray never kills a live core.
- **Autostart.** The tray starts at logon through `HKCU\...\Run`, but only after cutover approval.

### App window

`quota-baton-app.exe` (`crates/qb-app`) is a normal, single-instance window: Tauri 2 on WebView2, showing the files in `crates/qb-app/ui`, which are compiled into the program. The tray opens it from its menu, an account or key row, a notification or a double-click, and names the place to show. Closing it ends its processes and leaves the tray and core running. Nothing opens these screens in a browser. Only window geometry is persisted, in `state/ui.json`.

The page has no IPC commands and no network access. It asks its own process at `/api` for one of a fixed set of operations, and that process holds the admin token and calls the [C11 routes](contract.md#c11-admin-api); see `qb_tray::app`. The two programs find each other by a window property that names the data folder, and pass routes and fixed requests as window messages. What needs the tray stays there: taking over another app's sign-in and opening the settings file or log folder.

Session statistics and folder basenames are bounded core memory. The relay strips the local label before capture or forwarding, including WebSocket admission. Codex model evidence comes from upgrade/redial response headers and valid WebSocket response.create turns, without decoding HTTP bodies. A turn publishes its requested model; missing or unsafe model evidence preserves the known value. Later upgrade/redial response-header observations retain their update path. Claude filename lookup is lazy, filename-only and bounded under `%USERPROFILE%\.claude\projects` (on by default; `[dashboard] resolve_claude_project = false` disables it); it never reads transcript contents. Synthetic homes and testkit builds never discover the real profile. The Claude launcher merges its ASCII-encoded basename into the child environment only, replacing the brief's settings.json transport so folder labels never persist to disk. `codex-qb` sends no launcher label; Codex folder labels come from turn metadata. A client settings override can suppress it; filename resolution remains the fallback. No per-launch settings or label scratch file is written.

Usage charts retain the observed series. Their number tables use bounded representative rows when history is large, and say so when part of the history is missing.

Activity aggregation and usage retention are typed, bounded, written behind and flushed during lifecycle shutdown. Labels and the detail-only original-ID prefix never enter those archives or the ledger. Restored bindings do not fabricate lost counters.

## 11. Admin API

The admin API listens on `127.0.0.1:<admin>`, a separate port, and applies the same Host and Origin checks as the data port. It requires a bearer admin token, stored in a user-ACL'd file.

It carries:
- health and state
- the event stream (SSE)
- the login flow
- account actions
- usage refresh
- lifecycle: drain, takeover and shutdown, including the credential-lease handover
- a debug-only account pin, used by Phase 0

Details are in contract C11.

## 12. Persistence layout (`%LOCALAPPDATA%\quota-baton\`)

| Path | Content |
|---|---|
| `config.toml` | Small user settings: ports, gates, and the per-account `drain` / `allow_credits` (C12) |
| `accounts\*.json` | Account metadata plus the DPAPI token blob, one file per account |
| `accounts\.lock` | Credential lease (§6) |
| `state\quota.json` | Last usage snapshots, so the tray is not blank after a restart |
| `state\bindings.json` | Session bindings. Written behind, at most 60 s late (§7). |
| `ledger\YYYY-MM-DD.jsonl` | Per-request metadata, no content (§13) |
| `logs\` | Rolling logs with redaction |
| `admin.token`, `client.key` | Local secrets, user-ACL'd |
| `cache\codex-models.json` | Last good Codex model catalog |
| `journal\wiring.json` | Original values for reversible client wiring (cutover tool, M8) |

## 13. Observability and self-protection

- **Logs.**
  - Structured logs with a redaction layer. Never logged: Authorization values, tokens, keys, OAuth codes and callback queries, and bodies.
  - Rotation is daily, keeping 7 days and at most 50 MB.
- **Ledger** (from M2).
  - One JSON line per request with: time, request id, family, route, account id, session hash, model (when known without decoding), `originator` and `User-Agent` product token, status, upstream status, time to first byte, duration, bytes in and out, attempts, outcome.
  - It identifies who sends what during the shadow run (O11).
  - It also records one event per token refresh attempt and per linked reload: account, trigger, outcome code, and new expiry. No token values. Three Codex token families died within a week for unknown reasons (R8 I-06), and these events make the next one diagnosable.
  - Retention: 31 UTC days (today and the 30 before it) or 500 MB, whichever comes first.
- **Shared in-flight budget**, `inflight_budget_mib`, default 384. It covers two things:
  - retained HTTP bodies
  - in-flight WebSocket messages

  The budget is an admission and backpressure check, not a hard heap cap; the memory guard below is the hard backstop.

  Retained copies are capped at 64 MiB per request. When the budget is exhausted:
  - HTTP is forwarded without retention, so it has no failover.
  - WebSocket reading pauses, which applies backpressure.
- **Memory guard.**
  - Private bytes are sampled every 10 s.
  - Above the hard limit (default 1 GiB), until memory recovers:
    - new requests get 503 with `Retry-After`
    - reading pauses on every client WebSocket
    - the tray shows a warning
  - Existing streams are never killed.
- **Timeouts.** Connect 10 s; response headers 5 min; idle read 10 min.
- **Shape capture** (Phase 0 only).
  - Compiled in only with the `shape-capture` cargo feature **and** `debug_assertions`. A release build with the feature fails to compile.
  - Enabled per run with `serve --capture-dir <dir> [--capture-limit N]` (default 50 requests, then off).
  - `<dir>` must already exist and its path must contain a `.sandbox` component. Otherwise `serve` refuses to start. Capture output is never tied to `QB_HOME`.
  - It records header names; header values from an allowlist only (beta lists, versions, `originator`, the UA product token); and body key names to a bounded depth. It never records session, installation, account or turn-metadata values.
  - Output goes under `.sandbox\` and is included in the A5 secret grep.
  - It is a declared exception to "Codex bodies are never decoded".

### Decision-tape replay operations

The recording boundary preserves the model value received by the native chooser: `None` for null/absent input, otherwise the literal string within the existing96-byte bound. Empty strings and the string `"null"` are distinct from `None`; model families/versions are not inferred by the codec. Native window origins, including the transient cooling label `observed`, are source-enumerated and checked against the tape grammar. Field-specific finite refusals diagnose the remaining projection limits without storing offending values. Old broad refusal codes remain readable, and erased historical inputs are never reconstructed.

Run each sealed epoch through native `debug selection-run --epoch <epoch> --out <run.json>` and `debug permit-run` independently. Match the executing reference binary hash to the header; source association additionally needs the installation receipt. Keep each epoch's InitialWitness and identity domain. Aggregate counters only after those checks; never join opaque account/session names across epochs or fill refused inputs from the current profile.

Selection and permit have different readsets and not-comparable counters. Selection includes supplied candidate/source rows and placements; permit includes source/target facts. Check each kind's unchanged 1% cap in every epoch before an aggregate verdict. Comparable-record identity does not waive refusals, loss, missing witnesses or missing candidate facts. State observation spans and inter-epoch gaps separately.

Register a power target before building, execute the independently changed source on all intended epochs and require exactly the registered difference. Retain source restoration and input hashes. Multiple per-epoch controls do not alone prove one aggregate fault. Reference-versus-itself is a baseline/comparator control, not a real candidate verdict; the weighted candidate needs schema9 measured-capacity inputs.

Census distinguishes allowed outcomes, readable raw proposals, commit markers and completed rebind markers. History snapshots repeat observations. A raw return match does not prove guard reach; erased move history stays unknown. Broad quota/model refusal codes narrow source paths but cannot recover an omitted historical literal or establish an external cause. The real24h gate report in the milestone records demonstrates these limits.

## 14. Lifecycle and upgrades

- **Startup order.**
  1. Acquire the lease.
  2. Load accounts and state.
  3. Then bind the listeners.

  A request never reaches a half-initialised core; the previous proxy returned startup 400s (R8 I-04).
- **Priority.** The core runs at `ABOVE_NORMAL_PRIORITY_CLASS`, so that a saturated machine does not starve relaying or health checks.
- **Config** reloads on file change. Account changes apply immediately through the admin API.
- **Takeover.**
  1. On Windows, the successor checks the native credential lease before requesting listener export. A free lease uses ordinary startup; the temporary check is not ownership, and common startup still acquires the authoritative store lease. A busy lease keeps the authenticated transfer path.
  2. The incumbent exports both listening sockets through a one-use, PID-bound capability. It retains the recipient process handle and a fresh nonce. The successor imports the sockets before requesting drain.
  3. The old core stops refresh-ahead and 401-triggered refresh, stops account/state writers, freezes quota and bindings, and exports the bindings. A 401 already in flight is relayed unchanged without refreshing or changing health.
  4. After durable drain preparation, the old core releases the credential lease while retaining its acceptors. The successor acquires the lease, loads accounts, imports bindings and starts serving. It acknowledges readiness over the retained authenticated connection to the incumbent.
  5. The old core then closes its acceptors. An ordinary request not yet dispatched may forward its original body only after successor readiness and old data-listener closure. Box- or launch-scoped authority is not forwarded; those callers receive a retryable refusal. Already dispatched responses finish on the old core.
  6. WebSockets close with 1001 after their current response. The old core exits when idle or at the drain timeout (default 30 min).

  Managed launch handover is capability-negotiated on the authenticated loopback drain response, separate from durable bindings. Full launch maps and existing token-digest associations stay memory-only. The encoder reserves its bounded allocation; the successor reads fixed-length HTTP directly into one wiping buffer, rejecting ambiguous framing and replies over 16 MiB before parsing. Partial typed fields wipe on refusal. A prepared grant set owns the wiping payload until native binding import succeeds; only then is the registry committed and attached before listeners serve. Source activity and elapsed downtime preserve retention and expiry. Unknown Box epochs are omitted, never converted to unscoped grants. Legacy fallback retains real C8 rows and removes orphan provisional rows. Ordinary heap/runtime library scratch is not a guaranteed-erasure boundary; no disk/log sink for these grants is introduced. The first upgrade from an incumbent without this exporter cannot recover its missing grant associations and retains legacy relaunch behavior; continuity starts between patched incumbents and successors.

  A failed durable preparation retains the old lease and cannot publish readiness. A later explicit attempt can replace only an unready grant whose original recipient is proven dead, using a different PID and nonce. A ready or live grant cannot be replaced.
- **Listener continuity.** Windows uses `WSADuplicateSocketW`, retains descriptor owners through registration, and drops them when the corresponding acceptor closes. This avoids the close/rebind interval left by the earlier M3 path. Explicit `404` from an older incumbent uses the legacy drain/bind path; that first upgrade does not claim listener overlap. Cold startup and legacy binding still retry an occupied port for up to 2 s. Linux keeps its socket-preserving managed reload; see [Linux lifecycle internals](linux-internals.md).
  - A WebSocket gap longer than about 6 s moves active Codex sessions to HTTP permanently (§9).
- **Configuration** stays deliberately small. Behaviour fixes go into code, with tests, never into config knobs.

**Dedicated launcher upgrades (R3.2).** `codex-qb` and `claude-qb` set the terminal title to their command name, a middle dot and the current folder name. Dedicated Codex disables its own title management with `[tui] terminal_title = []`; dedicated Claude sets `CLAUDE_CODE_DISABLE_TERMINAL_TITLE=1`. Launchers preserve argument forwarding, the child exit status and the caller's console codepage.

An existing completed wiring journal supports a read-only upgrade preview and `wire --apply`. Only changed dedicated configuration/settings and launcher files are replaced. Configuration transforms use current owned bytes and preserve unrelated settings. User-edited content needs `--force`, which never bypasses file identity or reparse checks. Current transformed connection values must still match the saved key/port plan before any mutation. Each replacement journals its old identity/hash and protected new payload before staging; recovery accepts only the exact old or staged new object. The final entry payload/hash/identity are published together, preserving the original unwire backup. Pending replacements are checked before unwire removes anything. Proven publication scratch hardlinks can be cleaned without replaying optional actions. Completed-install upgrades do not replay autostart, CPA tasks or session-home actions. Legacy journals lack a final completion bit: when their file steps are already complete, optional actions are left as they are rather than guessed and replayed.

**claude-qb main-conversation cache lifetime (R5, D40).** At every launch the Windows `claude-qb` launcher checks whether the user chose a prompt cache lifetime in any source Claude Code honours: the three TTL environment variables, user, project and local settings (`promptCacheTtl` or a TTL variable in `env`), any managed source, a hand-edited dedicated settings file, or `--settings`/`--setting-sources` arguments. Only when none is visible and the decision is `1h` does it set `CLAUDE_CODE_PROMPT_CACHE_TTL=1h` and the marker `QB_PROMPT_CACHE_TTL_SOURCE=launcher` in the child environment; subagent lifetimes are never set. A marked `1h` inherited from an outer launcher is re-judged and removed when not injecting; a lone marker is removed. Unreadable settings, an unreadable or incomplete or retained journal, or a `--settings` path other than the recorded one mean no injection. A fresh dedicated install records `claude_main_cache_ttl` in the wiring manifest (default `1h`). On an existing installation, `wire --claude-main-cache-ttl <1h|default> --apply` atomically records the explicit choice in `journal/claude-main-cache-ttl.json` before any file refresh. Without this file the launcher reads the manifest field, which can be absent on older installations. Refresh and `--force` preserve the choice. Schema 3 clients may keep the manifest open while the choice alone changes. See [D40](decisions.md#d40).

**Codex session moves (R9, D21 panel 2).** The dedicated Q home has its own SQLite databases. The staged engine in `sessions_move.rs` moves the selected root's current rollout segments and metadata; it never hardlinks a database or copies conversation files. Discovery retains every same-file-identity alias and derives transitive descendants from rollout headers, including children without SQLite rows. The current engine refuses roots with descendants, roots requiring another logical thread's ancestor records, and roots already discoverable in the target, including ancestor aliases. Family moves and exceptions that retain a moved root's public source name are not implemented.

Existing native Codex homes, `sessions` directories and `thread-writer-locks` keep their native sandbox ACLs; they are not qb-owned private state. Path pins, reparse checks, file identity and writer locks remain mandatory through database completion and recovery. Missing components are created one private leaf at a time beneath pinned parents. qb-owned journals and state retain strict private ACL validation. Before previews or confirmation, terminal progress is paused and its current line terminated. Confirmation is static, with no heartbeat; its waiting time is excluded from subsequent processing elapsed time.

A protected journal under `QB_HOME/journal/session-moves/<UUID>.json` records the file identities, hashes, original physical root IDs, selected row snapshots and map plan. Under exclusive admission and commit guards, the engine hardlinks into Q's non-discoverable `.quota-baton/staging/` (including returns to account homes), verifies the staged objects, removes every inventoried source name, then removes the root's source thread/goal rows. Only after the durable publication decision does it update the herdr session-home map, publish into target `sessions/`, apply and verify target rows and append index entries. The map change is the first post-decision operation, not a late final step. All aliases and known same-content source copies participate in inventory. Unknown hardlinks, changed identities, conflicting content or goal state refuse the operation; the last file name is never removed. Source indexes remain unchanged. Fresh target database bootstrap includes the compatible schema and migration ledger, without unrelated user rows or thread-history rows.

Managed admission checks a requested resume UUID against durable journal IDs before auto-import and again under that session's shared permit. Moves take an exclusive permit for that UUID across affected homes. An open journal refuses its logical ID and recorded physical aliases, not unrelated IDs or an unnamed fresh launch, picker, `--last`, prompt or daemon entry. For ordinary managed Codex launches, D22 additionally resolves UUID-less resume selection before catalog issuance, then passes an explicit UUID through this same admission/import flow. The metadata-only picker is paginated; `--last` uses the pinned native ordering and refuses ambiguous ties. Unsupported project configuration/worktree expansion requires an explicit UUID rather than a guessed binding. QB-owned routing/catalog overrides and account flags are handled by the managed launcher; unsupported native command/profile forms are refused explicitly. Home wiring and child-process containment remain validated. Only import (including sharing), return, bulk and an automatic move offer require native session compatibility. The historical 0.163.0 release remains qualified; other versions automatically run an isolated native capability probe (D21 amendment) with pass receipts bound to executable contents and probe revision. Unknown layouts run without persistent caching. Ordinary launches and existing-Q resumes do not run this probe. Every actual move still validates metadata, dependencies and locks; unknown database generations refuse. Observed compatibility is not executable authentication or a universal native safety guarantee.

`sessions recover <UUID>` validates recorded evidence before mutation. Before the publication decision it restores verified source ownership. If the source kept an unchanged prefix and appended bytes after interruption, recovery cancels the move as `aborted-source-kept`, removes only counted staging names, preserves current source rows/goals and retains short identity/size/time evidence without content. It does not require an operational counter change or replay the old row snapshot. After the decision, recovery only rolls forward; any unrecorded append is a conflict, with evidence retained and no success reported.

After the decision, a changed herdr entry or unavailable TxF can be resolved with `sessions recover <UUID> --resolve-map` and the exact typed word `resolve`. The new map plan is reread and durably journaled before applying it. This explicit path preserves other UUIDs under a deny-share handle and an encrypted whole-document repair intent; interruption may leave a partial map, which the persisted intent repairs on retry. Unexpected replacement/content is preserved as a conflict. Ordinary map updates remain TxF-only. `doctor` is read-only: it reports wrong-home rows, unjournaled staging files, unreferenced Q ancestors and missed descendants, using IDs and paths without conversation or goal text. Original physical IDs retained in journals anchor history-base descendants even after root headers disappear. Referenced ancestor aliases and explicit legacy shares are recognized.

`sessions return` and `unimport --apply` for staged moves use the same protocol to transfer Q's **current** rollout and thread/goal state to the original home (or `return --to`); they do not restore the old import snapshot. They require move confirmation and retain the same descendant, ancestor and conflict refusals. Legacy/share imports retain their existing journal-based cleanup path. Sharing through `--keep-source` is explicit: rollout hardlinks share appended bytes, while per-home SQLite metadata remains independent.

Raw native Codex bypasses managed admission. Protection claims for the old home are limited to scenarios that pass actual native tests on the pinned version. In particular, raw Q ancestor-only resumes and stale picker/path behavior remain evidence-bound; synthetic tests, file locks or a matching version string alone establish no universal safety claim. The panel 2 boundaries in D21 remain authoritative.

Discovery decodes only the first zstd frame/metadata line of compressed rollouts, with separate 4 MiB decoded-header, 8 MiB input and 8 MiB decoder-window bounds. Readable headers participate in logical/physical, fork and history-base dependency inventory. Mere compressed presence never refuses a move or fresh launch. An unreadable compressed name refuses a move only when its filename UUID belongs to the moving thread's known relation graph; doctor separately reports unreadable paths. A read-only import invocation may cache bounded metadata snapshots until it returns; mutation and apply plans never use that cache. A file identity presented under different physical rollout IDs is rejected before mutation.

Mutating filesystem operations retain parent guards. They couple strict directory opens while walking ancestors, then keep an empty delete-on-close anchor in the owned publication directory. The undeletable child prevents an empty-directory reparse retag while relaxed directory sharing permits hardlink and rename publication. Read-only discovery and dry runs create no anchors.

## 15. Technology

Rust, with one workspace and two binaries ([D6](decisions.md#d6), pending confirmation).

| Concern | Choice |
|---|---|
| Runtime | tokio, multi-threaded |
| Data-plane and admin servers | axum / hyper |
| Upstream HTTP client | reqwest with rustls, streaming bodies, no automatic decompression; standard configuration (no fingerprint shaping) |
| WebSocket | tokio-tungstenite. If D12 enables upstream deflate after the M3 measurement: a permessage-deflate-capable tungstenite, e.g. the openai-oss-forks fork that Codex uses |
| Windows APIs | the `windows` crate: DPAPI, Shell_NotifyIcon, Win32 windows, Direct2D/DirectWrite |
| Config | serde + toml |
| Logs | tracing with a redaction layer |
| Secrets | zeroize / secrecy |

Crates:
- `qb-core` (library)
- `quota-baton` (binary: serve and CLI)
- `qb-tray` (binary)
- `qb-proto` (admin API types)
- `qb-testkit` (fake upstreams and fault injection)

## 16. Verification

### 16.1 Phase 0: the protocol facts that gate the design

Phase 0 runs against the real upstreams on a **shadow port (10200)**:
- One interactive session is pointed at quota-baton through its environment only. Global client config is not touched.
- It uses accounts the user logs into through quota-baton, following [D13](decisions.md#d13).
  - Log in **one account at a time**, starting with the main accounts already in use: Claude `acct-alpha`, Codex `acct-alpha`, then Codex `hello.sample-acct`. Claude `hello.sample-acct` is added only when a pair is needed.
  - After each login, confirm that the same account still works in CPA before adding the next one (O10).
- **Credit guard.** The Codex plus accounts can keep serving by spending paid credits, and the credit hold only arrives in M5. Until then:
  - Before each test run, check the account's usage with quota-baton's own usage poll (V5, which therefore runs first in G1). The CLI's `/status` shows nothing in API-key mode (R8 I-37).
  - Do not run tests on an account at or above 80 % of any window.
  - Stop if usage reaches 95 %.
- Wire shapes are recorded with the `shape-capture` build (§13).
- The decision rule for each test is written down before it runs.

| Id | Question | Outcome → decision |
|---|---|---|
| V1 | **Claude pass-through.** Does Claude Code's request, unchanged apart from the C3 credential headers, succeed on an account token? Record whether Claude Code sends the following to a custom base URL: `X-Claude-Code-Session-Id`, `-Agent-Id`, `-Parent-Agent-Id` (main, subagent and count_tokens requests), `metadata.user_id`, `diagnostics`, a billing `cch` value, and `Accept-Encoding`. | **Pass:** the Claude half proceeds. **Upstream rejects the identity or signature:** if the fix would require writing the serving account's real `account_uuid` and no client signature covers the body, it becomes candidate E4. If it would require computing a client signature, it is **infeasible under D3** and escalated to the user. **Header absent:** the C8 fallbacks apply. |
| V2 | **Account portability.** Procedure below. | Done for HTTP on 2026-10-13: foreign items are silently ignored, so [D10](decisions.md#d10) is pass-through. The WebSocket cells and a second-day repeat are confirmation only. |
| V3 | **Codex pass-through, default home** (`~/.codex`: built-in OpenAI provider, API-key auth; the user does not use Orca homes, 2026-10-13). Does the request, unchanged apart from C3, succeed? Is a routing hint needed? | **Pass:** proceed. **Fail:** the user chooses between candidate header exception H3 and rewiring the home to a passing shape at cutover. |
| V4 | **Codex WebSocket relay.** Check on the wire what R6 found in source: a close during a response leads to a reconnect and a full resend, and an idle close leads to a silent reconnect. Also check that a 429 `usage_limit_reached` or a 400 on the upgrade is terminal, and the deflate negotiation on each leg. | **Pass:** proceed. **Fail:** redesign §9 before M4. |
| V5 | **Usage endpoints** (`wham/usage`, Claude OAuth usage): exact shape, required headers, an honest `User-Agent`. | The parsed snapshot matches the CLI's own `/status`. If there is no Claude endpoint, use the fallback in §8. |
| V6 | **OAuth login and refresh** for both providers, with an honest `User-Agent`. | Tokens obtained and the refresh token rotates |
| V7 | **Pass-through of** `/v1/alpha/search`, `/v1/images/*` and `/v1/models?client_version=`. `/v1/responses/compact` is dormant in Codex 0.162.1, so it stays an untested pass-through. | 200 from the real client |
| V8 | **Genuine Codex WebSocket rate limit** (D14, contract C6.3). Record which of these occur: a handshake 429, an error frame with or without `headers`, `response.failed` with `rate_limit_exceeded`, or a close. Also record whether the socket stays usable afterwards. Observe it opportunistically, from the ledger and from captures of real traffic, rather than by provoking it. | Confirms which C6.3 WebSocket case applies. Until then, all four cases are implemented. |

**V2 procedure.**

It is run with the debug pin (C11). The HTTP cells run right after M2, and the WebSocket cells after M3 as confirmation only.

1. **Matrix.**
   - Run each Codex cell over HTTP, and repeat a subset over WebSocket.
   - Pairs, run in both directions:
     - Codex: `acct-alpha` ↔ `hello.sample-acct` (plus ↔ plus).
     - Claude: `acct-alpha` ↔ `hello.sample-acct`.
     - A plus ↔ free cell is added only if the user later adds a free account.
   - Use one model that every plan in the pair can run, with the same effort and headers, so that "model not supported" cannot cause a false negative.
   - Switch both at a turn boundary and in the middle of a tool loop.
2. **Codex cells.**
   1. Build a session of at least 3 turns with reasoning on account A, and capture the full body of the next request.
   2. **Presence check:** the captured body contains `encrypted_content` minted on A: reasoning items, compaction items, and any encrypted message parts, each counted separately. With zero such items, the cell is invalid; it does not count as a pass.
   3. Send the captured body four ways:
      - **Positive control:** to A unchanged. It must succeed.
      - **Test:** to B, changing only the C3 headers.
      - **Stripped control:** to B with every `encrypted_content` item removed. This separates an account-level rejection from a blob rejection.
      - **Negative control:** to A with one byte of one blob flipped. This shows what a rejection looks like. If the server accepts the flipped blob, the cell proves nothing.
   4. **Silent-drop check:** compare `usage.input_tokens` between A and B for the identical body.
   5. **Compaction cell:** plant a canary fact, trigger a remote compaction (the provider must be named "OpenAI"), then ask for the canary on B.
3. **Claude cells.** Run a tool-use loop with thinking on A, so that a signature is actually validated.
   - Replay the request to A, to B, and to B with the thinking blocks stripped.
   - Tamper with a signature on A, once in an earlier turn and once in the current turn, to learn which blocks the API validates.
   - Record `context_management`.
4. **Repeat** the whole matrix on a second day.
5. **Decision rule.** A family is **portable** only if every valid cell passes and its negative control fails. Any explicit rejection or silent drop marks that family **not portable**.
6. **Watching for change.** The ledger records upstream error codes (C6 row 12b), so a future server change that starts rejecting foreign items becomes visible.
7. **Data handling.** Body captures for V2 contain conversation content and are therefore made only with the separate Phase 0 tool. That tool writes only under `.sandbox\` and deletes its output after the decision is recorded.

### 16.2 Fault injection (`qb-testkit` fake upstreams)

Each row of contract C5 and C6 has a test. In particular:
- 429 with a reset
- a `token_revoked` / invalidated-token 401
- a stale-token 401 racing a refresh: no health change
- a 401 after a successful refresh: `cooling(auth)`, not `needs_relogin`
- refresh `refresh_token_invalidated`
- a crash while `refresh_uncertain` is set
- 403 with an unknown model, on two accounts in a row
- 404 thread not found
- 5xx, 529 and 507
- connect failure
- an error event before commit, and a drop after commit
- a WebSocket handshake answered with 429 / 400 / 502
- a WebSocket pre-commit error that leads to health being recorded, then a 1012 close, then a reconnect on another account
- all accounts exhausted, on HTTP and on the WebSocket upgrade
- an early reset seen by an hourly poll of a cooling account
- a refresh falling due during a takeover drain: exactly one refresh happens
- a binding kept alive by an open pinned socket past `rebalance_idle_secs`
- a single unfragmented WebSocket frame larger than 16 MiB (e.g. 40 MiB) on both legs: relayed, not rejected (`max_frame_size`)
- body and message-payload invariance, byte for byte, for plain and zstd bodies and for WebSocket messages

### 16.3 Acceptance criteria

| Id | Criterion |
|---|---|
| A1 | **Memory**, as core private bytes. The harness is a seeded load generator that samples request sizes from the R7 distributions (HTTP bodies and WebSocket full-input messages: p95 33 MB, p99 51 MB raw) and records time to first byte and upload rate.<br>• Idle: ≤ 40 MiB.<br>• 300 idle WebSocket pairs: ≤ 128 MiB.<br>• 2 h soak (32 concurrent HTTP streams, 50 active WebSocket pairs, plus reconnect-driven full-input resends): peak ≤ 512 MiB. The in-flight budget is 384 MiB.<br>• Back to ≤ 128 MiB within 5 min of idle.<br>• 24 h soak: no upward trend.<br>• Tray: ≤ 30 MiB.<br>• **CPU:** idle ≤ 1 % of one core on average; during the soak ≤ 25 % of one core on average. The previous proxy averages about 0.7 of a core (R8 I-54).<br>These are initial targets, set at M7c. The allocator and buffer sizes may be tuned to meet them; the targets themselves are not relaxed silently. |
| A2 | Added time to first byte ≤ 5 ms p50 locally, excluding refresh and the commit hold. Measured from M7b (tee); the M2 interim shape is exempt. **Evaluated** over the seeded R7 size sample with the client upload paced at 10, 50 and 200 MiB/s, which are realistic client rates; the target must hold at each rate. An unpaced loopback run, where the proxy's own copy throughput is the bottleneck, is recorded as informative only (2026-10-16: paced p50 0–0.68 ms; unpaced 5.17 ms with proxy 376 MiB/s vs direct 1936 MiB/s). |
| A3 | Every fault-injection test in §16.2 passes. |
| A4 | Forwarded HTTP bodies and WebSocket message payloads are identical to what was received, except for registered exceptions. |
| A5 | No secret appears in logs, ledger or captures. An automated grep test enforces this. |

## 17. Milestones

These are the original implementation stages. For the current scope and remaining verification, see the [product plan](product-intent.md#plan).

Each milestone is independently verifiable and sized for an implementer working at medium reasoning. Codex implements; this design session reviews each milestone before the next one starts.

| M | Content | Verification |
|---|---|---|
| M0 | Workspace and crates; config; redacting logs; data listener with client key, Host and Origin checks; admin health; `qb-testkit` skeleton | cargo test, curl |
| M1 | **M1a:** account store (DPAPI with entropy, atomic writes, generation, credential lease) and **CPA import in linked mode** (D5). **M1b:** OAuth login for both providers through the CLI (callback on 127.0.0.1 and ::1); single-flight refresh with the failed-token guard, typed errors and `refresh_uncertain` | Unit tests; one real login per provider by the user (V6). The user chooses the accounts (O10). |
| M2 | Single-account HTTP pass-through for every C1 HTTP route; commit hold; in-flight budget and retention cap; ledger with `originator` / UA; debug pin (C11); `shape-capture` build; body-invariance tests | Testkit; then **gate G1** |
| **G1** | **Phase 0 gate:** V1, V3 (both home types), V5, V6, V7, and the HTTP cells of V2 | Outcomes recorded. D10 decided for HTTP. Any D3 conflict escalated to the user before M3. |
| M3 | Codex WebSocket relay: dial-first upgrade, per-hop handshake, the `upstream_deflate` switch (default off), message budget and backpressure, commit point, idle close; spike of the Windows port rebind | Testkit; V4; WebSocket cells of V2; the D12 deflate A/B measurement |
| M4a | State machine and failover: C5 and C6 for HTTP and WebSocket; passive quota from headers and events | The fault-injection rows for C5/C6 |
| M4b | Selection and bindings: C7 and C8, persistence write-behind, all-exhausted and no-usable responses | Testkit selection cases |
| M5 | Usage polling (cooling accounts hourly, pre-row-14/15 polls), placement gate with in-flight allowance and near-reset weekly gate, reset hold, credits hold, early reset, move and unused-quota logging | Testkit; a live comparison with the CLIs' own status |
| M6a | Tray: read-only flyout | Manual UI check; tray memory |
| M6b | Tray: account actions, row-menu toggles, login and re-login | Manual UI check |
| M7a | Takeover: credential-lease handover, drain, and socket handover if the M3 spike requires it | Testkit takeover cases |
| M7b | Tee plus compressed body retention, and the memory guard | A2; budget tests |
| M7c | Soak | A1 |
| M8 | Cutover tool: journaled `wire` / `unwire` with a dry-run diff. Checklist: the Claude settings env; the Codex default home (keep `openai_base_url` in the top section for the herdr shim); Orca homes are **not** wired (the user does not use Orca), but herdr's `session-homes.json` may still resume old sessions in Orca homes, which keep pointing at the previous proxy until those sessions are retired; `model_catalog_json` without the 14 `anthropic/*` entries (D2), never pointed at a frozen file (R8 I-19); autostart; what happens to other clients on 10100, such as pi and omp; stop the previous proxy's scheduled tasks (`cliproxyapi-proxy`, `cliproxyapi-quota-watch`); offer to archive or delete plaintext credential copies in the previous proxy backups (R8 I-33). Wiring rules (R8 I-34–I-36): wired homes send the client key, never their own ChatGPT token; never change the provider id of existing Codex threads; write config files atomically and retry on a locked file | Dry run reviewed by the user. **Running it is the user's decision** ([D9](decisions.md#d9)). |
| Historical proposal | D16 removed API-key providers from scope. | — |

## 18. Open questions

This section preserves the original research questions. Later decisions and amendments in the [decision log](decisions.md) take precedence.

- **O1–O7** correspond to Phase 0 items V1–V7. O2 (V2, account portability) was answered on 2026-10-13: pass-through ([D10](decisions.md#d10)). The M3 WebSocket cells are confirmation only.
- **O8.** Resolved. Codex posts `{base}/images/generations` and `{base}/images/edits` (`codex-api/src/endpoint/images.rs:62-83`), so the upstream is `https://chatgpt.com/backend-api/codex/images/{generations,edits}`. V7 confirms acceptance.
- **O9.** Resolved (2026-10-13, V7). `GET /v1/models?client_version=` passes through to `backend-api/codex/models` and returns the full `{"models":[...]}` catalog that Codex expects (10 models live). The Claude `/v1/models` also passes through (13 models).
- **O10.** Do quota-baton's own OAuth logins coexist with the CPA logins of the same accounts during the shadow period? Separate logins should be separate token families. The user picks the accounts. Watch for revocations.
- **O11.** Who sends the 99.6k HTTP `POST /v1/responses` requests seen at the previous proxy?
  - Codex is WebSocket-first (R6), and the default-home `codex-tui.log` has no "falling back to HTTP" warning. So sticky fallback is not shown to be the cause.
  - The M2 ledger records `originator` and the `User-Agent` product token so the shadow run can identify the senders.
- **O13. Per-account model entitlements: catalog and routing.** Resolved by D22 (raised 2026-10-13; decided 2026-10-21).
  - **Resolution (D22 / R11).** Ordinary Codex launches obtain an authenticated launch handle and a per-account catalog before native startup. Codex 0.163 reads the supported `model_catalog_json` startup file, rather than a root `model_catalog_url` option. Each launch holds a separate immutable, bounded file containing the complete authenticated catalog response until its contained child tree ends. Unknown provider capability fields are preserved. The native A/B/A and concurrent release test is required to validate picker and Daybreak isolation; file presence alone is not acceptance evidence. Scoped `/models` observes its bound account without selection or adoption, records advertised metadata with an account guard, and returns an account header that the launcher checks. Scoped responses, compaction and search retain original payload bytes and the normal C8 header identity. Healthy managed bindings stay on their account; unusable accounts can move only to current-model-compatible targets, with full advertised-catalog coverage preferred inside C7's eligible pools. Image launches remain the separate D23 path.
  - **Original problem.** Plans and accounts differ in which models they can serve. On 2026-10-13, Codex `gpt-daybreak-blue-latest` was listed for acct-alpha but not in the catalog fetched through hello.sample-acct (V7: 10 models, no daybreak). CPA hides such models entirely, because it serves a public catalog, and rejects them with `model_not_found`.
  - **Design when raised (historical).**
    - `/v1/models` passes through with **one** account, so the visible catalog depends on which account answered.
    - Selection does not look at entitlements in advance. A wrong account answers with a "model not supported" 400, and C6 row 6a then fails over and cools only that model on that account. This is reactive, and the first request on the wrong account pays one extra round trip.
    - Codex HTTP bodies are not decoded, so the model is unknown on HTTP. The WebSocket path reads it from `response.create`.
  - **Options considered** (historical):
    1. Show the union of the catalogs of all active accounts. Fetch per account on start and refresh periodically.
    2. Model-aware routing: skip accounts whose catalog lacks the requested model, falling back in placement order. This needs the model name, either from a bounded head peek of identity-encoded Codex bodies or from the WebSocket message.
    3. A manual allow or hide list per model in the tray.
    4. Rely on row 6a cooling only (the current design).
  - The choice affects C1 (`/v1/models`), C7 (eligibility gets a model filter) and C8 (peek scope). It does not change D2: the request body still never changes.
- **O14. Static API-key credentials and per-credential priority.** Owner decision, not yet decided (raised 2026-10-17, from the previous proxy mixed-pool incident, contract C6.4).
  - **Today.** Only OAuth subscription accounts exist. D11 item 4 says there is no priority list; drain is the only manual placement setting.
  - **What the previous proxy now does.** API-key credentials get priority 10 and OAuth gets 0. New or cold sessions take the highest available priority, bound sessions stay on their credential, and failover happens only when the bound one is unavailable.
  - **Conflict.** Preferring paid API keys over subscription accounts reverses D11's goal of spending perishable subscription quota first, and it spends money. It also reverses D11 item 4.
  - **Options.**
    1. Keep OAuth only (the current design).
    2. Add API keys as a separate pool used only when every subscription account is unavailable (subscription first).
    3. Add a per-credential `priority`, with placement and failover as the previous proxy does; the owner picks the values.
  - **Whichever is chosen:** pools never mix unless enabled, bindings stay on an eligible credential, a binding to an unavailable one is re-placed, and native error classes are kept (C6.4).
  - **Plan once decided:** node N12 in [milestones](milestones.md#api-key-pools-n12) (separate pools, spend caps with consent, no quiet moves to a paid key).
- **O12.** `POST /v1/memories/trace_summarize` is used by Codex's `memories` feature, which is off by default (`core/src/client.rs:179`, `features/src/lib.rs:1231-1235`). It returns 404 (unsupported) until the user asks for it.


### Routing implementation structure (R8, D20)


D20 §4 ratifies the active `routing.request_timeout_secs` deadline (1–600, default 300 s), which returns 504 on expiry before response headers and bounds the whole HTTP pre-commit path: input preparation, selection/reset hold, token refresh waiting, pacing, dial and retries. It does not cut off an already committed stream. WS upgrade uses its own overall `ws_upgrade_hold_secs` envelope (1–14, default 10); pacing leaves 100 ms to return an upgrade result within it. Account/policy edits interrupt reset waits, and current authority is checked at actual dispatch, including open-socket resends and redials with the pending request's model. A request owns at most one reset hold; later requests have independent budgets. A generic cooling expiry is not evidence of a provider reset: the hold requires persisted causal quota metadata or a current structured reset observation. Wall reset times are converted once per wait to a monotonic deadline.

`rate_hold_secs` is bounded to 1–600 seconds. C6.3 applies send-once expiry to initial admission, HTTP retries, and open-WebSocket resends or same-account redials. The response to that final send is relayed, with no further rate retry and no synthesized rate 429 or quota cooling. Request cancellation, current eligibility and strict authority remain enforced. Genuine network/token retry budgets remain independent, and there is no post-commit replay. Config values outside existing bounds warn and clamp; unknown keys in every table warn and are ignored (C12, D20 §4).

Policy schema 2 records conservative aliases for schema-1 Codex `:agent:` hashes. Legacy locks survive independent-root correction and takeover; only an explicit override changes that intent. Group and pool budgets count discretionary moves only; forced moves are recorded but never budgeted (M3). Destination quiet and target-success requirements are removed; a veto by a remaining discretionary guard retains the overload mark (D20 §4). Cost/unknown state is rechecked before choice and after marks. The shared atomic writer uses owner-only files and durable replace; an uncertain policy write blocks affected strict authority while non-strict sessions continue with warnings.

`routing.forecast_shadow` defaults false. If enabled, at most 1,024 account/window series hold 32 numeric observations each; only canonical 5h/7d/30d account windows are supported. Freshness is 300 s, minimum five observations over 120 s, and reset scenarios require a horizon at most 900 s and no longer than the observed span. Reset, rollback, plan/model/load changes invalidate history. In-flight/unattributed new demand prevents capacity certification. Bands are uncalibrated empirical scenarios (half the minimum recent rate to twice the maximum plus quantization margin), never a probability guarantee. A separate 120 s boundary comparison counts observed coverage only when the next sample arrives within 15 s of the boundary. They are exposed only in authenticated diagnostics, never used to relax gates, cool accounts, move existing groups or refuse work. No session-level percent attribution is claimed; external traffic is included. Existing 90/98% placement gates stay in force until future calibrated acceptance.

The HTTP rate-wait budget starts on its first actual pacing wait or observed rate failure, not on an unrelated slow token/network retry. An open gate does not reject a request because an unused rate-wait deadline elapsed. D20 §4 preserves one send when any rate hold expires, including HTTP retries and WS resends or redials. Locally expired holds do not contribute overload pressure; only actual relayed upstream rate events do. When an open WebSocket must close for a rate error under C6.3, it uses close 1012 for same-account reconnect; Codex source `codex-api/src/endpoint/responses_websocket.rs:333–338` drops the failed stream/socket and retries with full input (D14 review F5). For a generic 429, an accepted header observation that C5 actually persisted as applicable quota cooling is classified as quota recovery, using its causal deadline. A full meter with permitted, available paid credits is not alone a reason to change that classification.

Project association and the current root anchor are persisted under the same binding mutation gate. Project-only edits preserve inherited legacy explicit locks; empty edits are rejected. All WS client data writes, including unclassified large messages, must pass current dispatch authority. Forced C5 moves are placements too: their target choice applies the D20 cap and charge, but a capped target never refuses forced recovery. Fresh placements and moves are not warm until their final dispatch admission is recorded; a drained destination rejects an unaccepted placement. Only an already accepted placement may continue on its draining account. Restored groups and child-only observations retain unknown full-context cost until a complete root input is known. Streaming prefix byte counts never stand in for full-input size. Target reservation uses the same C7 reset/cohort ordering as final selection.

Dispatch admission receipts identify a live placement epoch, not just its account ID: stale A→B→A completions cannot warm the new A placement. Ledger accounting never grants admission. Legacy alias copies preserve stable movement IDs so shared pool counts do not duplicate history, while separate real moves remain distinct. Pacing expiries do not count as upstream rate observations. A forced HTTP send advances the shared pacing release clock once. Full HTTP input-cost proof excludes `previous_response_id` continuations and incomplete/unclassified prefixes; unknown input stays conservative. WS create metadata is field-order independent and input trees are skipped without materializing them. All unclassified client data still crosses pacing/current-model authority, and any unclassified upstream data forwarded during a turn conservatively prevents later automatic replay.

A strict legacy recovery cannot treat a malformed/schema-invalid/duplicate-key binding snapshot as a first placement. Startup refuses while retaining the failed snapshot, so a repeated start cannot bypass the refusal by quarantine. Ordinary non-strict disposable binding recovery retains its existing quarantine behaviour. Binding additions, writes and imports share a 40,000-key hard ceiling and a conservative 16MiB restore-size bound; active/pinned groups are preserved by refusing unsafe growth. The normal 20,000-key LRU remains the soft capacity.

Only explicitly recognized WS control events (`metadata`, `codex.rate_limits`) stay pre-commit. Unclassified application data, including small JSON objects/arrays/strings and unknown types, conservatively commits sent turns. Publication or terminal delivery cancels queued retries, and each retry/redial checks shared cancellation immediately before writing. Model-unknown WS data dispatch checks model-scoped cooling in the same latest account read as other eligibility; upgrade handshake eligibility remains separate.

Persisted routing and binding JSON reject duplicate object keys recursively before schema migration; duplicate fields/map IDs cannot use last-key-wins to replace a lock. Strict recovery and takeover import also reject inconsistent root/child account groups before any group is discarded; a rejected import preserves the prior in-memory table. Unregistered response IDs cannot authorize replay: published application data commits sent turns conservatively without falsely completing them. Restore bounds use exact escaped identifier lengths, preserve ordinary 20,000-entry legacy snapshots, and retain an over-capacity legacy file rather than quarantining it as corrupt.

Strict anchor recovery groups evidence by its effective policy ID, including schema-1 Codex aliases. Conflicting accounts for an unanchored strict policy refuse recovery before construction of an auto-flushing table. Schema-2 independent Codex keys retain independent anchors. Idle takeover import reloads the latest policy before decoding/capturing the incoming bindings under its mutation gate; conflicts leave the previous table and source files intact.


Routing intent persistence keeps an owner-only `routing-policies.fence.json` containing the canonical state revision and digest. Intent writes persist the next fence before replacing the policy. Missing or mismatched policies preserve evidence and affected strict locks; non-strict defaults remain available with core warnings. Pre-fence policy files are adopted once. A crash between writes retains strict-intent evidence rather than silently releasing a lock. Reload also refuses revision regression or different content at the same revision. This protects partial file loss/rollback; an owner who deletes or rewinds both files is outside this integrity boundary. Takeover import executes on a blocking worker before listeners start.

The schema-2 fence also retains bounded strict intent independently of the policy bytes, including explicit non-strict exceptions under legacy Codex aliases. A pending fence carries the conservative old/new strict union before policy replacement; the final fence clears pending only after the exact durable projection is installed. Lifecycle import recovery can capture missing strict anchors before releasing its dispatch barrier. Persistence degradation is distinct from explicit takeover writer retirement. The weak observability sink emits stable content-free warnings outside its lock, once per code per store lifetime.

Policy readers observe policy, strict witness and recovery flags under one short in-memory publication gate. Writers perform disk I/O before taking that gate. Recovery scans the byte-bounded salvage input and deduplicates valid aliases, so repeated or invalid entries cannot hide later positive strict evidence. When a durable row evicts live forced-movement history, or existing volatile history becomes an explicit or project policy, its conservative guard deadline is persisted as `durable_overflow_until`; default-only movement history and its overflow protection remain volatile.

Default movement records remain volatile and do not create either policy file. Recovery preserves current volatile guard history over legacy disk-only default rows. Forced moves can evict expired unprotected history; when only protected history or explicit intent occupies the capacity, they continue through the existing binding ledger and set a conservative volatile overflow guard against discretionary movement. Explicit intent and live guard history are never evicted to authorize another discretionary move.

Usage evidence uses process-local ordered send/start tokens with cumulative account placement counters. Raw reported windows are kept separate from the merged display snapshot, so an absent or borrowed window never acknowledges a placement. Charges and confidence counts stay exact without retaining one record per placement. Complete polls may retire old plan-window names; delayed earlier polls cannot remove or resurrect newer window-set evidence. Poll scheduling keeps at most 64 deadline entries per account; overflow coalesces the oldest entries while retaining their earliest check time, so it may check early but cannot postpone an overdue placement behind newer traffic. The independent poll budget/backoff still limits network cost. Refusal by the placement-poll budget leaves the regular poll schedule running. Untagged WebSocket rate events use only attributable request provenance; unknown attribution conservatively acknowledges no outstanding charge and leaves the placement poll as the fallback.
