# quota-baton behavioural contract

## Document status

| Field | Value |
|---|---|
| Role | Executable design contract: externally observable behaviour and invariants |
| Lifecycle | Working behavioural reference. Individual verification gates and later decisions apply within their stated scope. |
| Normativity | Tests derive from these rules. A specified rule does not establish that a build passed its acceptance gate. |
| Scope | See [product intent](product-intent.md) and the [decision log](decisions.md). Phase 0 items marked **[V#]** refer to [architecture §16.1](architecture.md#161-phase-0-the-protocol-facts-that-gate-the-design). |

The key words MUST, MUST NOT and SHOULD carry their RFC 2119 meaning.

## C1. Data-plane routes

Listener: `127.0.0.1:<data_port>`. The default is 10200 during shadow running and 10100 after cutover.

| Client request | Family | Upstream | Notes |
|---|---|---|---|
| `POST /v1/messages[?query]` | claude | `https://api.anthropic.com/v1/messages[?same query]` | SSE or JSON |
| `POST /v1/messages/count_tokens[?query]` | claude | `https://api.anthropic.com/v1/messages/count_tokens[?same query]` | |
| `GET /v1/models` with an `anthropic-version` header | claude | `https://api.anthropic.com/v1/models` | **[V7]** |
| `POST /v1/responses` | codex | `https://chatgpt.com/backend-api/codex/responses` | SSE |
| `GET /v1/responses` with `Upgrade: websocket` | codex | `wss://chatgpt.com/backend-api/codex/responses` | C3, architecture §9 |
| `POST /v1/responses/compact` | codex | `https://chatgpt.com/backend-api/codex/responses/compact` | Untested pass-through: dormant in Codex 0.162.1 (R6 §4) |
| `POST /v1/alpha/search` | codex | `https://chatgpt.com/backend-api/codex/alpha/search` | Codex web search. Sends `x-codex-turn-metadata` but no `session-id` (C8 fallback) |
| `POST /v1/images/generations`, `POST /v1/images/edits` | codex | `https://chatgpt.com/backend-api/codex/images/{generations,edits}` | Codex `images.rs:62-83`. **[V7]** |
| `GET /v1/models` without `anthropic-version` | codex | `https://chatgpt.com/backend-api/codex/models?client_version=<max(recorded, floor)>` | **[V7]**, open question O9 |
| `POST /v1/memories/trace_summarize` | codex | — | 404 (unsupported; the Codex `memories` feature is off by default). Open question O12. |
| anything else | — | — | 404 with an error in the native shape of the path's family (C6.2), or a plain JSON error. Never forwarded. |

Later work: the API-key providers listed in [D8](decisions.md#d8) are reached through `/v1/messages`. The route is chosen by a configured model-prefix map, which needs the `model` peek allowed by C8.

## C2. Client authentication and local safety

These rules apply to the data port and the admin port alike.
- The peer address MUST be loopback.
- The `Host` header MUST be `127.0.0.1:<port>` or `localhost:<port>`. Otherwise answer 421 and log it.
- A request that carries an `Origin` header MUST be rejected with 403. Genuine CLI clients never send one, while browsers always do on cross-site requests.
- **Data port.** The client key MUST arrive as `Authorization: Bearer <key>` or as `x-api-key: <key>`, and MUST be compared in constant time.
  - A missing or wrong key gets 401 in the family's native error shape (C6.2).
- **Admin port.** The admin API is a separate listener, `127.0.0.1:<admin_port>`, with its own bearer token read from `admin.token`.
  - The admin token is never accepted on the data port, and the client key is never accepted on the admin port.
- **OAuth callback listeners** bind `127.0.0.1` and `::1` only.

## C3. Header rules

### Request to upstream

1. Copy every client header, keeping the received order where the HTTP stack allows it, **except**:
   - hop-by-hop headers: `Connection`, `Keep-Alive`, `Proxy-*`, `TE`, `Trailer`, `Transfer-Encoding`, `Upgrade`
   - WebSocket handshake headers, which are **per hop** in both directions: `Sec-WebSocket-Key`, `-Version`, `-Extensions`, `-Protocol` on requests, and `-Accept`, `-Extensions` on 101 responses
     - Each leg's WebSocket library generates its own.
     - Extension negotiation per leg follows [D12](decisions.md#d12).
   - `Host`, which the client library sets
   - `Authorization` and `x-api-key`, which carry the local client key
   - `x-openai-actor-authorization`, including all duplicates and casing variants. D23's `qb-local` value is a local image-tool compatibility sentinel, never upstream authorization and never a substitute for C2 authentication.
   - `Origin` (rejected anyway, C2)
2. Add the credential headers for the selected account.

| Family | Credential headers |
|---|---|
| claude (OAuth) | `Authorization: Bearer <access_token>`. In addition, `anthropic-beta` MUST contain `oauth-2025-04-20`: append it to the client's comma-separated list if it is missing, or create the header. Upstream needs this beta to accept OAuth bearer tokens. |
| codex (OAuth) | `Authorization: Bearer <access_token>` and `ChatGPT-Account-ID: <chatgpt_account_id>`. The second replaces any value the client sent. This is the header that genuine Codex sends in ChatGPT auth mode (`model-provider/src/auth.rs:105-106`). |
| API-key providers (later) | That provider's key header only |

3. Nothing else may be added, removed or rewritten. In particular, the following are left as the client sent them: User-Agent, originator, version, session or installation identifiers, beta lists (apart from the single append above), header casing, and the TLS or HTTP client configuration.

   **Known limitation (M2 review S4):** the HTTP client library inserts `accept: */*` when a request has no `Accept` header. Genuine Claude Code and Codex always send `Accept`, so this is accepted until evidence shows an effect.

   A candidate header exception joins this table only through the same register process as C4:
   - **H2.** For Claude, add `extended-cache-ttl-2025-04-11` when the body uses 1-hour cache markers. Pending **[V1]**.
   - **H3.** Withdrawn (2026-10-13). V3 passed without a routing hint.

### Request header read and removed (dashboard label, R6)

- `x-quota-baton-label`: an optional, client-side session label (the launcher's folder name). The core reads it into memory for the dashboard and **removes every occurrence before capture or forwarding**, including HTTP retries and WebSocket handshakes. Duplicate or invalid values supply no label. The launcher encodes a UTF-8 basename as `qb1:<base64url without padding>` so Korean names fit ASCII header APIs; a bounded plain label is also accepted. The decoded basename lives in memory only and is never persisted or logged.
- `x-quota-baton-project`: an optional registered local project ID (32 lowercase hex digits). All occurrences are removed before capture or upstream forwarding; duplicates/invalid values are rejected. It associates a classified root session with a project policy before first selection. An unknown ID, absent session identity or conflicting existing association is rejected. It is separate from display labels and grants no credit/credential permission. Only authenticated successor handover may carry the validated ID between local cores.

### Response to client

- Forward the status code and every header except hop-by-hop headers. Keep `Content-Encoding` and do not decode.
- Add `x-quota-baton-account: <local account id>`. This is a short local id, never an email or an upstream identifier.
- On an HTTP rate 429 relayed after the rate hold (C6.3), add `retry-after` when it is absent. Use integer seconds, computed after jitter, at least 1 and never above 60; the Claude SDK ignores larger values. This cannot be done for a WebSocket error frame, because frames are payload (C4).

## C4. Body invariance

- The bytes of every forwarded HTTP request body MUST equal the bytes received from the client. This holds for compressed and uncompressed bodies alike.
- The payload of every relayed WebSocket message MUST equal the payload received. Frames themselves are per hop: masking, fragmentation and deflate may differ.
- Response bodies and WebSocket messages are relayed unchanged.
- Local wait notice for Codex CLI 0.179.0 only (CLI, TUI, exec). Once a single WebSocket response has started and the core has flushed its event, the core may send a separate downstream-only `{"type":"quota_baton.waiting"}` every 240 seconds without another response event, for at most 60 minutes from the first response event. An upstream Ping renews the existing 600-second read deadline but does not count as client-visible response progress. The notice never extends the 60-minute window. It signals only that the relay is waiting. It carries no response ID, content, progress claim or usage. Never send it upstream, replay a request because of it, count it as provider output, or renew an upstream or idle deadline. Suppress it for overlapping requests, pending admission, error handling, drain and close. Keep provider payloads intact.
- Explicitly forbidden: rewriting the model name; rewriting identity or metadata (`metadata.user_id`, device or installation ids); adding or removing tools, flags or fields; forcing `stream` or `store`; computing or recomputing any client signature; injecting or merging conversation history.

**Exception register.** An entry needs evidence from Phase 0, a test, and the user's approval.

| Id | Status | Rule | Gate |
|---|---|---|---|
| E1 | Withdrawn (2026-10-13) | Null a foreign `diagnostics.previous_message_id` | V1: genuine Claude Code does not send `diagnostics`. |
| E2 | Withdrawn (2026-10-13) | Strip foreign Codex reasoning items | In the tested V2 HTTP cases, the request completed with token counts consistent with the items being ignored. Genuine Codex replays them verbatim, too. This is not a universal compatibility guarantee. |
| E3 | Withdrawn (2026-10-13) | Strip foreign Claude thinking blocks | Tested V2 HTTP cases completed, including inside a tool-use turn. Stripping is itself a history edit, which preserved-thinking models may reject. Acceptance and preservation remain model/path dependent. |
| E2r | Withdrawn (2026-10-13) | Strip and retry after a foreign-content rejection | The tested V2 cases did not establish a need for this rewrite. They do not prove foreign-content rejection impossible. Compaction cannot generally be stripped to recover missing history; sticky bindings reduce moves but cannot guarantee remaining on the minting account. |
| E4 | Accepted under D23 (2026-10-21) | The image routes generate operation-specific OpenAI-shaped local errors for conclusively classified authentication, quota and unsupported-endpoint failures. They preserve request bytes, successful responses, moderation errors and unclassified/incompletely inspected errors. | D23's approved error taxonomy; r12_images classified-failure, moderation pass-through and incomplete-error regressions. |

There are no conversation-payload exceptions. Encrypted and signed conversation items are relayed exactly as the client sent them, which is what the genuine clients themselves do ([D10](decisions.md#d10)). This preserves pass-through correctness; it does not certify cross-account resumption, cache reuse or preserved reasoning.

## C5. Account state

Each account has two independent fields:
- `user_state` ∈ {`active`, `paused`, `disabled`}. Only the user changes it.
- `health` ∈ {`ready`, `cooling{reason, until, scope}`, `needs_relogin{reason, since}`}. Only upstream signals change it, plus the expiry of `until` and a completed re-login.

`scope` is either `account` or `model:<model>`.

`reason` is one of:
- `quota` (usage window exhausted, observed or rejected)
- `rate` (reserved; data-plane rate limits use pacing instead, C6.3)
- `auth` (a 401 that persists after a successful refresh)
- `permission` (403 with a known model)
- `payment` (402)
- `store_error` (credential persist failure)
- `link_stale` (a linked import whose CPA file has no newer token by expiry; D5)

**An account is eligible for a request when all of these hold:**
- `user_state == active`
- `health == ready`, or a `cooling` scoped to a model **other than** the request's model
  - **Unknown model** (M4a review S4): a model-scoped cooling does **not** exclude the account.
    - This covers Codex HTTP, any WebSocket upgrade, and messages over 1 MiB.
    - If the account then rejects the model again, row 6 or row 6a fails over as usual.
  - Only account-scoped states exclude an account whose model is unknown.
- not in the **reconnect exclusion** of the request's session key (C6 row 13a)
- a credential is present
- the account is not in the request's tried set

| From | Event | To |
|---|---|---|
| any health | Terminal refresh error: `refresh_token_invalidated`, `refresh_token_reused`, `refresh_token_expired`, `refresh_token_revoked`, `invalid_grant`, or any 401 from the token endpoint | `needs_relogin` |
| any health | Upstream 401 carrying a revocation or invalidation signal (C6 row 4), on an **owned** account | `needs_relogin` |
| any health | **Linked account, any 401** (rows 4 and 5, data plane or usage poll; V5 2026-10-13) | Re-read the CPA file first. A newer token means retry with it, and no health change. No newer token means `cooling(link_stale)`. A linked account **never** enters `needs_relogin`, because only CPA can re-login it. Anthropic revokes the old access token as soon as CPA refreshes, so this case is normal. |
| `needs_relogin` or `cooling(link_stale)` (linked) | A CPA re-import or linked reload finds a newer token for the same identity | `ready` |
| `cooling(link_stale)` or `ready` (linked) | Adoption (`POST /accounts/{id}/adopt`, D17) | `ready`, `source.mode=adopted`; `auth_failures=0`, `auth_probe_pending=false`. The id is unchanged. |
| `ready` | Upstream 401 with the **current** token, a refresh succeeds, then a 401 again with the **new** token | `cooling(auth, until=now+15m, account)`, doubling on each repeat up to 4 h. A probe request runs when it expires. |
| — | Upstream 401 with a token that is **no longer current** (another request already refreshed) | **no change**. The request retries once with the current token. |
| `needs_relogin` | Re-login completes for the same identity | `ready` |
| `ready` | Usage limit rejection (C6 row 2) | `cooling(quota, until=reset_at, scope)` |
| `ready` | Usage snapshot shows an **account window** (`5h`, `7d`, Codex primary or secondary) at 100 % or more, or `limit_reached`, except permitted Codex credit continuation below; or a Codex account is serving from credits and `allow_credits=false` | `cooling(quota, until=<reset_at of the limiting window>, account)`. The limiting window is the one at or over its limit (for credits: **observed** ≥ 99 %, or the one named by `x-codex-active-limit`; a projection never cools, C7). Never use the latest reset across all windows (M4a review M1, M2). If several windows are at their limit, use the **latest** of *those* resets. If no window qualifies, use the soonest known reset. |
| `ready` | A **sub-bucket** window (e.g. Claude `7d_oi`) at 100 % or more | `cooling(quota, until=<its reset>, model:<the request's model>)`. With the model unknown, no change. Sub-buckets never cool the whole account (M4a review S5; matches row 2). |
| — | Request-rate limit (C6 row 3), whatever its `Retry-After` | **no health change**. Per-account pacing only (C6.3). Data-plane 429s no longer produce `cooling(rate)` (D14, review M5). |
| `ready` | 403 when the request's model is known (C6 row 6) | `cooling(permission, until=now+1h, model:<model>)` |
| — | 403 when the model is unknown (always the case for Codex) | **no account-wide change**. Handled per request (C6 row 6). |
| `ready` | Billing rejection: 402, or a pre-commit 400 whose `error.type` is `billing_error` (C6 row 7) | `cooling(payment, until=now+6h, account)`, doubling on each repeat up to 24 h. Only that account changes. It clears only when `until` passes. A usage poll or a small successful request never clears it, because a small request proves nothing about funding a large-context one (C6.4). |
| `ready` | Persisting rotated tokens fails | `cooling(store_error, until=now+5m, account)`, while the write keeps retrying. The tray shows a critical warning. |
| `cooling` | `until` passes | `ready` (`auth`: after a successful probe) |
| `cooling(quota)` | **Early reset** (M4a review S3; R29/R29.1 reset-equivalence recovery). A **fresh** observation, newer than the cooling's start, of the window that caused the cooling shows either (a) `used_pct` < 100 and a `reset_at` differing by more than 300 s from the recorded reset, or (b) a `reset_at` within 300 s (inclusive) of the recorded reset, `used_pct` <= 95, a non-`rejected` window status and no snapshot global limit signal (`limit_reached == true` or `unified_status == rejected`). Provider reset timestamp jitter is compared within this inclusive band rather than by exact equality. The 95% margin prevents request-level rejection near the limit from flapping; both providers use it, with Codex credit eligibility unchanged. Cooling accounts are polled at least hourly (C9). | `ready` |
| `cooling` (any) | A new cooling event arrives | The **later** `until` wins, and an account-scoped cooling is never replaced by a model-scoped one (M4a review S2) |
| — | 404, 400, 409, 413, 422, 5xx, 529, 507, network errors, anything during a takeover drain | **no change** |

Cached Claude model windows apply only to their recognized family when the request names a known Claude family: `7d_oi`/`seven_day_opus` belongs to Fable/Opus, and `7d_sonnet`/`seven_day_sonnet` belongs to Sonnet. A Fable-only exhausted window must not block Sonnet or Haiku, including when C7 reconstructs effective health from cached usage. Account-window limits and explicit native request holds retain their authority. Unknown model strings, unknown windows, Codex and the existing absent-model behavior are unchanged.

Claude's generic `unified_status=rejected` and representative claim do not establish account exhaustion when every current account window has explicit allowed finite usage below100%, a recognized model window explicitly rejects, and no unknown scope, explicit active-limit/limit-reached or paid-serving signal contradicts those facts. In that case the rejected model window retains its scope, including when a poll carries a generic `seven_day` representative claim. An already misclassified account hold may recover only through the existing causing-window freshness and95% reset-equivalence proof; an unattributed native account hold, explicit account rejection, auth/payment restriction and user state remain authoritative. Cached provider signals are preserved as observed; this rule changes their interpretation, not the recorded usage.

Claude reports an account window as `allowed_warning` when it is allowed but approaching its limit. `allowed_warning` is allowed for every comparison above, including this model-only test: a `5h`/`7d` window that is `allowed` or `allowed_warning`, finite and below 100 % keeps a rejected model window model-scoped (R33; before it, a Fable-only rejection with `allowed_warning` account windows held the whole account). Any other status, a missing status or an account window at 100 % still widens the hold to the account. A complete ordinary poll newer than the inherited request headers retires an inherited `unified_status=rejected`/`limit_reached` through the existing poll-retirement rule once it reports the rejected `7d_oi` window at healthy usage, including from `limits[]` (see the Claude poll row); a poll that omits that window still retains the rejection.

A Codex account-wide quota rejection can lack a recorded window. If more than five hours plus five minutes remain on that hold, a complete direct usage poll can confirm a new week. The same credential generation must predate the poll, which must still match the merged observation and be less than five minutes old. Require a weekly reset over five minutes later than the hold and within seven days plus five minutes of the poll. Require explicit `limit_reached: false`, all windows observed at poll start and at or below 95%, and no conflicting limit, pending reset or paid-serving signal. Release no other hold and issue no retry receipt. A header or cached row alone cannot release the account. Both new weekly deadlines must independently clear the previous hold by more than five minutes. They may differ from each other by at most five minutes because the cache normalizes reset jitter. A weekly-only response with an omitted second slot or a zero-duration, zero-usage, unset-deadline placeholder requires two consecutive matching direct observations within 65 minutes under the same generation chain. Each must independently pass the same checks, including exact coverage of every cached window. This evidence cannot retire missing windows or establish that a second window does not exist.

Every Claude quota hold records its cause window in `quota_cooling` when one is attributable. When a Claude request-level 429 applies a quota hold, the cause is the rejected window of the snapshot that same response's headers just merged (`5h`, `7d` or `7d_oi`) whose reset is the hold deadline within 300 s (the nearest wins), copied by name from that snapshot; a hold set from the unified reset or `Retry-After` alone, with no such rejected window, names no window and records no cause. A recorded cause is evidence for the early-reset row above and never changes health, scope or deadline. No other release rule is added (R33). Codex holds are unchanged.

A complete ordinary Claude usage poll may retire an older inherited request rejection to unknown when its account-window inventory is explicit, every known prior account window and claimed window has fresh finite usage <=95%, valid resets (or an explicitly unstarted zero-usage window with `utilization == 0` and explicit `resets_at: null`, and no malformed reset fields) and non-rejected status, and no unrelated model rejection, unknown scope or paid-serving claim remains. Both raw account keys (`five_hour`, `seven_day`) must be present as a valid window or explicit null; at least one healthy numeric account window is required. A non-zero window with `resets_at: null`, an omitted `resets_at` key or an invalid timestamp remains incomplete and confers no retirement authority. A null never replaces proof for a known or claimed causing window. Ordinary polls retain omitted/null rejected or exhausted model windows with their original observation times, so losing model inventory cannot widen a model-only hold to the account. A previously rejected or exhausted model window may retire only on fresh complete healthy numeric facts for that same window; another model's healthy facts confer no recovery authority. The captured poll-start must be strictly newer than the cached root and window observations; explicit incoming rejection still wins. Partial polls and response headers do not gain this authority. This removes obsolete merged signals before applying the existing early-reset rule; it does not clear an unproven native cause or authorize a reset-credit redemption. On an actual Claude quota rejection, rejected per-window reset times determine the deadline; the unified reset is a fallback only when no rejected window has a future reset. An explicit model-only representative claim (`seven_day_opus` or `7d_oi`), without an account-window rejection, cools only the known request model; an unknown model never broadens it to the entire account.

**Codex credit entitlement and subscription observations.** `allow_credits` is permission, never proof of funds. Unlimited credits are available; otherwise an explicit `has_credits=false` or a finite balance at or below zero means no credits. With neither negative signal, `has_credits=true` or a positive balance means available; missing evidence remains unknown. A Codex account with permission and available credits (or process-local entitlement proven by a successful paid response, with no explicit absence) is not cooled solely because a subscription window reaches 100 % or a usage snapshot reports `limit_reached=true`. The snapshot flag alone is subscription evidence, not an actual request rejection (R12.9 Update 2, 2026-10-21). Explicit upstream request quota rejection, rejected status, auth and payment holds still apply. Zero-length or opaque unknown Codex windows never cause a window hold. Explicit provider `primary`/`secondary` quota evidence and its reset remain authoritative under the C5 table even when that response omits duration; they never invent a display window. The observed 99 % preventive hold applies only to credit-capable Codex accounts with permission off, or an observed paid-serving claim with permission off.

Account metadata records `quota_credit_releasable` separately from optional window/reset evidence (missing in old records means false). Only subscription observations or disallowed-credit observations set it true. An actual upstream quota rejection permanently makes the current hold non-releasable by credit settings; later numeric snapshots must not reclassify that hold as releasable. Enabling credits or observing newly available credits may release only a releasable hold, after reclassification confirms no remaining quota rejection. Existing model, auth and payment holds are preserved. An authenticated operator may explicitly clear a quota hold for a probe with `POST /admin/v1/accounts/{id}/release-hold` and `{ "confirm": "<id>" }`, including an old hard hold. Other health classes, tokens and user settings remain unchanged. The CLI requires typed account-id confirmation; the tray hides this action for exhausted account windows awaiting reset and for Codex credit protection. When paid use is disabled, the core refuses a probe on an account-wide Codex quota hold with available credits, even before paid serving is observed. Existing paid-serving signals also block probes.

The operator probe supersedes older snapshot quota evidence for selection and health reduction, without rewriting usage history. Numeric windows and rejection statuses retain separate freshness. It is single-flight until a serving request succeeds (a successful usage poll does not complete it); cancellation permits another attempt. Fresh observations and actual rejections still apply, and credit permission is never bypassed. A known paid-serving claim with credit permission off refuses explicit release. This override is process-local; after restart old evidence may require another explicit release.

Credit snapshots merge once, in observation order, and the exact merged result is persisted. Partial headers and stream events preserve missing windows; complete polls may replace the window set. New explicit absence invalidates old finite balances and old unlimited flags. A new entitlement flag does not inherit a contradictory old balance, and a new numeric balance does not inherit old entitlement flags. Restored legacy snapshots are normalized by the same rules. A fresh non-credit active limit or explicit paid-serving false ends a prior paid-serving claim; explicit credit absence and turning permission off also close the dashboard paid span. Credit capability or a poll alone never sets `credits_in_use` or starts a paid-serving history span. The tray also labels an eligible Codex account as using credits when paid use is allowed, credits are available and an unexpired account window reports at least 100% used before rounding. Its hourly balance decrease is an account-wide measurement independent of individual request billing evidence. Success proof is kept outside the serialized snapshot; missing metadata can use it for continued selection, but restart cannot restore it. Permission off closes display/history without erasing entitlement; a later on still needs fresh success to show actual paid use. Explicit absence, a non-credit serving transition, and recovery of all exhausted subscription windows remove process-local proof; a reset of only one window preserves proof while another remains at its observed credit threshold.

`user_state`는 사용자가 일시정지·재개·비활성화·활성화를 선택할 때만 바뀐다. 비활성 계정(`disabled`)에는 대화를 배정하지 않고 사용량도 조회하지 않는다.

QB가 인증을 관리하는 계정은 대화가 없거나 `paused`, `disabled` 상태여도 평소와 같은 시점에 사전 갱신을 시도한다. 새 대화 받기 중단(`drain`)을 함께 설정해도 마찬가지다. 다만 계정의 `drain`은 수동 인증 갱신을 계속 막는다. 외부 앱이 관리하는 `linked` 계정과 `needs_relogin` 계정의 인증은 QB가 갱신하지 않는다. 인수 중 갱신을 막는 절차와 코어의 종료·교체 절차(C11)는 그대로 적용한다.

**Account alerts (R27/R27.1, implemented and regression-tested; user direction2026-11-10).** Paused and disabled accounts MUST NOT produce any account-subject alert, including future signal kinds: no toast, to-do card/count, tray attention or prominent re-login action. The next projection removes existing to-dos, while historical events may remain plain records. Keep a muted state/re-login-needed line and explicit menu actions. Enabling/resuming restores the current condition through normal alert handling. For re-login, restore the badge and action but only show a balloon if the same incident has not already been announced. Remember shell-accepted re-login notices across tray restarts per provider and account. Time passing, a missing snapshot, muting, or a repeated failure is not recovery. A confirmed healthy state or a newer successful sign-in allows another alert immediately. Never replay historical alerts. Provider alerts use only active, alertable accounts. Plan-level placement exclusions that re-login cannot repair (including Claude Free/plan_without_claude_code) follow the same quiet policy; active assignable needs_relogin still alerts. Account to-dos require the matching current health, never a past event flag alone; resolved/removed conditions remain plain history. This does not change credential maintenance or account settings.

`health` and `user_state` are persisted in the account file and survive restarts. A `cooling` whose `until` has already passed when it is loaded becomes `ready`.

**WebSocket connection capacity (R12.9).** Only a `400 websocket_connection_limit_reached` answer to the upgrade handshake is a WS-only per-account capacity observation, not a health transition. Pending dials and live upstream sockets reserve slots atomically. A rejected dial learns a conservative cap from the other reserved sockets (minimum one probe slot). The same code inside an open stream reports that socket's 60-minute lifetime ("Responses websocket connection limit reached (60 minutes). Create a new websocket connection to continue."), not account capacity: QB relays it unchanged and immediately, learns no cap, and makes no health transition, failover or retry; Codex opens a new socket by itself (amended 2026-12-17; 30-day ledger: 140 of 140 linkable in-stream cases at socket age 3,600–3,602 s, zero handshake rejections). Unbound sessions exclude full accounts and may place on another eligible account under the session policy. A bound session waits briefly for its own slot, then receives 426 for same-account HTTP fallback; capacity alone never moves its binding. All waits stay inside the original upgrade deadline. Dropping a pending or live socket releases its reservation. With no local sockets, a rejected dial backs off 250 ms before probing. The cap is process-local and independent of quota and request-rate pacing. In-stream ledger rows include a sanitized upstream error code, never the error message or payload.

## C6. Upstream outcome mapping

**Terms.**
- **Commit** is the first upstream event that is not an error. For HTTP, response headers and leading events wait in a bounded hold until then (architecture §5 step 7). For WebSocket, see §9.
- **Failover** means re-running C7 without the accounts already tried, using the retained copy.
- **Attempt limits.** A request tries at most 4 distinct accounts. Each account has two independent same-account retry budgets: at most one token retry (row 5) and at most one network retry (row 11). So an account gets at most two extra attempts, and using one budget never consumes the other. These retries do not count as a new account.
- **Before acting on a decision** (a failover, or a WebSocket close), the health change is recorded first, so the next selection cannot pick the same account again.
- **Claude Code update required.** Before applying the rows below, relay HTTP 426 or a recognized client update error unchanged, including a first SSE error. A bounded decoded error can identify `claude_code_version_too_old` in `details.error_code`, `code` or `type`, or explicitly ask to update Claude Code or say that Claude Code does not support this model. End that request without an account change, retry, credential refresh or model denial. Independent quota header observations still apply. Usage, profile and catalog polls also stop before 401 recovery on this signal. An affected usage poll skips its profile follow-up. This rule does not block future requests or change the handling of an account-specific model denial.

| # | Upstream condition | Before commit | Client sees | Health change |
|---|---|---|---|---|
| 1 | 2xx | — | Relayed stream or body | Quota snapshot updated from headers (C9) |
| 2 | Usage limit: Claude 429 with unified `5h` or `7d` status `rejected` (sub-bucket only, e.g. `7d_oi`, means model scope); Codex 429 or error type `usage_limit_reached`, or `x-codex-limit-reached: true` | Failover | Next account's response; if none is eligible, row 14 | `cooling(quota, until=reset)` |
| 3 | Request-rate limit: status 429 without a quota signal (row 2); a Codex `error.code` of `rate_limit_exceeded` or `slow_down`; a Claude `error.type` of `rate_limit_error` without a window rejection. Live example (Codex via the previous proxy, 2026-10-14): body `{"detail":"Rate limit exceeded"}`. **Not** row 3: WebSocket frames whose `error.code` is `websocket_connection_limit_reached` or `previous_response_not_found`. They are relayed at once, whatever their `status`, and Codex reconnects by itself. | **Rate hold** on the same account (C6.3). **Never** failover. | The in-place retry's response, or after the hold the 429 as is (C3 adds `retry-after`) | None. Pacing only (C6.3) |
| 4 | 401 whose body signals revocation: Codex "invalidated oauth token" text or code `token_revoked`, or an Anthropic `authentication_error` saying the token was revoked | Failover | Next account's response; if none, row 15 | `needs_relogin` |
| 5 | Other 401, from the data plane **or a usage poll** (R8 I-07) | If the failed token is not current, retry once with the current token.<br>If it is current:<br>• **owned** account: a single-flight refresh, then one retry<br>• **linked** account: a single re-read of the CPA file, then one retry if the file holds a newer token<br>A terminal refresh error, a 401 with the new token, (linked) no newer token, **or a refresh that is transient, skipped or throttled** triggers failover (M4a review M4). In the last case the account gets `cooling(auth, 5 min)` so it is not reselected at once. | Next account's response; if none, row 14 or row 15 | Per C5: `needs_relogin` on a terminal refresh error. `cooling(auth)` on a 401 with a new token. Linked with no newer token: `cooling(link_stale)` |
| 6 | 403 | Failover. If a **second** account also returns 403 for the same request, stop and relay that response. | Next account's response, or the second 403 as is | Known model: `cooling(permission, model)`. Unknown model: none. **Account-level denial** (e.g. Claude "OAuth ... not allowed for this organization"): `cooling(permission, account, 6h)` plus a tray notice (R8 I-18). |
| 6a | 400 "model is not supported when using Codex with a ChatGPT account" (plan cannot serve the model; R8 I-17) | Failover, as for row 6 | Next account's response, or the 400 as is if none | R30 catalog denial for that exact account/model until its next successful catalog refresh; no synthetic timed permission hold. Requested-model metadata is preferred; bounded error attribution remains available when it is absent. Selection skips that account only for the rejected model. |
| 7 | Billing rejection: 402, or a 400 whose `error.type` is `billing_error` (Claude; for example "Credit balance is too low"). This is checked **before** row 9. | Failover. The session's binding moves to the account that serves it; no other binding changes. | Next account's response; if none, the upstream billing response as is | `cooling(payment)` for that account only |
| 8 | 404 | No failover | Upstream response as is | **None** |
| 9 | 400 (other than rows 6a, 7 and 12b), 409, 413, 422 | No failover | Upstream response as is | None |
| 10 | 408, 5xx, 529, 507, `overloaded_error`, `server_is_overloaded` | No failover | Upstream response as is (clients run their own backoff) | None |
| 11 | Connect, TLS or DNS failure, header timeout, or the upstream closes before any byte | One retry on the same account after 250 ms, then give up | 502 in native shape (C6.2) | None |
| 12 | Error after commit (SSE `error` or `response.failed` event, connection drop) | **Never retried** | Relayed as is, then the stream ends | Signals inside the event apply (e.g. `usage_limit_reached` leads to `cooling(quota)`) |
| 12a | An error **event** before commit, e.g. a first SSE event that is `error` or `response.failed` | Treated like the matching status row (2–7, 10) | As that row | As that row |
| 12b | Pre-commit 400 with an encrypted-content error code: Codex `invalid_encrypted_content` or `thinking_signature_invalid`, Claude "Invalid `signature` in `thinking` block" | No failover, as row 9 | Upstream response as is | None. The ledger records the error code (C12), so a change in server behaviour shows up. |
| 13 | WebSocket upgrade | Dial upstream first. Classify the handshake response with rows 2–7 and 11, and fail over before answering the client. | 101 with an open upstream; otherwise row 14, 15, or 502 for a pure network failure | As in those rows |
| 13a | WebSocket: before commit, an `error` from rows 2 or 4–7 answers a `response.create` | First apply the matching row's health logic. For a 401 that is the row 5 token handling, including `cooling(auth)` (M4a review M3).
Close with 1012 **only if** a different eligible account exists for the reconnect. In that case:
1. Add the pinned account to the session key's **reconnect exclusion** (TTL 120 s, in memory), so that the reconnect cannot reselect it.
2. Do **not** relay the frame.
3. Close the client socket with 1012.
Otherwise relay the error frame as is, which ends the turn without burning Codex's retries. Codex reconnects with full input, and row 13 selects another account.<br>A **rate** error (row 3) follows C6.3 instead: never a reconnect exclusion, never a move to another account. | No error; the turn continues on another account | As in rows 2–7 |
| 13b | WebSocket: an error frame after commit, or any other error | — | Frame relayed as is | As in rows 2–12 |
| 13c | WebSocket: the pinned account becomes ineligible while the socket is idle | — | Client socket closed (1000); Codex reconnects silently on its next request | — |
| 14 | No eligible account, and **at least one** active account is in `cooling(quota or auth)` or has an auth probe running (M4a review S6), **or** the request cannot be dispatched and its bound account (or every remaining candidate) is excluded only by a C7.5 reserve, including when another account is eligible but the move off the reserve-blocked account is refused (D41). A poll of every candidate runs first (C9). | — | **HTTP:** 429. Replay the cached genuine limit response of the account whose reset comes soonest (status, body and limit headers, at most 64 KiB, with the original `Content-Encoding` kept), with `retry-after` set to the remaining seconds. Without a cache, use the synthesized shape (C6.2). A reserve-blocked account never replays a cached body: use the synthesized shape, with a message naming the reserve setting, the window, the retry time and how to release the reserve (lower **Keep unused** for the account under Accounts in the app window, or `reserve_5h`/`reserve_7d` in `config.toml`). A Codex answer that quota-baton synthesizes because of a reserve or a genuine usage limit also carries the in-client explanation of C6.5; one synthesized for any other hold (an auth probe, or auth, payment or rate cooling) does not. Its retry time is the crossed window's reset; when only stale, missing or post-reset evidence blocks, it is the next permitted usage poll (30 s, within 5–60 s); for a refused move it is the earlier of that time and the move guard's end. Across accounts take the earliest retry time; `retry-after` is always positive. **WebSocket upgrade:** native 429 with a `usage_limit_reached` body, which is terminal for Codex. | — |
| 15 | No usable account at all, and no active account is in a cooling that will expire or is excluded only by a C7.5 reserve. The accounts are `needs_relogin`, `paused`, `disabled`, or none are configured. | — | **400** in native shape, type `invalid_request_error`, message "quota-baton: no usable <provider> account — run quota-baton accounts login <provider> --no-browser". It is terminal in both clients, so there are no retry storms and no sticky HTTP fallback. The user has to act anyway. | — |
| 16 | Memory guard tripped | — | 503 with `Retry-After: 5` | — |
| 17 | In-flight budget exhausted, or the body exceeds the per-request cap | The request is forwarded **without** a retained copy, so it has no failover | Upstream response as is | — |

### C6.2 Synthesized error shapes

These are used only when no genuine upstream response is available. They MUST be checked against cached real responses during Phase 0.

| Family | Shape |
|---|---|
| claude | `{"type":"error","error":{"type":"<rate_limit_error\|api_error\|authentication_error\|invalid_request_error>","message":"..."}}` |
| codex (HTTP, and the body of a WebSocket upgrade answer) | `{"error":{"type":"<usage_limit_reached\|invalid_request_error\|server_error>","message":"...","resets_at":<unix>,"resets_in_seconds":<n>}}`. `resets_*` appears only for `usage_limit_reached`. |
| codex (WebSocket) | `{"type":"error","status":<code>,"error":{...same...}}`. `status` is mandatory, because Codex ignores error frames without it. |

Rules for answering a WebSocket upgrade:
- A locally capacity-blocked upgrade receives 426 after its bounded own-slot wait (R13.G/R13.H). Codex switches that session to HTTP; preserve the account binding. Other upgrade errors keep their existing classification.
- An upgrade answered with 429 `usage_limit_reached`, or with 400, is terminal for Codex (`responses_websocket.rs:559-571`, `api_bridge.rs:175-206`).
- A 502 is retryable and consumes one of Codex's 5 retries.

### C6.3 Rate hold and per-account pacing (D14)

A request-rate limit (row 3) means the account is being asked too fast, not that it is out of quota. Moving sessions can lose prompt-cache affinity and require full-context retransmission, which can overload the destination too. Cross-account cache behaviour is not universally established. This cascade was observed live on 2026-10-14 under the previous proxy (60 re-bindings at 01:30 KST, 150–350k uncached tokens per moved session).

Rate limits are therefore absorbed on the same account. An individual rate limit does not directly move a session or cause failover. Persistent overload may cause a separately budgeted C7.1 discretionary move, subject to root policy. The design was independently reviewed (`.sandbox/reviews/D14-rate-hold-review.md`; F1–F10 refer to facts from the Codex 0.162.1 source).

**Codex behaviour this relies on (review F2–F7).**
- Codex retries a rate 429 only when the response carries retry advice: the HTTP `Retry-After` header, or a `headers` map inside a WebSocket error frame.
- Without advice the turn ends at the first occurrence. The message "exceeded retry limit, last status: 429" is the error's name, not proof that five retries happened.
- With advice, Codex retries up to 5 times and sleeps until the deadline each time.
- It drops the WebSocket on any stream error and reconnects with the full input.
- Its WebSocket connect timeout is 15 s.

**Pacing state.** Each account has `rate_backoff_until`, `rate_step` and `rate_release_interval`, held in memory only.
- **Not a health state.** It is not persisted, never changes eligibility and never moves a binding by itself. A persistent, client-visible limit on a concentrated account is handled by C7.1.
- **Owner.** The account runtime owns it, under one lock. The HTTP relay, the upgrade path and the WebSocket pump all update it there.
- **Backoff window.** A rate 429 starts or extends the window: `rate_backoff_until = max(rate_backoff_until, now + max(retry_after, 2^rate_step s))`, with ±20 % jitter on the proxy estimate, never reducing the server-advised minimum. The window is never shortened.
- **Step.** A 429 raises `rate_step` (cap 5) only if its request was **sent after** the current window was set. That makes one step per window, not one per 429 in flight. `rate_step` decays by one after each full backoff interval with no rate 429. The final step does not expire while the FIFO still contains waiting requests: a draining queue defers that final quiet interval. Once it drains and a full quiet interval elapses, the last step can reach zero. This prevents decay from releasing the entire queued tail as a new burst. A committed 2xx does **not** reset it.
- **Release interval.** It starts at 250 ms. It doubles for each backoff window that saw a rate 429, up to 5 s. It shrinks by 25 % after each 60 s with no rate 429, down to 250 ms.

**Admission.** Every request to an account passes its admission gate, whether or not it has a retained copy.
- **An account that is not pacing has no gate.** If `rate_step` = 0 and there is no future `rate_backoff_until`, every request is admitted at once, with no spacing and no limit on concurrency. Pacing exists only after a rate 429.
- **While the account is pacing** (`rate_step` > 0, or a future `rate_backoff_until`), the gate is open when `now ≥ rate_backoff_until` and the previous release was at least `rate_release_interval` ago. Once `rate_step` has decayed to 0, spacing stops.
- Waiting requests are released in arrival order, one per interval. One release task per account enforces the spacing.
- While a request waits, its body is retained or back-pressured.
- A request whose wait reaches `rate_hold_secs` (default 60) is sent anyway, once. Its response is relayed as is, and C3 adds `retry-after` to a 429. The proxy never synthesizes a rate 429; answering with a synthesized 429 at once was the previous proxy's fail-fast failure. This send-once rule applies to initial admission, HTTP retries, and WebSocket resends or same-account redials. A forced send receives no further rate retry. Local hold expiries never count toward the C7.1 overload trigger. Eligibility and strict policy are still rechecked before any send (D14, D20 §4).

**HTTP: retry in place.** This applies to a pre-commit rate 429 when the request has a retained copy.
- Pass the admission gate again, then retry the same account from the retained copy.
- Retry at most `rate_hold_max_retries` times (default 3), keeping the total hold within `rate_hold_secs`.
- These retries count neither toward the 4-account limit nor toward the token and network budgets. The ledger's `attempts` does include them.
- After the last retry, relay the last 429 as is. Do the same at once when the request has no retained copy (C6 row 17).
- During a storm, retained copies count against the in-flight budget (architecture §13). When it runs out, later requests have no retained copy, so their 429 is relayed.

**WebSocket upgrade.** No hold on an upgrade lasts longer than `ws_upgrade_hold_secs` (default 10), because Codex's connect timeout is 15 s. This covers both the rate hold and the C7 reset hold. If the pacing ends later than that, answer the upgrade at once as if the hold had expired. The overall envelope includes refresh and dial (D20 §4); the send-once expiry rule applies within it. **Dial reserve (2026-11-04, R24):** the one forced send keeps min(3 s, half the envelope) for its dial and handshake. Admission waits and rate retries for an upgrade end no later than the envelope deadline minus that reserve, and the send happens then, or at once when pacing is known to end later. Its upstream answer is relayed (a 429 with `retry-after`, C3). Only a forced send that itself overruns the envelope yields 504. A forced send squeezed into the last 100 ms returned 504 instead of the upstream 429 and spent Codex's reconnect budget (R22 finding).

**Open WebSocket, pre-commit rate error.** The proxy keeps the last `response.create` of each socket until commit. Codex sends nothing else on the socket before commit. This copy counts against the in-flight budget, like an HTTP retained copy. Take the first case that applies:
1. **The upstream socket is still open.** Wait for the pacing delay, then resend the kept message on the same upstream socket. Do not relay the error frame. The pacing delays together stay within `rate_hold_secs`, with at most `rate_hold_max_retries` resends.
2. **The upstream socket closed, and the message has no `previous_response_id`.** Dial a new upstream socket on the same account, subject to admission, and resend the message there.
3. **The error frame carries retry advice.** Relay it as is, immediately. Codex retries after the advised delay.
4. **Otherwise.** Do not relay the frame. Close the client socket with 1012, with **no** reconnect exclusion. Codex treats the close as retryable and reconnects with the full input. The binding is unchanged, so the reconnect goes back to the same account, and admission paces its upgrade (at most `ws_upgrade_hold_secs`). Relaying the frame would end the turn at once (F3).

If the upstream socket closes while a resend is pending, close the client socket with the same code. Pending resend and same-account redial admission waits follow the send-once rule above when their hold expires. The Codex reconnect behaviour for close 1012 is documented in architecture §9 and D14 review F5. A local expiry is not an upstream client-visible rate observation.

Phase 0 item **V8** observes the genuine `wss://chatgpt.com` rate-limit shape. It records which of these occur:
- a handshake 429
- an error frame, with or without `headers`
- `response.failed` with `rate_limit_exceeded`
- a close

It also records whether the socket stays usable afterwards.

**Placement.** New placements (C7 steps 3–5) skip an account that is pacing whenever another candidate at the same step is not pacing. This affects placement only. Bound sessions never move because of pacing. Within C7.1's partition (accounts with room first), the skip applies to whichever set is used.

**Ceiling.** Absorption is bounded. Under a sustained limit, a Codex HTTP turn survives about (5 + 1) × (`rate_hold_secs` + the advised delay), roughly 5–6 min. After that, Codex's own budget ends the turn. A limit that lasts that long means too many sessions share the account. If they are concentrated on it while another account has room, the overload rebalance (C7.1) moves a bounded number of them at their next request. Otherwise the total is too high for the accounts available, and reducing it is the orchestrator's job (D14).

**Observability.**
- `AccountView` (C11) gains `pacing {backoff_until, step, release_interval_ms, waiting}`.
- The tray shows a pacing account as "속도 조절 중".
- The ledger records, per request:
  - `rate_wait_ms` and `rate_retries`
  - the outcome `rate_hold_ok` or `rate_hold_relayed_429`
- The ledger also counts relayed 429s per session.

### C6.4 Mixed pools, stale affinity and misleading errors (the previous proxy incident, 2026-10-17)

**The incident.** The previous proxy served Claude from one model pool that mixed 4 OAuth subscription credentials with 4 static API-key credentials.
- The OAuth credentials answered 429 for their weekly or rate limits, and the previous proxy cooled them.
- They stayed registered in the model pool, so CPA's 1 h session affinity kept binding sessions to exhausted credentials.
- Claude Code then showed the misleading "Credit balance too low". The proxy logs held only 429 quota evidence; no credit ledger had failed.

The workaround was applied on the previous proxy side and verified there. This section records what quota-baton must guarantee, so that the same failure cannot happen here. Most of it follows from C5–C7; the rules below make it explicit and testable.

1. **One credential kind per pool.** Every account has exactly one kind: an OAuth subscription account (owned or CPA-linked). D42 allows a separate paid route for Claude Code messages after subscription exhaustion. It requires explicit consent and a daily limit. A paid request never creates an OAuth binding or changes the subscription catalog. Other API-key providers remain outside this exception.
2. **Affinity is revalidated on every request.** A binding never forces an account. C7 step 1 uses the bound account only if it is eligible (C5) at that moment. A binding to a cooling, unavailable, paused or disabled account is re-placed at the next request boundary. There is no time-based affinity that outlives eligibility.
3. **State before selection.** On a quota, rate, auth or billing signal, the health change (reason, scope and `until`, taken from the reset headers when present) is recorded atomically **before** any failover or new selection (C6 "Before acting on a decision"). The next selection, including a concurrent one, cannot pick the account again.
4. **Unavailable accounts leave the pass-through catalog path.** `/v1/models` (O9) is answered by an eligible account, chosen like any other request. A cooling or unavailable account never answers that pass-through request. Separately, the five-minute account-catalog observer refreshes assignable accounts including cooling accounts, with their own credentials. Disabled, paused, draining, re-login and plan-excluded accounts do not contribute to `/admin/v1/models`. A draining account's catalog is still fetched when one of its own bound conversations needs it, including after a core restart, because draining refuses only new placements (C7). The authenticated admin socket and port expose an additive provider/model union with provider-reported metadata, account IDs, exact-model `usable_now`, optional `limited_until`, wall-clock `observed_at` and `stale` (> ten minutes since the newest contributing successful observation). Failed refreshes retain raw facts and timestamps. Codex account-catalog fetches use the maximum of the persisted highest strictly parsed Codex client version observed in catalog queries or Codex data-request User-Agents and the named built-in floor (0.170.0). A higher observation marks all Codex catalogs due and wakes the observer promptly; a bound catalog response or launch refreshes an older-version observation before using it. Each cached catalog records its actual fetch version. The authenticated model union retains its existing response fields. Older clients never lower the high-water mark and receive the newer provider response unchanged. Claude catalog fetching is unchanged. Entitlement constrains request/launch targets, C7 alternatives and limited-response recovery identities; unknown Claude catalogs and Claude models absent everywhere preserve pass-through selection, except explicit account/model denials. A provider model rejection excludes that account/model until its next successful refresh and permits at most one entitled successor under existing replay rules. Mid-conversation model changes may move under existing D20 safeguards and launch consent. No model rewrite, effort inference or new waiting behavior is authorized. Local account-unavailable responses use the actual request model, including the remembered model on a WebSocket reconnect. They list account IDs, known plans and the gate that rejected each account in the actual candidate collection, selector or admission. A rejected eligible account without a recorded gate is identified as an internal selection refusal. The login command appears only when every account for that provider requires re-login or the provider has no accounts. Provider replay bytes, HTTP statuses, error types and retry timing retain their existing rules. An all-entitled-limited launch keeps `launch_unavailable` and adds `reason:"model_limited"`, `retry_after`, `earliest_account` and `reset_at`. On a resume the bound owner counts as one of those accounts when only its limit blocks it, even if its catalog was never read; a missing owner catalog is not reported as a catalog failure. A catalog failure on another account that could otherwise take the conversation still is.
5. **Native errors, never a rewritten credit error.**
   - The four classes stay distinct: 429 quota or rate (C6 rows 2 and 3), 401 auth or re-login (rows 4 and 5), billing (row 7: 402, or a 400 with `error.type` `billing_error`), and 5xx or transport (rows 10 and 11).
   - A billing rejection is never treated as a rate limit, and a rate limit is never treated as billing.
   - While another account is eligible, the client sees that account's response.
   - When none is eligible, the client sees the genuine upstream response of the right class (row 14 replays a cached genuine limit response, row 15 is the "no usable account" 400).
   - quota-baton never synthesizes or relabels a credit or billing message. A 402 reaches the client only when an upstream sent it.
6. **Billing is per account.** Credits are never aggregated across accounts. Claude's `overage-status` header (C9) is recorded as information only and is never read as a credit balance. A Codex `credits` value belongs to its own account and drives only `allow_credits` (C5).
7. **Provider isolation.** A usage poll, a monitor or an event of one provider never changes the health or user state of another provider's accounts. The C9 pollers are per provider, and every health write carries the account id and provider.
8. **Observability.** Per provider, `/state` (C11) and `quota-baton status` show the counts of eligible, cooling (by reason) and unavailable accounts. The ledger and these views show, per account, the provider, the credential source kind, the health reason and `until`, with no secrets.

**Tests** (testkit fakes; each asserts the account that served, its source kind, and the recorded `until`):
- exhausted bound account plus a healthy one: the next request of the bound session is served by the healthy account, and the binding moves
- stale affinity after a restart: a binding imported for an account that is now cooling is not used
- 429 with reset headers: `cooling(quota)` with `until` equal to the header reset, recorded before the failover attempt is sent
- 401 revocation: `needs_relogin` (owned) or `link_stale` (linked), then failover
- 402, and a 400 `billing_error` ("Credit balance is too low"): `cooling(payment)` for that account only, failover, the session's binding moves, other sessions' bindings stay, and the native response is relayed only when no account is eligible
- after a billing cooling, a small successful request elsewhere or a usage poll does not clear it; only `until` does
- `/v1/models` while one account cools: answered by the eligible account
- all accounts exhausted: the genuine 429 is replayed with `retry-after`, and the body never contains a credit or billing message unless one came from upstream
- a Codex usage poll or 401 never changes a Claude account, and the reverse
- the `/state` counts match the scenario

### Local launch diagnostics

For an authenticated Codex launch or resume, keep the existing status, error code and any model recovery fields. Include bounded account diagnostics when selection evidence exists. For Claude, ordinary launches select on the first request. Report the final local account refusal after fallback, never a rejected intermediate candidate on a successful request. Use the PC UI language (Korean when available, English otherwise), local reset times with UTC offsets when known, and an action for each reason. Log the same reasons without account labels, prompts, resume IDs, credentials or provider text. If selection did not finish, report the failed step instead of inventing a quota or catalog cause.

### C6.5 In-session refusal text (D44)

A conversation that is already running reads a local refusal through its own client. Codex shows its own usage-limit text for `usage_limit_reached` and never `error.message`; it inserts only an `x-codex-promo-message` header, and only when the value is visible ASCII (Codex 0.179.0).

- A Codex 429 that quota-baton synthesizes for row 14 because of a reserve or a genuine usage limit (`quota` cooling or an exhausted window) carries `x-codex-promo-message`, on HTTP and on a WebSocket upgrade, and so does a move-guard answer for a reserve. A row 14 answer for any other hold (an auth probe, or auth, payment or rate cooling) carries no header: Codex then shows only its own usage-limit text and the retry time. The header names the account, the cause (its reserve with remaining and reserve percentages, a reserve whose usage reading is out of date or missing, a genuine usage limit, move protection, or strict routing), and the action. It says that no other Codex account can take the conversation, or why the conversation was not moved. It is English and ASCII only, at most 400 bytes, and does not end with punctuation. The retry time is the response's `resets_at`. A replayed genuine response is never changed.
- Claude refusals keep the localized `error.message` of C6.4.
- Every local refusal of a data-plane request (row 14, row 15, a move-guard or routing-policy answer) logs one warning. For Codex it has provider, transport, status, the answer kind, the account and cause behind the retry time, the retry time, whether a promo was sent, and the per-account reasons. The answer kind is `reserve`, `limit` (a genuine usage limit, cause `quota`), `hold` (a row 14 hold for another reason, such as auth cooling with cause `auth`, with no promo), `no_usable` (row 15) or a policy answer. Claude keeps its existing provider, status and reasons line. It never logs account labels, prompts, session or resume IDs, credentials or provider text.
- A successful move is not announced in the client; the ledger records `binding_move`.

## C7. Selection policy

These rules originate in D11, with session spreading in D15 and explicit routing and anti-herding in D20 (decisions.md).

**Input:** the family, the request's session key with its optional parent key (C8), the model if known, and the accounts already tried.

**Placement is serialized** per family, so a burst of new sessions sees each earlier decision.

**Measured capacity (R21).** Never infer a token multiplier from a plan name. An account is weighted only after at least three usable own-traffic intervals per current gating window. Intervals require complete newer polls, the same plan and reset, at least one percentage point of increase, and fully attributed numeric input-token usage; missing usage, overlapping requests, outside-use protection and invalid observations cannot create samples. Use the median tokens per percentage point from at most sixteen intervals per window. A successful WebSocket upgrade with zero traffic is setup only. Missing usage on a turn still invalidates the interval. For each current gating window, subtract its effective reserve and the existing in-flight and D20 placement allowances from the observed remaining percentage, clamp at zero, then multiply by that window's median. The smallest estimate is the remaining token room. Apply this rule to new assignments even if every account misses the preference gate. Keep all eligibility, affinity, pacing and placement-cap partitions. First obtain their existing percent/reset winner: an unweighted winner is unchanged; otherwise choose the measured account with the most token room, retaining the existing order on ties. This two-stage rule avoids comparing mixed units pairwise. A sole usable account remains selectable. Plan changes invalidate measurements; a new process starts unweighted. CLI and dashboard tooltips show an explicitly estimated remaining-token fact only when weighted. Record the raw intervals in the decision inputs; a schema-9 explicitly empty measurement map exercises the unweighted fallback, while an older tape with an unrecorded measurement readset is not comparable to this policy. Do not fill that absence with zero samples.

**Projected usage.** For each window it is the last observed `used_pct`, plus an in-flight allowance for each request in flight (`inflight_allowance_pct`), plus outstanding placement charges (`placement_allowance_pct`, default 2 percentage points per new or moved group). Each window retains a charge until its own observation is strictly newer than the placement. Equal or older observations do not clear it. Rules from M4b and D20:
- **Gating windows.** Only the account windows count for the gate and for ordering: `5h` and `7d` (Codex primary/secondary as named by C9). Sub-buckets such as `7d_oi` and other names never gate the account and never set the weekly ordering. They act only through model-scoped cooling (C5) (S1).
- **Non-standard Codex windows (design owner, 2026-10-20).** A Codex primary or secondary window with another length (`<n>m`, C9; e.g. the Free plan's single `43200m`) is an account window. It gates and orders in a slot chosen by its length:
  - `n` ≤ 1440 takes the 5-hour slot: `gate_5h_pct` and the 5-hour ordering key.
  - `n` > 1440 takes the weekly slot: `gate_weekly_pct`, the near-reset rule and the weekly ordering key.
  - When a slot holds two windows, both gate, and the ordering key uses the window with the higher projected usage.
  - Unknown, stale and past-reset rules apply unchanged.
- **Past reset.** A window whose `reset_at` has passed counts as 0 % used and unstarted until a new observation arrives (F2).
- **Unknown or stale.** A window is stale when its observation is older than 15 min **and** the account has carried traffic newer than that observation.
  - Unknown or stale usage **sorts last** in ordering but **does not fail the gate**: it is not known to be over (F1).
  - Traffic records older than the latest observation do not count.
  - Restored bindings do not count as traffic.
- **Projection.** The in-flight projection is used only for placement. It never creates a cooling, for example the credits hold (S5). Coolings come only from observed values (C5).

**Evidence and anti-herding (D20).** A placement is a new C7 steps 3–6 group, a C7.1/cold-point move, or a group moved off an ineligible account under C5. Forced C5 moves take the placement charge and apply the cap in target choice (D20 §4). Bound reuse, parent-binding reuse in step 2, restored bindings and same-account retries are not placements. Observations use request-send time for headers/WS events, or poll-start time for polls, in the account's monotonic sequence. Receipt time is not evidence age. Only a strictly later as-of observation clears a charge; the same instant does not.

Evidence is weak when any gating window is unobserved, its observation precedes the latest placement, or its reset passed without a new observation. `placed_since_obs` counts placements newer than the oldest gating-window observation, or all placements while any window is unobserved. An account is capped only when weak and this count is at least `weak_evidence_new_sessions` (default 1).

Apply the cap in both branches of step 4, in step 5 and in C7.1, after the room partition and pacing skip. Uncapped accounts come first in C7 order. When every candidate in that set is capped, use the fewest placements since observation, then C7 order. New-session and forced C5 placement never refuse merely because all accounts are capped; a cap cannot prevent a forced move when an eligible account exists. C7.1 instead retains the group and its unexpired mark when every target with room is capped. Placement charges never affect the cold-point gate check and never cool or move a bound eligible session.

After any placement, wait `placement_poll_after_secs` (120) and check that every gating window has a newer observation. If not, issue one read-only GET poll using its own per-account `placement_poll_min_interval_secs` (300) budget, independent of the normal minimum, while respecting poll backoff and C9 exclusions. If this independent budget refuses a placement poll, the regular poll schedule still runs. The ledger records `placement{evidence: fresh|weak, capped, placed_since_obs, charge}` and `poll{reason: placement_evidence}`.

The ordinary weekly threshold is a preference among eligible accounts. On launch and resume, test the prior owner's reserve before reusing it. If it is protected, retain the model metadata and run normal destination selection. A sole eligible destination remains available even above the threshold. If no eligible destination exists and only a usage limit or its own reserve blocks the bound owner, a resume reopens the conversation on that owner without a move or placement (D45); its requests then get the ordinary limit answer. This needs the owner's menu, fetched or last known within the bound for existing launches. A disabled, paused, re-login, stale-link or payment state still refuses, and so does every fresh launch. The live settings editor accepts percentages from 0 through the configured near-reset threshold and affects subsequent placements only.

**The gate** (new-session placement):
- every 5-hour window is projected below `gate_5h_pct` (default 90)
- every weekly window is projected below `gate_weekly_pct` (default 90), or below `gate_weekly_near_reset_pct` (default 98) when its weekly reset is within `near_reset_secs` (default 18 000)
- the account is not drained
- the account is not known to be unable to serve the requested model (learned from earlier 400/403 errors for that model)

**Steps:**
1. If the session key is bound to account A, and A is eligible (C5) and not yet tried, use A. Two exceptions:
   - **Reset hold:** A is in `cooling(quota)` and its limiting window resets within `reset_hold_secs` (default 60). Hold the request until the reset instead of moving it; the intent is to preserve cache affinity; warmth is not guaranteed.
     - **During a request (F3).** The hold also applies when A answers *this* request with a pre-commit usage limit whose reset is within `reset_hold_secs`. The request then waits until the reset and retries A once from the retained copy, instead of failing over. This applies to HTTP, and to a WebSocket **upgrade**. An error on an already-open socket keeps the row 13a behaviour.
     - **Bound (S2).** The hold never exceeds `reset_hold_secs`, which stays well below both clients' timeouts (Claude Code 600 s; Codex stream idle 300 s). On a WebSocket **upgrade** it never exceeds `ws_upgrade_hold_secs` (10 s), because Codex's connect timeout is 15 s (C6.3). If the reset has not taken effect when the hold ends, normal failover applies at once. No separate client-timeout estimate is used.
     - **Scope (S3).** The hold is per request. A request whose hold ended does not stop the next request of that session from holding.
   - **Cold point:** see below.
2. Else, if the parent key is bound to account P, P is eligible and P has not been tried, bind the session to P and use it.
3. Else, let `E` be the eligible accounts that have not been tried, and let `G` be the accounts in `E` that pass the gate.
4. Partition `G` into `G_room` (the accounts with room, C7.1: `active < spread_threshold`) and the rest.
   - If `G_room` is non-empty, apply the C6.3 pacing skip and then the D20 uncapped/round-robin preference within it; order the remaining candidates by:
     1. the soonest weekly `reset_at`. Resets within 3 h of each other count as tied.
     2. among tied accounts, the soonest 5-hour `reset_at`, with unstarted windows last
     3. the lower projected usage on the binding window
     4. account id

     Take the first account.
   - If `G_room` is empty but `G` is not, order `G` by `active / spread_threshold` ascending, then by the pacing skip, then the D20 uncapped/round-robin preference, then by 1–4 above, and take the first.
   - A full account is never a refusal.
5. If `G` is empty but `E` is not, apply the same room partition to `E`, then the C6.3 pacing skip and D20 uncapped/round-robin preference. Take the most headroom within that set. If no account has room, first take the lowest `active / spread_threshold`, then apply pacing and D20 preferences, then headroom. This is the 2B fallback.
6. Bind the session, and the parent if it was unbound, to the chosen account.
7. If `E` is empty, apply C6 row 14 or row 15.

**"Unusable" stays narrow.** It means:
- a window at its limit, as **observed** (C5), except the Codex subscription-only limit when permitted credits are available. On credit-capable accounts with `allow_credits=false`, an *observed* 99 % counts as the limit. A *projected* 99 % only affects the gate and ordering for new placements; the account stays eligible, including for the 2B fallback. A projection never makes an account unusable and never produces a synthesized 429 or 400.
- auth still failing after one refresh (C5)
- the user pausing or disabling the account
- for a session already bound to it, a C7.5 reserve that alone blocks the account (D41). A reserve never makes the account unusable for placement statistics, health or credits; it only stops new requests through QB.

Overload, 5xx, short rate limits and network errors retry in place (C6).

Further rules:
- **Usage gates never move a session.** Placement charges are also excluded from the cold-point gate check. Gates and usage MUST NOT move a bound session. A bound session moves only in three cases, and then only at a request boundary:
  - its account fails the eligibility test in C5
  - it is cold and the cold-point rule applies
  - it is marked by the overload rebalance (C7.1)

  A C7.5 reserve that alone blocks the account counts as failing the eligibility test, under the hold-or-move rule of C7.5 (D41).
- **`last_used`.** Every HTTP request and every relayed WebSocket `response.create` updates the binding's `last_used`, set to the end of the response. Idle time is measured over the whole session identity group, sub-agents included.
- **Pinned sockets keep their binding.** A binding referenced by an open pinned WebSocket is never expired or evicted.
- **Cold point.** A binding is cold when it has been idle (`now - last_used`) for at least `rebalance_idle_secs`, default 3600. That is never below the longest prompt-cache TTL in use for the provider. This is an operational idle threshold for considering a move, not proof that every provider cache has expired or that moving preserves reasoning.
  - A cold session is re-placed (steps 3–6) **only if its current account fails the gate or has `active ≥ spread_threshold`** (C7.1). In the first case a forced move would probably come soon anyway; in the second the account is already full. Either way, moving at a cold boundary is cheaper than moving mid-session.
  - A cold-point target must be eligible, pass the gate, have known non-stale quota and have room, including pending mark reservations. If no such target exists, the session stays (D20 §4).
  - Otherwise the binding stays, for up to `session_binding_max_secs` (default 7 days).
  - Why not re-place every cold session? In the tested V2 cases, moves completed with evidence consistent with earlier hidden reasoning being dropped (D10). Compatibility is not guaranteed outside that evidence. A move that is not needed is therefore not free.
  - `[websocket] idle_close_secs` MUST be smaller than `rebalance_idle_secs`.
- **Moves.**
  - They happen only at request boundaries, atomically for the whole session group.
  - A running stream is never moved.
  - Every move is logged to the ledger with: reason, account from and to, request bytes, and the cache-hit result of the next turn when the usage fields show it.
- **Persistence.** Bindings are persisted write-behind, at most 60 s late, to `state/bindings.json`, and flushed on drain and on exit. LRU capacity is 20 000. They are exported and imported on takeover (C11).
- **Unbound requests** (no key, C8) stay on the family's **last-used account** until it becomes ineligible. Selection then runs once, and the result becomes the new last-used account.
- **WebSocket selection** runs once per connection, on the upgrade (C6 row 13). The connection keeps that account until it closes.
- **Drained account at a cold point (S7).** A drained account fails the gate, so a cold session on it is re-placed. The idle threshold is intended to reduce the cache cost of that move; it is not a zero-cost or compatibility guarantee. A warm session stays until it goes cold.
- **Drain vs pause.**
  - Drain stops new placements on the account, and existing sessions stay.
  - Pause (C5 `user_state`) moves existing sessions away at their next request.
  - Neither is required for normal use.

### C7.1 Session spreading and overload rebalance (D15)

D11 places every new session on the account with the soonest weekly reset until its gate fails, so sessions concentrate on one account while others sit idle. D14 made rate limits never move a session. This subsection adds the user's rule (D15):
- Spread new sessions before an account is full.
- When sessions are already concentrated on an account that keeps hitting its rate limit while another account has room, move a bounded number of them, accepting possible cache loss and full-input retransmission cost.
- When sessions are already well spread, a rate limit moves nothing.

The design was independently reviewed (`.sandbox/reviews/D15-review.md`).

**Terms.**
- **Group.** The unit C7 binds (C8): the Codex root `session-id`, or a Claude root session together with its agents. Everything in this subsection counts groups, never keys.
- **Active.** A group bound to account X is active when one of these holds:
  - it has a request in flight on X
  - it has an open pinned WebSocket on X with a response in flight
  - its `last_used` is within `active_window_secs` (default 300)

  `active(X)` is the number of active groups bound to X. It measures current load, not cache warmth.
- **Spread threshold.** `spread_threshold` (default 5, overridable per account with `[accounts.<id>]`). It is a spreading heuristic, not a measured capacity (D15), and it never refuses a request.
- **Room.** Account B has room when `active(B) < spread_threshold(B)`.
- **Request boundary.** A new HTTP request, or a WebSocket upgrade. These are not boundaries: C6.3 in-place retries, C7 reset-hold retries, and same-account token or network retries (C6).

**Placement** of new sessions is C7 steps 3–5:
- Accounts with room come first.
- If none has room, the account with the lowest `active / spread_threshold` is used.
- The C6.3 pacing skip applies within whichever set is used.

**Overload trigger.** The account runtime evaluates it each time a rate 429 reaches a client on account A. Under C6.3 that is a relayed HTTP 429, a relayed WebSocket rate error frame, or a 1012 close for a rate error. A is **overloaded** when all of these hold:
1. Within the last `overload_window_secs` (default 600), such events hit at least **3 distinct groups** bound to A.
2. `active(A) > spread_threshold(A)`.
3. An eligible account B of the family passes the gate, has room, and `active(A) − active(B) ≥ 2`.

Some outcomes never count toward the trigger, because they are not account concentration:
- upstream 429s that the hold absorbed
- row 2 (quota)
- row 10 (5xx, 529, overloaded), including model-capacity errors such as "Selected model is at capacity"

**Marking.** When A is overloaded, victims are chosen among the groups bound to A.
- **Order:** smallest last request bytes first, since that is the cost of the uncached re-send; ties go to the longest idle time.
- **Skipped:** any group with a request or a WebSocket response in flight, or unknown full-input cost. Restored and continuation-only input has unknown cost until full input is known; `victim_skipped_unknown_cost` measures this exemption.
- **How many:** at most `min(active(A) − spread_threshold(A), 2 − marks already made for A in this window)`. Marking stops as soon as `active(A) − active(B) < 2` would hold after the move.
- **The mark** is `{from: A, target: reserved B, expires: now + overload_window_secs}`. Its reservation counts against destination room until execution, replacement or expiry. It is held in memory with the bindings and is not exported on takeover.
- **Idle pinned socket:** if the marked group's pinned socket is idle, close the client socket with 1000, as in C6 row 13c. The reconnect's upgrade is then the group's next request boundary.
- **Ledger:** log `overload_detected {account, active, threshold, groups_hit, marked}`. When conditions 1 and 2 hold but no account has room, log it once per window too, so that "well spread, no move" is visible.

**Moving.** At a marked group's next request boundary:
- Move if the mark is unexpired, `active(A) > spread_threshold(A)` still holds, and an eligible account with room passes the gate. Then skip step 1, run steps 3–6 restricted to accounts with room, and bind the whole group there (C7 "Moves").
- The marked target is a capacity reservation, not a constraint. At execution, reselect among currently eligible accounts with room, using C7 order and destination-specific guards; a disabled or cooling reserved target cannot prevent moving to another eligible one.
- If the only targets with room are capped, or any remaining discretionary guard vetoes the move, stay on A and keep the unexpired mark while `active(A) > spread_threshold(A)` still holds (D20 §4). Otherwise clear the mark and stay on A. A guard veto never converts the move to a forced C5 move.
- Log the move when it executes: `binding_move` with reason `overload`, the request bytes, and the next turn's cache result.

**What never moves.**
- The request that received the 429. Row 3 never fails over.
- Any group that is not marked. A rate limit alone moves nothing.
- Anything when no account has room. The sessions are then well spread, and a 429 only paces.
- A running stream, an in-flight request, or a WebSocket with a response in flight.

**Discretionary movement guards (D20).** Rebalance and cold-point moves require dwell 1,800 seconds, revisit 3,600 seconds, at most 3 discretionary group moves and 4 discretionary provider moves per 600 seconds, and known full input at most 8 MiB. Group and provider pool budgets count only discretionary moves. D20 §4 removes the destination-quiet guard. A target needs eligibility, the C7 gate, room, and non-stale quota evidence; no recent successful request is required. Weak targets accept one moved group until observed; all-capped move destinations retain the mark rather than invoking the new-session fallback. A move cannot take the target above its threshold or leave it more loaded than the source. Forced C5 moves are recorded but never blocked by or counted against these guards, including the retained-history cap. Account ID determines the provider movement pool.

**Speed.** The cure is deliberately slow: at most 2 moves per account per window. Placement is the main lever.

**Interaction.**
- **Pacing (C6.3):** unchanged.
- **Drain:** a drained account fails the gate, so it is never a target. Its groups may be victims.
- **Pause:** unchanged; it causes forced moves.
- **Takeover:** marks, the 429 history and the window budget live in memory only. The new instance rebuilds `active` from the imported `last_used` and starts with an empty history.

**Observability.**
- `AccountView` (C11) gains `active_sessions` and `spread_threshold`. The tray shows the count against the threshold.
- The ledger records `overload_detected` and `binding_move{reason: overload}`. These are the inputs for tuning `spread_threshold`.

### C7.2 Explicit root-session routing intent

`routing.mode` defaults to `rebalance` (existing C7/D15 behaviour). `recover` keeps an eligible bound account and permits only recovery from ineligibility. `strict` does not automatically change its local account ID and requires a classified root identity. It may refresh/reconnect that account, but pause, quota, auth, payment and credit restrictions still prevent dispatch. An unavailable locked account returns a provider-shaped HTTP 409 `routing_policy_blocked`, except that a bound-account quota limit returns its genuine HTTP 429 (or a provider-shaped quota 429 when no original response is available) and a bound account blocked only by a C7.5 reserve returns the synthesized C6 row 14 429 (C7.5); none of these responses triggers selection of a different account. Discretionary movement guards retain a healthy current account; forced C5 recovery is never refused by those budgets. Strict authority alone fails closed on policy persistence failures.

The authenticated routing admin API registers opaque projects and applies root-session overrides. Effective settings are global defaults → explicitly associated project baseline → explicit root override. Children inherit the root. A project edit affects new associations; existing baselines stay until explicitly edited. Display labels never select policy. Session handles are full SHA-256 hashes of canonical C8 root keys, separate from the short dashboard display IDs.

Only explicit project/session intent and strict anchors require durable policy writes. Default routing history remains in memory. Policy files are bounded to 16 MiB, 20,000 roots and 1,024 projects. A policy write, recovery or startup failure blocks dispatch only for affected strict sessions, including a strict first placement. Non-strict sessions continue on eligible accounts, quarantine damaged evidence and raise `core_warning`. Normal binding LRU eviction cannot erase a strict anchor. Takeover retires the old writer before handover.

`reset_wait_secs` is a root/project setting in 0–120 seconds; global defaults retain `routing.reset_hold_secs` (60). It is separate from credit permission. Global `routing.mode = strict` is rejected: strict requires a classified root policy. Churn safeguards in C7.1 govern discretionary movement only; inability to satisfy them retains a healthy bound account. Unknown full-input cost suppresses discretionary movement. Idle socket pins protect bindings without counting as active demand.

Associating a project preserves an explicit root override unless `inherit: true` / CLI `--inherit` is supplied. A history-only root follows current global defaults. Startup captures strict anchors before pruning legacy bindings. Serving rechecks current intent and account eligibility after pacing/reset waits, including WS create/reconnect. Readers use immutable intent snapshots; disk writers never hold the binding/read lock across I/O. Forecast remains observation-only. The pre-commit deadline and WebSocket upgrade envelope are active, as ratified by D20 §4.

`routing.request_timeout_secs` (default 300 s) bounds the whole HTTP pre-commit path, including preparation, selection and holds, refresh, dial and retries. If it expires before response headers, return a provider-shaped HTTP 504. It never cuts off an already committed stream. The WebSocket upgrade has its own overall `ws_upgrade_hold_secs` envelope (default 10 s), including refresh and dial, below Codex's 15 s connect timeout (C6.3).

### C7.3 Accounts also used outside qb (D30)

This protection needs no setting. When observed usage rises beyond the noise
band without attributable qb traffic, the account is marked as also used
outside qb for the rest of that window and the next. A full observed clean
window is required to clear it; a timer or a missing usage report is not enough.
Existing sessions may keep using their source account. While that account can
serve, no session moves from it onto a marked account, not even through a pin.
A session whose own account cannot serve (health including short holds, pause,
drain, C7.5 reserve, or deleted) and a new session follow one order: an
eligible unmarked account, then a marked one as a last resort (D30 amendment
1). Strict anchors apply first, and so does a near-reset hold where the request
can still wait; a resumed launch does not wait. All other gates and the move
guard still apply.
A source that was only filtered from one attempt, by a retry or a full
WebSocket cap, still counts as able to serve, and so does a healthy source that
lacks only the requested model. An unmarked account whose WebSocket pool is
full still goes before a marked one: the session is sent to HTTP instead. Image requests keep the stricter
rule: a bound image session never moves onto a marked account.
Saved routing anchors remain source authority when a binding image is absent
or stale.

A failed write of the detector's record is not lost evidence: qb keeps tracking
in memory, logs `outside_usage_state_write_failed` once, retries at the next
applied poll and logs `outside_usage_state_write_recovered`. A mark is cleared
only after the clear is written. An unreadable record or an exhausted bound
makes the state unavailable. That protects a source that can serve like a mark
on every other account, but never strands a stopped or new session. It is
reported as `outside_use_state_unknown`, separately from
`outside_use_destination`, and is not positive outside-use attribution or an
authentication failure.

A bound session at its account's learned WebSocket capacity first waits briefly
for its own slot within the original upgrade deadline, then receives 426 for
same-account HTTP fallback. For a model-entitlement reconnect, the capacity
preview uses the remembered model in both candidate collection and selection.
If the entitled destination is capacity-capped, the upgrade returns 426 after
the existing bounded capacity wait. HTTP selects by the requested model and
ordinary move rules. Capacity never authorizes a binding move. New
sessions retain ordinary D20/D30 placement and weak-evidence protection. A
freshly reset destination still has weak evidence.

<a id="move-protection"></a>

### C7.4 Repeated account moves and measured rereads (D29)

The move guard is separate from the C7.1 discretionary limits. A first placement is not an account change. A proposed change must pass the guard at commit. Discarded permits consume no move, and stale permits cannot commit.

- **Session.** Defaults allow one move in ten minutes and three in one hour. A newly observed unusable source after arrival with changed evidence permits recovery subject to the return and global rules. Within 30 minutes, returning to a previous account normally needs changed evidence observed after departure. When the current source newly fails and that previous account is the sole eligible target, an emergency return is possible. Only the first rescue within retained one-hour history may exceed the session count limits. Charge it. Further moves in that history must respect those limits.
- **Global.** Default to six incidents per rolling ten minutes. A known shared failure of one source with the same observed unusability evidence counts once. Healthy-source moves and moves without sufficient evidence count separately. An attempt to add a seventh distinct incident trips the guard for 240 seconds by default. While tripped, neither a shared failure nor an emergency return can override it. Expiry or authenticated `POST /admin/v1/routing/move-guard/clear` clears the global trip and global history, preserving session limits and return evidence.
- **Observation.** Report refusals and issue a warning on trip. For the first destination turn compare uncached input with the median of up to eight comparable prior samples for that session. Count only the nonnegative excess. Missing evidence is unknown. Report rolling one-hour and 24-hour totals with measured and unknown counts and the observation start. Crossing the measured hourly threshold (default 100,000 extra tokens) raises a warning. This is a retrospective estimate, with no spending authority or automatic cost cutoff.

For a completed move with an unknown reread cost, the local ledger records one bounded reason. Completion, model, usage or a comparable baseline may be missing. Usage can also be invalid or the models may differ. Pending and measured rows omit the reason. A missing completion signal alone cannot establish why delivery ended.

[D37](decisions.md#d37) describes a planned preference and additional protections. It adds no move reason to the current C7 rules.

### C7.5 Per-account quota reserves

The operator can leave part of an account's subscription available for other work. Each account has independent integer percentages `reserve_5h` and `reserve_7d` in the account settings. Omitted or zero disables that window. Valid values are 0 through 100 inclusive. A reserve of 100 keeps the whole window: the account is never dispatched through quota-baton while it is set, and routing treats it as unusable (it never ends by itself), so with no other eligible account the answer is C6 row 15, not a retry. A partial account PATCH preserves omitted settings. A rejected edit changes neither window.

Before dispatching a new request, require remaining quota strictly above every effective reserve. This applies to a continuing session, a retry and the last available account. A reserve does not change account health or grant permission to use credits. Treat missing, invalid or stale window evidence as insufficient to use a protected window. A reading of the current window must be no older than 900 seconds.

**Reserve visibility.** When present, `reserve_status` on an admin account reports each configured window’s original hold reason, policy and separate results for new and already assigned conversations. Derive these from the core selection evidence before rounding. Keep raw meter readings even if a manual release supersedes their use in selection. The stricter window wins. A pass only clears the reserve check. Health, user controls, model and routing constraints still apply. Keep in-flight attempts (including connection setup and retries) separate from recent activity and paid usage. No current permission can be inferred from an offline view or an older core that omits the field.

**Flexible and fixed reserves.** A saved reserve without a policy stays fixed. For a window with no previous reserve or selection, the account editor starts on Flexible. Save the two percentages and the complete account `quota_policy` together under one revision. The flags `soft_5h` and `soft_7d` are independent. Neither a disabled floor (0) nor a full hold (100) changes meaning.

For a flexible window at its threshold or below, use zero as the effective floor for this decision only if the remaining percentage exceeds 1 plus twice the larger of the recent and window-average consumption rates times the hours from observation to reset. Both rates must be finite and positive. Require a single matching window, identical percentage, observation and future reset, a reading at most five minutes old, and an untruncated recent measurement with no change in bound conversation count during that span. Evaluate both rates at observation time. Missing evidence keeps the floor. Recheck at admission. After a single new binding since observation, already assigned conversations on that account can continue through dispatch checks. A second new placement must wait for fresh evidence when it depends on releasing that floor. Never change the stored amount or paid-credit permission. This is an estimate, so use Fixed to protect another person's share.

**Planned resets by provider.** `routing.codex_reset_at` and `routing.claude_reset_at` are independent UTC Unix timestamps in seconds. Zero and past dates are inactive. A live edit accepts zero or a future time within 366 days. On each new placement, use the earlier of that provider’s time and the account’s active deadline, including a verified Codex credit deadline. An equal time uses the shared setting. Keep the other provider’s time and the saved account setting intact, including when clearing a shared date. A missing credit estimate does not suppress the shared setting. Only an earlier personal deadline with explicit consent may trigger a move. A shared date alone does not expand the spread threshold, move existing work, change reserves, reset usage or redeem a credit.

The app shows the shared countdown and a forecast for the current weekly window (5-hour if weekly is absent). The earlier of the actual reset and the shared time bounds this forecast. A personal assignment deadline does not change the provider’s countdown. Show measured pace against the rate needed to reach the reserve, flag a potential 5-hour interruption, and distinguish incomplete observations. Do not assume recovery at a planned time or pool percentage points across subscriptions. The separate continuity estimate respects earlier individual deadlines.

In the tray, show availability for both providers and a short pace assessment only for active shared deadlines. Keep credit use and immediate limits visible. Put ordinary forecasts and reserve details in the provider and limit tooltips. Use the same observation window and sample filtering as the app. Distinguish a five-hour limit that may interrupt the current workload from one that only matters at the required pace. A changed or cleared setting invalidates any pending read. Displaying the schedule must not mutate the placement policy.

For a fixed workload split, compare each eligible account’s usable balance above the reserve or credit guard with its own measured rate and time left. The highest required-to-current rate ratio identifies the account that needs the largest increase. The last projected finish time may belong to another account. Do not extend the current balance past its actual reset or assert a pool-wide multiplier when measurements are missing or the 5-hour window could block the current or required rate. A shared plan is display and placement guidance only. Never use the displayed multiplier to trigger a move, change Fast mode or spend credits.

**Timed Codex speed override.** The default is to preserve CLI requests. An authenticated settings patch can set `codex_speed[id]` to `{mode, until}` on a known Codex account or clear it with null. The end is an exclusive Unix timestamp in seconds. Only the actual destination account controls the speed of each Codex HTTP Responses POST or WebSocket response.create, including retries. Fast sets the top-level `service_tier` to `priority`. Standard removes it. Preserve the original payload for retries and for expiry or removal. Keep the CLI exception for guardian reviewer requests. Never alter admission, credit permissions, model, effort or an in-progress response. An active override that cannot be applied safely fails locally before sending. The upstream service determines the actual tier. The app may suggest the shared deadline as a one-time initial value.

**Codex speed control.** Automatic control defaults to off. An explicit live settings change selects Balance or Boost, an exclusive end time and a closed set of Codex accounts. The active global plan takes priority by default. It preserves account overrides and their expiry times. When the plan ends, only unexpired overrides resume. With `account_first` enabled, a live override wins for that account. Balance subtracts the measured consumption rate of fixed accounts from the target rate for accounts sharing a deadline. Use comparable capacity estimates after reserves and count overlapping limits once. Hold automatic changes when the comparison is uncertain. The choice to slow down CLI Fast is independent.

**Late reset.** The settings screen proposes a three-hour grace period for new plans. With `after_goal: true`, the entered time is the usage target and `until` is the exclusive hard stop three hours later. Show both times before applying. Without the option, including legacy plans, the target remains the hard stop. A planned reset at the target is only an estimate. Earlier separate Balance deadlines and reset-credit cutoffs remain binding. A fresh observation from the same quota cycle is required after the target, including for reserve access. Never move the target forward, extend the grace period on restart or carry permission into another cycle. During grace Boost keeps its normal rules. Balance treats remaining usable quota as overdue while still requiring a valid forecast, account and credit checks, and the final dispatch guards.

**Spending reserves during a Codex plan.** The app proposes **Reserves included** for a new plan. Only explicit application of `use_reserve: true` in Balance or Boost can make a selected account’s 1–99% short and weekly reserves available. Do not rewrite its stored percentages or flexible/fixed rules. **Account rules**, an omitted choice, a legacy plan and a shared deadline alone preserve C7.5. A 100% block, a paused account, a restriction on new conversations, actual limits, credit protection and payment restrictions remain binding. This permission does not authorize Fast.

Apply the same effective floors to assignment, the next turn of a continuing conversation, the last check before a write, forecasts and both displays. Never interrupt a response. A current weekly observation alone can support the temporary permission. Preserve the last known cycle even when a reading becomes stale, and withhold permission on uncertain data. The permission cannot survive the relevant deadline, a changed cycle or target, removal, deactivation or a restart. An explicit new application is required. The UI exposes the effective end separately from the stored plan.

Decisions apply to the actual destination at each send, including retries and existing WebSocket connections. Keep the CLI payload for unsupported models, special tiers, ambiguous inputs and uncertain automatic changes. Do not retry, move conversations, touch Claude, change effort or redeem a reset credit to control speed.

**Conflicting Codex usage reports.** Evaluate deductions and resets per account and window. Retain the last confirmed amount while a conflicting recovery awaits a direct usage check. Share the existing poll schedule, including backoff. Exclude unconfirmed recoveries from history, forecasts, acceleration and decisions to lift a limit. A late poll or a report from an earlier cycle cannot undo a confirmed reset. A short window reset does not clear a weekly limit.

**Balance.** Use the earliest of the plan end, the shared Codex deadline, the account goal and the weekly reset. If the weekly window is absent, use the short reset in its place. A grant goal uses the selected grant five minutes before expiry. Do not substitute another grant. A short window resetting before it binds does not shorten the weekly spending target.

Estimate the time to the first binding reserve at the measured consumption rate. Clipping that estimate to the reset time would hide a shortfall when the reset itself is the deadline. The estimate grants no permission past a reset. Keep the CLI tier when consumption is on pace. Allow 5% of the time left for variation, bounded to 30–300 seconds and then capped at 20% of the time left. Balance may lower CLI Fast only when the global choice permits it and even the latest estimate reaches the reserve before that window resets and earlier than the target by more than this tolerance. Wait 60 seconds after lowering Fast before raising it again.

When even the earliest estimate exceeds the time left by more than the tolerance, divide that estimate by the time left to get the ratio `r`. The target Fast share among eligible standard requests is `min(1, 3 × (r − 1))`. The factor of three controls how strongly Balance reacts to a shortfall. At `r ≥ 4/3`, request Fast on every eligible standard request, even if the deadline appears out of reach. For smaller shortfalls outside the tolerance, raise the first eligible request and count it toward the share on subsequent sends. HTTP and WebSocket sends share this calculation per account. Recompute the ratio at dispatch, subtracting any wait from both the estimated time to depletion and the time left. Several sends may use the same fresh observation.

Boost requests Fast for every supported, safe request in scope. Both modes use the effective reserves described above and preserve every other admission check. Require fresh usage, sufficient headroom after allowing for in-flight requests, disabled paid fallback and confirmed zero credits before raising a request.

Evaluate the next request from observed quota use and time left. The provider can report `default` or `auto` even when requests sent with `priority` run faster. Treat all reported tiers as diagnostics. A cancellation or interruption also leaves the outcome uncertain. Continue Balance in each case and apply the usual rules for explicit upstream errors. A tier request cannot guarantee throughput or a billing cap.

Recheck settings, account changes, observed usage and time before dispatch. Stop on an observed cycle change or goal replacement. After a core restart preserve the saved plan for review and require explicit reapplication. Preserve manual overrides through restarts until their own expiry.

**Deadline priority.** Off by default. `boost_until` is a UTC timestamp in seconds, with zero meaning off. For Codex, `boost_expiry` instead targets five minutes before the earliest eligible dated reset credit in a fresh, consistent inventory. Read the inventory separately from the ordinary usage poll, without invalidating an open confirmation. Never redeem a credit for priority. In the absence of an existing assignment, parent, explicit preference or root hint, prefer the earliest active deadline among the remaining candidates after normal eligibility, gate, load and pacing checks. Prefer a deadline only if even the earlier end of the projected range would miss it. Without a rate, an account with a quota snapshot but no current binding history, pending work, traffic, count change or in-flight request may receive its first placement, never an automatic move. Allow one percentage point for rounding and account for the unobserved interval. Compare half to double the recent rate when the active count has changed or the sample track was compacted. Treat reset timestamps within one second as the same future reset, using the earlier one. Do not use this ranking estimate to release a reserve. For a fresh conversation with no outstanding priority, prefer the other eligible candidates if an account would reach its reserve before its own reset and any configured deadline, strictly ahead of all the other candidates even after accounting for observation age and rounding on every candidate. Compare seconds to the first binding 5-hour or weekly reserve, never add percentages across windows or accounts. A missing comparison, overlapping ranges, or a sole eligible account preserves normal ranking. Equal active deadlines use ordinary ranking. A deadline cannot start work, force a move, change effort, relax a fixed reserve or enable paid usage.

The separate `boost_existing` opt-in lets an eligible conversation move at the next request in Rebalance mode while the deadline is active. The default remains off. Keep explicit account spread thresholds. For the shared default, allow a temporary threshold of at least 32 on the selected account. Require an unpinned group with no request in progress, a known prior request size of at most 512 KiB, an eligible destination, and at least 60 seconds since the destination's last count change. Keep model entitlement, reserve, placement, pacing, return and move budget checks. A priority move cannot fall through to a different account if its intended destination fails. This option does not relocate open sockets or interrupt a response.

Idle windows (D41). With no traffic a provider keeps reporting the last window, so these shapes count as remaining 100 %:
- a reading taken before a reset time that has passed (`observed_at < reset_at <= now`), at any age; a refresh is still scheduled;
- a fresh reading of a window with `used 0` and no reset time (unstarted);
- a protected window absent from a snapshot whose own observation is no older than 900 seconds.

A reading taken at or after a reset time that has passed is judged by its percentage like any current reading, so a provider that still reports the old usage keeps the account blocked until the next reading. Schedule a refresh when any protected window is missing, stale (older than 600 seconds), past its reset or blocked by anything other than a fresh crossing, subject to the configured polling minimum and failure backoff. An operator choosing a longer poll minimum can therefore see a pause between readings. Leave routing unchanged when both reserves are off. Never interrupt an already dispatched request to enforce a reserve. Even with a fixed reserve, requests already running, provider reporting delays, concurrent work and usage outside quota-baton can reduce the actual remainder below the configured threshold.

Bound sessions (D41). When a C7.5 reserve alone blocks the account a session group is bound to, the next request follows the rule for a genuine limit on that window:
- **Hold or move.** A crossing whose window resets within the root's `reset_wait_secs` holds (C7 reset hold) when the request can wait for it, and then does not move. When it cannot wait — a WebSocket upgrade whose reset is beyond `ws_upgrade_hold_secs`, a launch or resume, or a hold that ended before the reset took effect — the crossing moves like one beyond the bound (C7 step 1, S2); within that bound after a passed reset the block also never moves. When both reserves block, the one that lasts longer decides: a crossing outlasts stale or missing evidence, and of two crossings the later reset wins, so a near 5h reset is no hold while the 7d reserve still blocks after it. Beyond the bound the group moves to another eligible account with move reason `reserve_blocked`. The destination passes every destination-side check, including its own reserves.
- **Evidence.** The move guard identifies the incident by account, window, reset time and whether the reserve was crossed or its evidence is missing; the remaining percentage is excluded, so every group leaving one reserve-blocked account shares one global incident. A crossing is changed source evidence and may override the ping-pong guard once, like an emergency return. Stale or missing evidence is an absence, not a new observation. It never moves a group by itself: the request first refreshes usage (the same bounded pre-poll that precedes a row 14 or 15 answer) and selects again. Only when that refresh still leaves the evidence stale or missing does the group move, and missing evidence additionally needs a quota reading to exist; such a move uses the ordinary session limits, never the emergency allowance. This covers a reload after sleep or a stop, when every persisted reading is old.
- **Strict** sessions never move and get the row 14 answer.
- **Codex WebSocket.** The reserve is part of runtime eligibility: an idle pinned socket closes under row 13c, an unsent `response.create` on a reserve-blocked pinned socket closes it the same way (1000 with an empty reason; ledger outcome `account_ineligible`), and the reconnect is answered by selection (a move) or row 14 with the C6.5 explanation. A Codex move also drops hidden reasoning (D22).
- There is no automatic move back when the reserve recovers; only the normal cold rebalance applies.

When a request on a reserve-blocked account cannot be served, answer C6 row 14, never row 15.

Placement headroom. New placements (when another candidate exists) and cold-rebalance destinations treat an enabled reserve as a lower gate: the window gate becomes the lower of its configured value and `90 - reserve` percent used, so a destination keeps at least 10 percentage points above its reserve. Projection, in-flight allowance and placement charges are unchanged. As the only candidate an account is placed as before.

Visibility. Each transition of an otherwise usable account into, between or out of a reserve block records an activity event `reserve_blocked` or `reserve_cleared` with the window, reset time and `reserve` facts (cause `crossed`, `stale`, `missing`, `expired` or `full`, remaining, reserve, overshoot) and logs one line. A block with a cause other than `crossed` that lasts longer than two poll intervals logs a warning. The selection gate is named `reserve` in diagnostics.

## C8. Session keys and the allowed body peek

### Claude

- `sid` = `X-Claude-Code-Session-Id`
- `aid` = `X-Claude-Code-Agent-Id`
- `paid` = `X-Claude-Code-Parent-Agent-Id`

| Condition | Key | Parent |
|---|---|---|
| `aid` absent or `main` | `claude:{sid}` | none |
| otherwise | `claude:{sid}:agent:{aid}` | `claude:{sid}:agent:{paid}` if `paid` is present and not `main`, else `claude:{sid}` |

### Codex

- Key = `codex:{session-id}`. The value comes from the header `session-id`, which also matches `session_id` and `Session-Id`.
  - Codex 0.162.1 sends the **root** session id in this header for subagents as well. It equals the root `prompt_cache_key`.
  - So one key binds the root thread and all of its subagents to the same account. No parent logic is needed. (Source: R6 §3.1.)
- Fallback: `session_id` from the JSON in the `x-codex-turn-metadata` header.

### Fallbacks, unbound requests and the allowed body peeks

**Claude:** `X-Claude-Code-Session-Id` is unverified for genuine Claude Code sending to a custom base URL. V1 records whether it is present.
- **Fallback 1.** When the header is absent, a bounded **tail scan** of the body looks for `metadata.user_id` and takes `session_id` from it.
  - The scan covers at most the last 64 KiB, and only if the body is identity-encoded. It allocates no DOM.
  - In Claude Code bodies, `metadata` comes near the end, before `max_tokens` (R3 §3.3).
  - The key is then `claude:{session_id}`.
- **Fallback 2.** The request is **unbound** and follows the C7 unbound rule (stays on the family's last-used account).

**Codex:**
- **Fallback.** Take `session_id` from the JSON in the `x-codex-turn-metadata` header. This is needed for `/v1/alpha/search`, which sends turn metadata but no `session-id` (`ext/web-search/src/tool.rs:195-207`).
- Guardian reviewer sessions also send the root `session-id` (`core/src/client.rs:595-603`). They therefore share their parent's account, though their prompt-cache key differs.
- **Conversation headers, observation only.** For Codex requests the relay also reads the `thread-id` and `x-openai-subagent` header values, only to compute the ledger `conv` digest (C12). They never form or change a key, group, placement or move, and the raw values are not kept in the ledger, admin API, logs or state.

**Allowed body peeks**, for Claude `/v1/messages` only:
- Fallback 1 above.
- A head scan of at most 64 KiB for the top-level `"model"`.

Both apply only to identity-encoded bodies, allocate no DOM, and never feed into rewriting.

**Codex bodies:** D22 launch-scoped requests permit a bounded side-copy peek of the top-level `model` in HTTP responses/compact requests and WebSocket `response.create` frames, including bounded decompression for HTTP. This validates catalog entitlement without supplying a session identity or rewriting forwarded bytes. A validated client model pick may be recorded before placement; that metadata update neither moves the binding nor overrides routing policy or launch consent. Search requests use the launch's current model because their schema has no model selector. Unscoped Codex responses/compact requests use the same bounded model-only peek for R30 entitlement selection; malformed or incomplete metadata does not rewrite the body or invent a model. C8 session identity remains header-derived. The debug-only `shape-capture` and `phase0` builds have the additional inspection allowed by architecture §13.

## C9. Usage signals

Every source normalizes into the account snapshot `windows[]` (`name`, `used_pct`, `reset_at`, `status`), plus `plan`, `credits`, `source` and `observed_at`. The value formats below come from the official clients and must be confirmed in **[V1]**, **[V3]** and **[V5]**.

| Source | Fields |
|---|---|
| Claude response headers | `anthropic-ratelimit-unified-{5h,7d,7d_oi,7d_sonnet}-{utilization,reset,status}` (utilization is 0..1; reset is a unix time), `-status`, `-reset`, `-representative-claim`, `-overage-status`, `retry-after` |
| Codex response headers | `x-codex-{primary,secondary}-{used-percent,window-minutes,reset-after-seconds,reset-at}`; the window is named from its minutes (300 is `5h`, 10080 is `7d`, any other positive value is `<n>m`; an explicit zero or invalid duration is a placeholder and is skipped); `x-codex-plan-type`, `x-codex-limit-reached`, `x-codex-active-limit`, `x-codex-credits-{has-credits,unlimited,balance}` |
| Codex WebSocket event `codex.rate_limits` | `rate_limits.{primary,secondary}.{used_percent,window_minutes,reset_after_seconds\|reset_at}`, `limit_reached`, `credits`, `plan_type` |
| Codex poll | `GET https://chatgpt.com/backend-api/wham/usage` with `Authorization`, `ChatGPT-Account-Id` (this casing, as Codex's backend client sends it, `backend-client/src/client.rs:277-278`), `Accept: application/json` and `User-Agent: quota-baton/<ver>`. Response: `rate_limit.{limit_reached, primary_window{used_percent,reset_at}, secondary_window{...}}`, `plan_type`, `credits` **[V5]** |
| Claude poll | `GET https://api.anthropic.com/api/oauth/usage` with `Authorization`, `anthropic-beta: oauth-2025-04-20`, `Accept: application/json` and an honest `User-Agent`. **Verified live (V5, 2026-10-13):** 200, shape `five_hour{utilization, resets_at, …}`, `seven_day{…}`, and nullable sub-buckets (`seven_day_opus`, `seven_day_sonnet`, `seven_day_oauth_apps`, plus others with opaque names). `utilization` is a **percent 0..100** here, so do not guess the scale; only the response *headers* use fractions 0..1. `seven_day_opus` and `seven_day_sonnet` are model-scoped sub-buckets. Other names are ignored. **Verified live (2026-11-21, R33; generalized in D33, 2026-11-27):** the body can also carry `limits[]` rows `{kind, group, percent, severity, resets_at, scope, is_active}` while top-level slots are `null` or absent. Whenever a top-level slot (`five_hour`, `seven_day`, `seven_day_opus`, `seven_day_sonnet`) is non-null, it wins; otherwise `limits[]` acts as a typed fallback (`session` with null scope → `5h`, `weekly_all` with null scope → `7d`, `weekly_scoped` with `scope.model.display_name` equal ASCII case-insensitively to `Fable`/`Opus` → `7d_oi`, `Sonnet` → `7d_sonnet`). Unknown kinds and display names are ignored and no row string is stored. An unstarted zero-usage window (`utilization == 0` with explicit `resets_at: null` or `reset_at: null` and no malformed reset fields) is complete for both Claude and Codex. |

Polling rules (architecture §8):
- `active`와 `paused` 계정 중 `ready` 상태이고 요금제·결제 제한이 없는 계정은 설정한 주기에 따라 사용량을 조회한다. 대화와 상태 창이 모두 닫혀 있거나 최근 응답 헤더로 사용량을 확인했어도 계속 조회한다. 조회 시각에는 분산 지연과 스케줄러 지연, 아래의 조회 제한이 적용된다.
- 사용량 조회와 인증 갱신은 `user_state`와 계정의 `drain` 설정을 바꾸지 않는다. 일시정지 중에는 대화 배정과 계정 알림을 계속 막는다(C5). 일시정지하거나 새 대화 받기를 중단한 계정에는 리셋권을 자동으로 쓰지 않는다(C9.1).
- A `cooling(quota)` account is polled at least hourly.
- A poll answered with 401 follows the data-plane rules in C6, including the Claude Code update check before rows 4 and 5 and the linked-account rule in C5.
- **Linked accounts at startup and before each poll:** if the CPA file shows a newer `last_refresh` than the stored token, reload it first. The quota watcher ignored 2,704 such 401s and stayed blind for days (R8 I-07).
- Every candidate is polled immediately before C6 row 14 or row 15 is answered.
- The minimum interval per account is 5 minutes. A D20 placement-evidence poll has its own budget of one per account per 5 minutes and may run inside the regular interval; an explicit operator `refresh-usage` also has its own minimum-interval budget so automatic polls do not block manual recovery checks, and `release-hold` clears the manual cooldown. Both follow the same failure backoff and the exclusions below.
- Polls never run for `needs_relogin` or `disabled` accounts.

Inspecting compressed responses:
- Response headers are always readable.
- To inspect a compressed SSE stream or error body, the relay decodes a bounded side copy as a stream. Relayed bytes are never changed.

<a id="reset-credits"></a>

### C9.1 Reset credits (R26 and R28 Claude adapter accepted)

Reset credits are single-use provider entitlements, separate from paid-credit balances, scheduled quota resets and subscription renewals. The initial integration is Codex, for which an earlier usage capture identified `rate_limit_reset_credits`; that observation alone does not establish its current schema or a redemption API. R28 adds Claude cedar_ember from verified installed-client evidence; other providers remain unsupported until equivalent evidence exists.

- **Evidence before integration.** Confirm the current inventory schema, redemption request and response, account scope, affected quota windows, expiry semantics and selection guarantees from provider/client source or read-only evidence. Do not guess an endpoint, fabricate expiry dates, or redeem a real credit to discover the protocol. When the provider only exposes an aggregate redeem operation, enable it only if evidence establishes earliest-expiry selection. A mock proves local behavior, not provider support.
- **Inventory.** Show the selected account's usable count and earliest expiry, plus the observation time/stale state. Expired, already-used and otherwise ineligible grants do not count as usable. Explicit zero, unknown/not yet observed, unsupported and refresh failure are distinct; missing data is never zero. A cached count after a failed refresh is labelled stale. An expiry-free grant is distinct from an unknown expiry. Reset-credit observations must not overwrite paid-credit permission or balance.
- **Selection.** One user action uses one credit from that account. Codex chooses the eligible grant with the earliest known expiry; explicitly non-expiring grants sort after dated grants. Ties have a stable order. If eligibility or unknown expiry prevents proving the earliest valid choice, refuse consumption with an explanation and offer refresh. Never switch to another account's credit.
- **Account controls.** Pause and drain control conversation placement, not explicit reset-credit access. For a supported Codex or Claude account, active or paused state and either drain value permit explicit refresh, preview and confirmed consumption; do not require changing those settings. Disabled, needs-relogin, unknown account states and unsupported providers refuse these actions. Preserve pause/drain settings and revalidate the same account/state at confirmation.
- **Presentation (R27, implemented and native-accepted; D33 Claude surface cleanup, 2026-11-27).** One Codex entry obtains details inside the flow, updates the row immediately, and displays the reason when blocked. Unknown, count-only, stale and zero Codex inventories permit read-only entry. Only the latest verified grant can proceed to confirmation. Account refusal, an unavailable core or an ongoing operation still blocks entry. The core freshness/confirmation/fence rules below remain unchanged. Claude cards and menus omit reset-credit UI when no programme is observed/offered or when Anthropic rejects the OAuth surface (`ineligible_reason == "surface"`, or `eligible == false` / empty grants); R28 grant facts, menu entry and explicit choices appear only when the provider actually offers eligible grants, and a prominent reset action appears only at an actual quota limit. Use local readable dates, no internal IDs or consent-validity timestamp. Terminal results offer Close, with read-only Check again for uncertainty. While Checking, preserve the last visible inventory fact over a transient core unknown placeholder; the seed is display-only, superseded by new results and never a confirmation or send authority. The quiet fact and conditional action must fit the measured row and list viewport. Acceptance starts with the actual native tray count-only2→menu→checking→confirmation→one use→success→close→count1, and the same flow immediately after an explicit refresh; isolated fake upstream only.
- **Claude grants (R28).** Explicit read uses the existing Claude usage identity/headers with `cedar_ember=1&skip_spend=1`; ordinary polling is unchanged. Absent/null programme is unknown/not offered, never zero. Ineligible preserves the finite provider reason. Grants retain label/type/cleared windows/uses/expiry/usable_now and refusal reason. More than one usable grant requires the user's chosen ID; usable next_grant_id, else earliest expiry, is a recommendation only. Never substitute a grant. Current account eligibility, provider usable_now and known effects/validity are required. The single POST carries program/grant_id/fresh request_id, stored with Unknown before dispatch. Missing expiry follows verified native normalization; invalid dates or unknown effects confer no authority. Uncertainty settles read-only only on selected-grant count-drop or recorded clear-window proof; unchanged or absent facts never authorize resend, and request-id idempotency is not assumed. Definite replies show cleared windows/remaining uses or the plain refusal/auth/rate reason; 401/403 follow normal credential-health policy and 429 never replays. Success refreshes actual native quota facts. The existing flow adds a grant list (skip for one), explicit selected-grant confirmation, local KO/EN copy without internal IDs and usable-only at-limit CTA. R27.1 quiet-account rules are preserved. A definite Claude reset may retire only its exact pre-send native quota cause after an accepted process-local origin and complete fresh usage confirm the selected-and-acknowledged cleared window is usable. Apply release and the unchanged actual snapshot in one Store transaction; other exhausted windows still block. Invalidated/missing provenance, newer or unrelated holds, auth/payment restrictions and user choices remain protected. This adds no ordinary-poll or Codex release rule. Cached Claude facts visibly identify stale state, including cached zero. Since its programme is fetched only explicitly, cached zero permits the same read-only checking entry to discover newly offered grants; it never authorizes consumption, which still needs a fresh core preview and confirmation. Reset-only completeness is checked against the live known quota inventory; omitted or malformed known windows remain partial and are retained. Accepted reset recovery may retire only older inherited rejection on acknowledged, freshly healthy scopes to unknown; explicit incoming, newer, unrelated, ambiguous and paid evidence remains protected. Claude lists show each grant name once, with Cancel last and initial focus on the recommended usable grant (Cancel/Close when none is usable). Entering choices after Checking initializes that focus once; unchanged paints preserve user focus. A full-type grant is described as “모든 사용 한도 (5시간 · 주간 · 모델별)” / “All usage limits (5-hour, weekly, per-model)”; other grants enumerate their recorded scopes, keeping the unnamed model window generic. Confirmation shows account/plan, one effect sentence, remaining uses and local expiry without repeating the heading or list detail. Confirmation still defaults to Cancel. Ineligible copy shows the specific reason once; English uses “1 use left” and plural otherwise. The selected full-type display context is presentation-only and never authorizes sending or reconciliation.
- **Confirmation for every manual use.** Opening the action prepares a fresh, read-only preview. The confirmation identifies the account, one-credit cost, selected expiry, and affected windows only as established by evidence. The tray and dashboard entry points are labelled “리셋권 확인” / “Check reset credits”. The details action opens a separate Windows dialog. Only typing “동의합니다” (English UI: “I agree”) and explicitly activating “리셋권 1개 사용” / “Use one reset credit” authorizes tray consumption. Pasting, an incomplete or incorrect phrase, a new preview, or an expired confirmation must never authorize a request. Cancel, Escape, dismissal, Enter on the default cancel action, polling, quota exhaustion and routing never consume a credit. The one-credit action cannot grant standing consent. D38 is a separate opt-in for expiring grants.
- **Binding and races.** Bind the confirmation to the account, chosen grant (or proven aggregate selection), inventory revision and a bounded validity period. Revalidate at commit. If the selection or affected windows change, or the preview expires, require a new confirmation; do not silently substitute a credit. Serialize consumption per account and reject duplicate/in-flight submissions. The core enforces these preconditions and existing admin authentication; hiding or disabling a UI button is insufficient.
- **Uncertain outcomes.** Do not automatically retry a consumption request after a timeout, disconnect or ambiguous upstream result, including across takeover/restart. Mark the outcome unknown and reconcile read-only evidence before allowing a further consumption. Replayed confirmations cannot spend another credit. A definite failure must not be presented as success or locally decrement the count. On confirmed success refresh inventory and usage; do not invent zero utilization, clear unrelated health/user state, or move sessions merely because a credit was consumed.
- **Expiry automation ([D38](decisions.md#d38)).** Default off for every account. The authenticated `GET` and `POST /admin/v1/reset-credits/automation` manage the same local settings and recent events. Enable requires the current revision, matching account binding and explicit consent. The Windows dialog requires direct input of `동의합니다` or `I agree` and a separate click. Authority covers future grants only on that account. Changing the selection or revision clears the phrase. Stop all remains available even with a stale revision. Disabling the feature cannot reverse an already submitted request.
- **Time and identity.** A separate ten-second timer in the running core reads details for enabled accounts. It does not wake the computer. Warn at ten minutes to expiry with up to one minute of polling and network tolerance. Pin the selected dated grant, inventory, effect and account. Without that warning record, skip this expiry. At five minutes re-read the provider's authenticated inventory and usage. Keep a thirty-second expiry margin. Verify server time against the local clock. Reject stale, missing, ambiguous or changed evidence. Never substitute a different credit. A Claude choice must have exactly one supported eligible grant and known clear scopes. Automatic use requires active, non-draining accounts with usable credentials.
- **Single-grant consent.** The separate Codex `enable_once` action requires the same revision, account binding and typed consent as standing permission, plus the SHA-256 of the grant ID and its exact expiry. It applies only to that grant. Revalidate both at every check and never fall back to the next grant. Remove permission before sending or on a terminal skip. The request carries the specific `credit_id`. A single-grant instruction to use that credit regardless of remaining usage still requires valid fresh quota evidence and all time, identity and duplicate-use checks.
- **Benefit.** For standing permission, require at least 5% used on a supported affected window whose next scheduled reset is later than this grant's expiry. Codex considers 5h and 7d. Claude considers only the chosen grant's verified scopes. Neither paid balances nor credits projected by the dashboard establish a benefit.
- **Manual use while scheduled.** After a confirmed manual reset or an already-redeemed reply, including confirmation by a later read, retire the matching one-time permission or clear only the matching plan on a standing permission. Match the account binding and expiry plus the grant hash or full inventory fingerprint. A successful Claude use ends that plan even when the grant allows further uses. Before dispatch, reconcile interrupted Codex cleanup against the matching confirmed local record. A listing that still advertises a spent Codex credit cannot grant deadline priority. Keep the manual attempt timestamp and the independent one-hour guard. Reject a stale listing of an already confirmed Codex grant even after another attempt or restart. Carry the hashes of confirmed grants until expiry in the same account journal. Preserve the last confirmed ID from a legacy journal if its expiry is unknown. Refuse to send when the journal cannot safely retain the next entry. Failure to update the automation journal cannot change a successful manual result or authorize a retry.
- **Independent stop.** Serialize the final decision across accounts and core instances. Recheck the current permission under the same lock as Stop and persist the attempted use before sending. A second automatic attempt within one hour of a reset request, including a manual request, blocks automatic dispatch, clears all automatic permissions and leaves a warning. Two Codex grants with the same expiry allow at most the first. Unknown automatic outcomes and unsafe clocks also stop automatic use. No automatic retry. Require fresh opt-in after a safety stop and retain the cooldown. Keep the existing manual approval and reconciliation path independent of the automation settings file.
- **Verification boundary (user instruction, 2026-11-07).** All consumption tests, including real core/AdminClient/tray acceptance, use isolated accounts and a fake upstream that records requests. No real reset credit may be used during implementation, testing or this design handoff. A successful synthetic gate does not claim a real redemption was performed.

<a id="pace"></a>

### C9.2 Reference marks on remaining-quota bars

For a known window starting at S and resetting at R, the white mark at time t shows the fraction remaining under even use, `(R − t) / (R − S)`. For each applicable credit expiry E with `S ≤ t < E < R`, show `(E − t) / (E − S)` on the same scale. Use the original window start independently for each deadline. A marker does not establish that the grant can be used now.

Require fresh dated grant details for expiry marks. Omit unknown, expired, undated or stale evidence (age ≥ 300 seconds) and unrelated Claude windows. Hover reports the applicable expiry, time left, current usage and target usage (one minus the reference fraction). Neither mark changes the observed quota, forecast, assignment, effort or redemption state.

### C9.3 Training choice of a Claude account (D46)

The choice is the one behind Claude Code's `/privacy-settings`. Read and change it with `GET` and `PATCH {"grove_enabled":bool}` on `/api/oauth/account/settings`, using the account's own token and the `User-Agent` of quota-baton. Forward no other field of that response.

- **Reply.** `{applies, allowed, changed_at}`. `applies:false` means a plan without this choice (Team, Enterprise); the provider is not asked. `allowed:null` means nobody has chosen yet. A missing or malformed value is an error, never `false`.
- **Change.** Report success only when a fresh read after the change shows the requested value.
- **Errors.** 404 unknown account. 409 not a Claude account, or it needs a new sign-in. 422 the provider refused or kept the old value. 502 the change was sent and the value could not be read back. 503 the provider cannot be asked, or a change during drain; nothing was changed.
- **Limits.** Ask only when a person opens or changes the setting. Store no value and log neither it nor the reply. No answer to these requests changes account health, selection or usage state. Any surface that allows training asks for confirmation first.

## C10. OAuth parameters

These are the public CLI client registrations. They are the official CLIs' public values and are **verified by [V6]**. quota-baton's own calls send `User-Agent: quota-baton/<ver>`.

| | Claude | Codex (ChatGPT) |
|---|---|---|
| Authorize URL | `https://claude.ai/oauth/authorize` | `https://auth.openai.com/oauth/authorize` |
| Token URL | `https://platform.claude.com/v1/oauth/token` (JSON body) | `https://auth.openai.com/oauth/token` (form body) |
| client_id | `9d1c250a-e61b-44d9-88ed-5944d1962f5e` | `app_EMoamEEZ73f0CkXaXp7hrann` |
| Scope | `user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload` | `openid email profile offline_access` (refresh uses `openid profile email`) |
| Redirect | `http://localhost:54545/callback` | `http://localhost:1455/auth/callback` (fixed port) |
| Extra authorize parameters | `code=true` | `prompt=login`, `id_token_add_organizations=true`, `codex_cli_simplified_flow=true` |
| PKCE | S256, verifier of at least 32 random bytes, base64url | same |
| Identity | `GET https://api.anthropic.com/api/oauth/profile`, giving `account.uuid`, `account.email`, `organization.uuid` | id_token claims (signature not verified; identity only): `email`, and under `https://api.openai.com/auth` the claims `chatgpt_account_id`, `chatgpt_plan_type`, `chatgpt_user_id` |
| Refresh body | `{grant_type: refresh_token, refresh_token, client_id, scope}` | `client_id, grant_type=refresh_token, refresh_token, scope` |
| Identity key for re-login matching | `organization.uuid` + `account.uuid` | `chatgpt_account_id` + `chatgpt_user_id` |

The callback servers MUST bind only the loopback addresses `127.0.0.1` and `::1`. The OAuth `code` and the callback query string MUST be redacted from logs. Each browser/manual callback session has a random `state`, which MUST match on callback, and expires after 10 minutes. Codex device sessions instead use the returned provider device lifetime (§C10.1). The callback listener MUST close on completion, cancellation or expiry; the previous proxy left port 1455 open after a re-login (R8 I-50).

### C10.1 Explicit Codex login methods (R26.1)

The tray asks for Web browser or Device code on every Codex account-add/re-login entry. The chooser itself creates no provider session and opens no browser. Claude opens no browser on start: the tray offers explicit copy-URL and open-browser actions for the validated authorization URL of the current login only (see tray-v2 §18.3). No method is silently remembered or substituted. Both methods preserve the existing account identity/conflict checks and never set `replace_linked` without separate explicit replacement authority.

Web selection starts ordinary OAuth and opens its validated authorization URL once. Shell-launch failure is recoverable through the same displayed link/reopen/copy actions; it is not provider login failure. Device selection sends `no_browser:true` and uses the core's existing device authorization/polling; it opens no browser automatically. Only the returned `device.verification_url`, exact `user_code` and `expires_in` authorize the pending display/countdown. No guessed authorization URL, invented code or fixed ten-minute device lifetime is allowed. Untrusted/missing/malformed device facts fail safely. The bounded client decode retains a unique safe top-level login ID even if nested device facts are malformed; the owner cancels and reconciles that exact session, including Completed, before releasing admission. An unknown ID or transport result remains unresolved and cannot authorize a new start. Code/URL actions are limited to the trusted current login and never issue another session. A definite pre-session callback-port conflict remains explicitly recoverable through method choice; it is not a permanently latched ambiguous start.

In the Windows device flow, opening the sign-in page first attempts to copy the exact current code. Check the active login generation and lifetime before copying, again before browser launch and before applying the result. A clipboard failure alone does not block opening the page. Report copy and launch outcomes separately. Neither action extends the lifetime.

Completion means the core reports `completed` after account persistence, never merely a code issued or a pending response. Expiry disables the old code and requires an explicit new-code request. Rate-limit/unavailable/ambiguous starts never automatically retry, reissue or fall back to Web; offer explicit Web choice and Security/workspace-administrator guidance where applicable. Device-code start throttling is returned as HTTP429 with no automatic retry. The core's generic HTTP400 does not by itself identify a particular provider restriction.

Cancel, Escape, dismiss and method change invalidate the view generation. Pointer gestures also belong to the originating login generation/action, so a held press cannot become Copy/Open on a replacement login. Cancel/terminal reconciliation and callback release must finish before replacement creation; a late start is cancelled rather than republished. A completion racing cancellation is reported as completion and refreshes the account list, without duplicate creation or a false cancellation claim. For re-login, the returned `account_id` is kept separately from the selected origin: a different or absent completed identity must not be described as re-login of the selected account. Legitimate completion of another account is not rejected or granted replacement authority. Closing the tray requests cancellation and retains the exact admitted start/cancel/status cleanup asynchronously beyond the ordinary action-drain deadline; that deadline is never evidence of rollback. An unresolved no-ID close remains explicitly unresolved rather than claiming cancellation. Device code is cleared on terminal/dismiss; clipboard cleanup must not overwrite unrelated user clipboard data. Codes/callback queries/tokens are never persisted in logs or real-account screenshots.

## C11. Admin API

Base: `http://127.0.0.1:<admin_port>/admin/v1`. Every route requires `Authorization: Bearer <admin.token>` and passes the C2 Host and Origin checks. Requests and responses are JSON.

| Method and path | Purpose |
|---|---|
| `GET /health` | `{ok, version, pid, started_at}` |
| `GET /state` | `{accounts:[AccountView], inflight:{requests, bytes}, memory:{private_bytes}, bindings:{count}, data_port, version}` |
| `GET /events` | SSE stream of `account_changed`, `quota_updated`, `core_warning`, `login_progress`, `sessions_changed` and `activity`. The tray and dashboard share one subscription. Session changes are debounced to at most once per second; a lag marker requires resynchronization. |
| `GET /sessions?range=active\|hour\|today\|all` | Bounded account-grouped session metadata. IDs are the 12-hex ledger root hash; counts distinguish missing evidence from zero. Folder basenames and client/model metadata are memory-only. |
| `GET /sessions/{id}` | Session detail, bounded request summaries and placement timeline. Only this route may include `original_short_id`, the first 8 characters of the root ID, retained in memory only. Full raw IDs, content and paths are never returned. |
| `GET /activity?days=1..7&limit=1..2000&since_seq=...` | Bounded 7-day activity, with stable sequence numbers for updated aggregates. No labels, raw ID prefixes, paths or upstream error bodies. |
| `GET /usage-history?hours=1..48` | Observed account-window history and reset/credit spans. Unknown observations remain gaps; remaining usage is a dashboard projection. |
| `GET /consumption?range=24h\|7d\|30d` | Ready sums of requests, tokens and tool calls per slot, account and model, described below the table. Any other or missing range is 400. |
| `GET /routing` | Global defaults, registered projects, durable root policies and observed full routing handles; never raw root IDs, tokens or project paths. |
| `POST /routing` | Typed `kind: project` registration/update (`id?`, `name`, `settings`) or `kind: session` update (`id`, `settings?`, `project?`). Mutations require the running owner and are refused during drain. Settings contain `mode: strict\|recover\|rebalance` and `reset_wait_secs: 0..120`. |
| `POST /accounts/login` `{provider, no_browser?:bool, paste_redirect?:bool, replace_linked?:bool}` | Default browser OAuth returns `{login_id, auth_url}`. Codex `no_browser:true` starts device authorization and also returns `device:{verification_url,user_code,expires_in}`; Claude no-browser retains its manual-code flow. Existing Codex paste fallback additionally needs `paste_redirect:true` and is separate from tray method selection. Core owns polling/listeners and persistence. Tray never implicitly sets replacement authority. |
| `POST /accounts/import` `{source:"cpa", mode:"linked"\|"adopted", activate:[...]}` | Imports from CPA's auth directory (D5). Returns per-identity metadata, never tokens. `mode:"adopted"` is refused: adoption is per existing account via `/accounts/{id}/adopt`. |
| `POST /accounts/{id}/adopt` `{from:"cpa_file"\|"store"\|{"path":"..."}, expected_generation}` | Takes refresh ownership of a linked account (D17). Refused with 409 while CPA can still refresh it (process running and file loadable), on a generation mismatch, or when the file's identity does not match. Returns `{id, generation, from, token_expires_at}`; never tokens. |
| `POST /accounts/takeover` `{provider:"codex"\|"claude", path, phase:"inspect"\|"commit", inspect_digest?, replace?, keep_source?}` | Takes refresh ownership of an account from another app's home (D18). `inspect` returns `{email, plan, provider_account_id, source_path, source_last_refresh, source_mtime, owner_alive, owner_unknown?, existing_id?, inspect_digest}` and writes nothing. `commit` needs the `inspect_digest` of unchanged file bytes. Initial commit returns 409 if the file changed within 120 s or since inspection, ownership is unknown, or the identity exists without `replace`. A running owner blocks Codex and `keep_source`. Full Claude transfer allows open Claude sessions after warning that immediate rotation can invalidate their login. It is refused with 422 for API-key auth. On success it stores `source.kind="takeover"`, renames the source file to `<name>.taken-over-by-quota-baton-<YYYYMMDD>` unless `keep_source`, immediately refreshes under the account gate, and returns `{id, renamed_to?, refresh:{ok, token_expires_at}}`. A definitive Claude expiry or invalid grant permits one more attempt only with a different refresh token newly written at the original path for the same identity. Bind that fresh file to its inspected proof, generation and separate backup. Replays never repeat a completed rotation. It never returns tokens. |
| `POST /accounts/{id}/refresh` `{force?:bool}` | Manual single-flight refresh, with the same gate and write-ahead as refresh-ahead. Refused for linked accounts ("CPA가 갱신하는 계정입니다"), for `drain` or `needs_relogin`, and while `refresh_uncertain=true` unless `force` is given or the current access token can no longer serve. Returns `{outcome, token_expires_at, last_refresh_at}`. |
| `GET /accounts/login/{login_id}` | `{status: pending\|completed\|failed\|expired, account_id?, error?}` |
| `POST /accounts/login/{login_id}/cancel` | Cancels the login |
| `POST /accounts/{id}/{pause\|resume\|disable\|enable}` | Changes `user_state` |
| `PATCH /accounts/{id}` `{label?, drain?, allow_credits?}` | Edits account settings |
| `DELETE /accounts/{id}` | Removes the account file under the store transaction and drops the account's runtime caches (quota snapshot and poll clock, catalog entry, reset-credit cache). `204` on success. `404` for an unknown or malformed id. `409` during drain, with stopped writes, or while a login migration or a fenced takeover owns the id (adopt and login saves run under the same transaction, so they finish first). Emits `account_changed` with `{id, removed:true}`; the tray and dashboard refetch state and the row disappears. Bindings are not rewritten: the next selection treats the account as absent and requests already running finish. Token rotation, a 401 refresh, metadata, health, quota and reset-credit writes arriving later fail on the missing file and never recreate it. This does not revoke the account upstream. A later login of the same identity creates a fresh account (default label, state and health). |
| `POST /accounts/{id}/refresh-usage` | Polls usage now, subject to the minimum interval |
| `GET /accounts/{id}/reset-credits` | Cached reset-credit facts only: unknown, unsupported, fresh or stale; a provider-reported count alone does not prove usable inventory or earliest expiry (C9.1). |
| `POST /accounts/{id}/reset-credits/refresh` | Read-only provider detail lookup and reconciliation of a prior uncertain attempt. Never redeems or retries a redemption. |
| `POST /accounts/{id}/reset-credits/preview` optional `{grant_id}` | Fresh read-only account/inventory/window-set validation. Returns the exact grant, account identity and one-use preview token with a 60-second deadline; no consumption. |
| `POST /accounts/{id}/reset-credits/commit` `{preview_token, confirm:true}` | Revalidates the preview and dispatches one explicit grant-ID redemption under a durable unknown fence. Stale, expired, replayed, concurrent or draining requests refuse; uncertain dispatches are never automatically retried. Success refreshes actual inventory and usage independently of the ordinary poll cooldown. |
| `GET /accounts/{id}/training` | Asks the provider now whether it may train on this Claude account's conversations (C9.3). |
| `POST /accounts/{id}/training` `{allowed:bool}` | Changes that choice, reads it back and returns what was read (C9.3). |
| `POST /lifecycle/drain` | Takeover handover, in this order:<br>1. stop refresh-ahead and 401-triggered refresh (a 401 during drain is relayed without refresh or health change)<br>2. stop writing account and state files<br>3. flush bindings<br>4. close the data listener<br>5. **release the credential lease**<br>6. return `{bindings:[...], lease_released:true}`<br>In-flight streams continue until done or `drain_timeout_secs`. |
| `POST /lifecycle/shutdown` `{drain_timeout_secs}` | Graceful exit; flushes bindings |
| `POST /debug/pin` `{session_key?, account_id}` / `DELETE /debug/pin` | **Phase 0 only.** Forces selection for that session key, or for all sessions if the key is omitted, to the given account, overriding C7. Logged at warn level and shown in the tray. Cleared on restart. |

When Codex shares a session ID with its workers, the presence of `x-openai-subagent` or `x-codex-parent-thread-id` excludes that request or WebSocket from dashboard model updates, including handshake and reconnect headers. These display hints confer no authority. Session identity, routing, forwarding, request counters and cost measurements are unchanged. Unmarked requests still update the displayed model when valid evidence arrives. If a Codex HTTP response omits the model header, use the bounded request model when available. Apply the same dashboard identifier validation to both sources.

Enabling paid credits can release an active quota hold. Record the setting change once. Ending paid use reports only credit usage. For a released window, report a reset on a newer observation of the same account and window showing zero usage, or after the old deadline with a future deadline and usage below 100%. A hold already expired at the settings change keeps its ordinary reset event.

A successor may negotiate a memory-only managed-launch handover by sending exactly one `x-qb-launch-handover: 1` header to the authenticated loopback drain endpoint. The reply then optionally includes `managed` with the full native binding snapshot and existing launch digest grants. Old peers retain the two-field reply. The whole reply is limited to 16 MiB before parsing, is never logged or persisted, and its transient owned buffers and typed grant fields are zeroized. Grants preserve their Box scope and remaining lifetime; no pin, pending receipt, or account authority is invented. The successor validates and prepares all grants before importing bindings, then commits the registry before serving. Managed restore refusal falls back to legacy real C8 bindings without any partial launch registry; genuinely missing/expired authority retains the existing relaunch path. Malformed outer replies, a false lease receipt, or an oversized reply still refuse startup. Continuity requires both incumbent and successor to support managed-grant export: an old-to-patched upgrade retains the existing relaunch path because the old process cannot supply its registry.

The Windows managed Codex launcher sends an authenticated local `POST` to
`/qb/keepalive` relative to its issued v1 base every four hours while it owns
the client tree. A live grant attached to its managed binding renews both
idle clocks and returns 204. Session headers cannot replace the grant. Invalid,
expired, detached or wrong-scope grants return 401. Drain or contention returns
503. This endpoint never forwards upstream or selects an account. The launcher
stops on 401 or child exit and retries transient failures at the next interval.
The 24-hour idle limit still applies across long outages and suspended hosts.

`GET /consumption` (added 2026-12-23) returns exactly `{from, to, step, metrics, rows, incomplete}`. Times are RFC 3339 in the core's local zone.

- **Slots.** `24h` has 24 hour slots (`step:"hour"`) ending with the current hour; `7d` and `30d` have local-day slots (`step:"day"`) ending with today. `from` is the start of the first slot and `to` the end of the last. A request belongs to the slot it started in. Slots without a request have no row. A day with a clock change is one slot of 23 or 25 hours.
- **Rows.** `{at, account, model, requests, cached, fresh, written, output, tools, unmeasured, unrecorded?}`, one per slot, account and model. `at` is the slot's start. `account` may no longer exist. `model` is null when the ledger has none; past 512 rows in one slot, further models are summed into it.
- **Requests.** One ledger request row is one request, whatever its retries, failovers or outcome, as in the session dashboard. Catalog reads, WebSocket handshakes, connection diagnostics and requests that never reached a managed account do not count. Requests without a session are included.
- **Tokens.** `cached` was read from cache, `written` was written to it and `fresh` is all other input; they never overlap (Codex `input_tokens` includes cached tokens, Claude's does not). `unmeasured` counts the requests without token usage; they are in `requests` only.
- **Not recorded.** `output` and `tools` are null when no request of the row recorded them, never zero. When only some did, the sum covers those and `unrecorded: {output, tools}` gives the number of measured requests without an output count and of requests without a tool count. It is absent when neither sum is partial. `metrics` lists the measures the core records: `tokens`, `requests`, `tools`.
- **Incomplete.** `incomplete:true` means that requests in the range may be missing: the retained ledger is still being read after a start, a file or line could not be read, retention removed earlier files, or a row could not be written.
- **Source.** The sums come from the ledger files (C12), read once in the background at start and then only as they grow. A request to this route never reads the ledger and never waits for that first reading. Memory holds 24 hour slots and 30 day slots.

`AccountView` fields:
- `id`, `provider`, `label`, `email`, `plan`
- `user_state`, `health` (including `reason`, `until` and `scope`)
- `windows[]`, `credits` (balance retains its decimal value), `credits_in_use` (Codex: paid credits allowed and current successful serving evidence indicates credits under C5; capability alone is insufficient)
- `pacing {backoff_until, step, release_interval_ms, waiting}` (C6.3)
- `last_used_at`, `bound_sessions`
- `active_sessions`, `spread_threshold` (C7.1)
- `pool_eligible` identifies membership in the C6.4 `pools.eligible` count; it is not a new-session placement promise. `quota_cooling` carries the persisted limiting-window evidence (C5), and `observed_at` is the usage snapshot's observation time, not the last admin read time.
- `/state` also carries `pools: {<provider>: {eligible, cooling: {<reason>: n}, unavailable}}` (C6.4)
- `token_expires_at`
- `quota_credit_releasable` (boolean, missing means false; C5 observation-only hold provenance)

Tokens are never included.

## C12. Persistence formats

### `config.toml`

All keys are optional. The defaults are shown. Numeric values outside their documented bounds emit a `core_warning` and are clamped to the existing bounds; they do not refuse startup. Unknown keys are ignored with a warning in every table, including `[routing]` and `[routing.churn]` (D20 §4).

Routing bounds: `request_timeout_secs` and `rate_hold_secs` are 1–600; `ws_upgrade_hold_secs` is 1–14; `reset_hold_secs` is 0–120; `weak_evidence_new_sessions` is 1–1000. Percentages are 0–100; non-finite values clamp to an endpoint, with NaN falling back to that field's default. The near-reset weekly percentage cannot be lower than the ordinary weekly percentage. Polling, retry, binding, spreading and activity intervals/counts have a minimum of 1; `near_reset_secs` may be 0. Under `[routing.churn]`, dwell/revisit are 0–86400 seconds, the window is 1–86400 seconds, group moves are 1–16, pool moves 1–32 and retained move bytes 1–67108864. `quota.poll_min_interval_secs` is 1–3600. WebSocket idle time and message size must be positive; idle time is clamped below the rebalance idle interval. The original configuration file is never rewritten by these corrections. Invalid types and unsafe upstream endpoints still refuse startup; global `strict` remains invalid (D20 §3).

An account's optional `spread_threshold` has the same minimum of 1 as the global threshold. Unspecified account thresholds continue to inherit the global value. Routing and WebSocket timer intervals without a tighter bound above are capped at 4294967295 seconds (over 136 years) so Windows and Chrono deadline arithmetic remains representable.

Port numbers are 0–65535 (0 retains the existing ephemeral-port behavior). Server drain time is 0–4294967295 seconds. Guard MiB fields retain their unsigned minimum of 0, and the tray burst count is 0–4294967295. These schema bounds are normalized before unsigned deserialization too. Unknown-key warnings retain the text `Unknown configuration key` and additionally carry the stable `unknown_config_key` code.

```toml
[server]
data_port = 10200            # 10100 after cutover
admin_port = 10201

[routing]
mode = "rebalance"                # recover also allowed; strict is per project/root only
request_timeout_secs = 300
forecast_shadow = false
placement_allowance_pct = 2.0     # D20 charge per new or moved group
weak_evidence_new_sessions = 1
placement_poll_after_secs = 120
placement_poll_min_interval_secs = 300
gate_5h_pct = 90
gate_weekly_pct = 90
gate_weekly_near_reset_pct = 98     # applies within near_reset_secs of the weekly reset
near_reset_secs = 18000
inflight_allowance_pct = 1          # per in-flight request, added to projected usage; tuned from the ledger
reset_hold_secs = 60
rate_hold_secs = 60                 # C6.3 total hold per request for request-rate 429s
rate_hold_max_retries = 3           # C6.3 in-place retries per request
ws_upgrade_hold_secs = 10           # any hold on a WebSocket upgrade; Codex connect timeout is 15 s
spread_threshold = 5                # C7.1: active session groups per account before placement spills to the next; a heuristic, never a refusal
active_window_secs = 300            # C7.1: a group counts as active for this long after its last response
overload_window_secs = 600          # C7.1: overload trigger window, mark budget (2 per account) and mark expiry
rebalance_idle_secs = 3600          # cold point; >= the longest prompt-cache TTL in use
session_binding_max_secs = 604800

[routing.churn]
dwell_secs = 1800
revisit_secs = 3600
window_secs = 600
max_group_moves = 3
max_pool_moves = 4
max_move_bytes = 8388608

[guard]
retain_max_per_request_mib = 64   # larger bodies are forwarded without retention (no failover)
inflight_budget_mib = 384         # shared: retained HTTP bodies + in-flight WS messages
memory_hard_limit_mib = 1024

[tray]
theme = "light"                  # "light", "dark", "system"; tray-v2.md §1
burst_new_sessions = 30           # per client per 10 minutes; toast on excess (R8 I-40)
limit_layout = "stacked"          # "stacked" (default since 2026-12-22) or "side"; rows narrower than the side-by-side threshold stay stacked
limit_text = "inline"             # "inline" (default since 2026-12-22): label, remaining, gauge and reset on one line; "above": text above each gauge
private_names = false             # true: the tray, app window, alerts and account lists show hidden account names (C12.2)

[dashboard]
resolve_claude_project = true     # filename-only Claude project lookup; false disables it

[websocket]
idle_close_secs = 1800            # MUST be < routing.rebalance_idle_secs
max_message_size_mib = 192        # both legs; max_frame_size is set to the same value (Codex sends single-frame messages)
upstream_deflate = false          # D12: decided by the M3 A/B measurement; the loopback leg never negotiates deflate

[quota]
poll_min_interval_secs = 300

[accounts.<id>]              # per-account settings (also set from the tray)
drain = false
allow_credits = false
spread_threshold = 5         # optional per-account override (C7.1)
```

### `accounts/<id>.json`

`source` is `{"kind": "oauth"}`, `{"kind": "takeover", "from": "<source path>", "at": "<rfc3339>"}` (owned, refreshes like `oauth`; D18), or `{"kind": "cpa", "mode": "linked" | "adopted", "dir": "<CPA auth dir>", "match": {"account_uuid" | "account_id": "...", "email": "..."}}`. A linked account MUST NOT call any token endpoint. Its token comes only from re-reading the matched CPA file (architecture §6).

`source.mode`: `linked` never calls a token endpoint. `adopted` is owned: it uses refresh-ahead, 401 refresh and manual refresh. `dir` and `match` are kept on an adopted account so that `restore-cpa` can re-link it. `id` is stable across mode changes.

DPAPI is called with the application entropy, the ASCII bytes `quota-baton/v1/account-secret`, and with `CRYPTPROTECT_UI_FORBIDDEN`.

```json
{ "schema": 1, "id": "cx-1a2b3c", "provider": "codex",
  "label": "...", "email": "...", "plan": "plus",
  "source": { "kind": "cpa", "mode": "linked", "dir": "...", "match": { "account_id": "...", "email": "..." } },
  "identity": { "...provider ids per C10..." },
  "user_state": "active",
  "health": { "kind": "ready" },
  "quota_credit_releasable": false,
  "generation": 7,
  "token_meta": { "expires_at": "...", "last_refresh_at": "...", "refresh_uncertain": false },
  "secret_dpapi_b64": "..." }
```

`quota_credit_releasable` defaults to false when missing (C5).

The DPAPI blob decrypts to `{access_token, refresh_token, id_token?}`. Files are written atomically and generation-guarded (architecture §6), and only by the holder of the credential lease.

`refresh_uncertain` lifecycle:
- It is set to `true` and persisted **before** a refresh request is sent.
- It is cleared in the same write that persists the new tokens.
- If it is found `true` at startup, the previous refresh outcome is unknown. Retry at the next refresh-ahead point (architecture §6).
- `restore-cpa` is refused for an account whose flag is `true`, and the flag is never written into a CPA file.

### `journal/retire-cpa.json`

`{ "schema": 1, "started_at", "tasks": [{"name", "was_enabled", "owned_by": "retire"|"wiring"}], "process": {"pid", "path", "start_time", "stopped"}, "accounts": [{"id", "from": "cpa_file"|"store"|"backup", "cpa_file"?, "before_generation", "after_generation"?, "verified_refresh"?, "status": "pending"|"adopted"|"skipped", "reason"?}], "guard": {"kind": "files", "renames": [["<from>","<to>"]], "done"}, "completed_at"? }`

Each step is journaled before it runs and marked after it completes. `retire-cpa --apply` resumes, and `restore-cpa --apply` reverses from any step. `unwire --apply` is refused while this file exists.

### `state/bindings.json`

`{ "schema": 1, "bindings": [{ "key": "<session key>", "account": "<id>", "last_used": "...", "first_seen_at": "...", "client_kind": "codex_cli" }] }`

It is written behind, at most 60 s late, and flushed on drain and exit. It holds no conversation content.

`first_seen_at`, `bound_since` and `client_kind` are optional for backward compatibility. Dashboard labels, paths, model evidence, request counters and displayed raw-ID prefixes do not enter this file.

### Dashboard history and window geometry

`state/activity.jsonl` holds bounded, compacted 7-day typed activity. `state/usage-history.json` holds bounded 48-hour account-window observations, reset markers and credit spans. An unchanged numeric sample is retained once at least four minutes have passed since the previous retained point. No sample is created by elapsed time alone. When usage falls to zero and returns to the exact previous positive reading within five minutes without a recorded reset, history reports the disputed zero as unknown. If usage returns to zero within twelve minutes of the first zero with intervening readings at or above the old value, that intervening run is also unknown. Reset boundaries stop this comparison. This affects the history response only. The raw observations, current quota, holds and routing remain independent of that classification.

Both history files use atomic replacement and write-behind no more than 60 s late. Retention bounds account counts, points and physical allocations as well as time. Restart cannot reconstruct volatile counters; views mark that evidence unknown.

The same writer saves recent display samples separately in `state/usage-forecast-v1.json`. It atomically replaces this optional file at most once per minute during normal operation and flushes pending changes before shutdown or handover. A crash can lose the latest batch. Only recognized accounts and usable samples from the current 30-minute interval (including an interpolation predecessor) can resume a speed estimate. A missing, oversized, stale or corrupt cache never blocks requests. Restored values cannot establish paid serving, account eligibility or a quota reset.

The activity archive also retains a typed sequence checkpoint when all events have expired. New activity after restart must have a sequence greater than every previously issued cursor; the checkpoint is not an activity event and is not returned in queries.

The tray writes `state/ui.json` atomically with schema and geometry only: position, size, DPI and maximized state. It never writes search text, selected session, filters, labels, charts or detail payloads. Dashboard data routes require the same authentication and Host/Origin checks as all other admin routes.

### Ledger line

**Files and retention.** `ledger/<UTC date>.jsonl`, one per UTC day. Files are kept for 31 UTC days, today and the 30 before it, or 500 MB in total, whichever comes first (amended 2026-12-23; 30 days before). A local day east of UTC begins in the file of the UTC day before it, so the extra day keeps the oldest local day of `range=30d` (C11) whole in every time zone.

```json
{"ts":"...","req":"...","family":"codex","route":"POST /v1/responses","transport":"http",
 "account":"cx-1a2b3c","session":"<sha256/12>","model":null,
 "originator":"codex_cli_rs","ua":"codex_cli_rs/0.162.1",
 "status":200,"upstream_status":200,"ttfb_ms":412,"dur_ms":38120,
 "bytes_in":812345,"bytes_out":91234,"attempts":1,"outcome":"ok","upstream_error_code":null,
 "stream_observer":"completed"}
```

`stream_observer` (added 2026-12-17) appears on HTTP rows whose response body passed through the relay's response observer. It names only where observation of usage and the terminal event stopped or succeeded, never bytes, header values or content. Values: `completed` (a terminal event was parsed), `no_terminal` (decoding worked but no terminal event arrived before the row closed), `not_sse` (the content type is not SSE, or an untyped body's first line is not an SSE field), `sniff_pending` (an untyped identity body's first line had not arrived), `untyped_encoded` (content type missing or `application/octet-stream` with a non-identity encoding), `encoding_unsupported` (SSE with an unsupported or multi-step encoding), `decode_error`, `zstd_window` (a zstd frame window above the observer's 8 MiB limit), `event_oversized` (an event exceeded the 64 KiB observation limit and no smaller terminal event was parsed). The value at the moment the row closes is recorded, so a `client_drop` row shows where observation stood when the client left. The observer treats a body with a missing or `application/octet-stream` content type and identity encoding as SSE when its first non-empty line is an SSE field (`event:`, `data:`, `:`, `id:`, `retry:`), and ignores `identity` content-coding tokens, so a repeated `identity` is identity. One UTF-8 BOM at the very start of the stream is ignored. The pre-commit hold (architecture §5 step 7) uses the same rule (`relay/sse_shape.rs`), so such a response whose first event is an error fails over before commit like a typed SSE response. The first-line check holds at most 1 KiB plus the chunk that crosses it, and decides at once when the bytes cannot start an SSE field. Observation never changes the relayed bytes (C4). Readers must tolerate the field being absent (older rows, WebSocket rows) and unknown future values.

`cache_usage` holds only numbers from the response usage: `input_tokens`, `cached_tokens`, `cache_creation_input_tokens` and `output_tokens`, each replaced by a later event of the same turn that carries it and never added to it. Claude rows may also carry `cache_creation_5m_input_tokens` and `cache_creation_1h_input_tokens`, taken from `usage.cache_creation.ephemeral_5m_input_tokens` and `ephemeral_1h_input_tokens`. The two are set only as a pair from one usage event in which both are present and add up to that event's `cache_creation_input_tokens`; a later valid pair replaces both, and parts from different events are never combined. When the row is written, a pair that does not add up to the final `cache_creation_input_tokens`, or a row without that total, drops both fields. They are never zero-filled. All of these fields may be absent; older rows read as empty.

`output_tokens` (added 2026-12-23) is the provider's own output count, reasoning included. It is written only when the end of the reply was observed: on HTTP a parsed terminal event (`stream_observer` is `completed`) or a whole JSON body, on WebSocket the turn's `response.completed`, `response.done` or `response.failed`. The provisional count in Claude's `message_start` is never recorded. A reply cut short leaves the field absent, never zero.

`tool_calls` (added 2026-12-23) is the number of tool calls in the reply, a number only. No tool name, argument, ID, item type or content reaches the ledger or a log. Zero means that the whole reply was observed and had none. What counts:

- **Claude**, from each `content_block_start` (or the `content` of a whole JSON message): `tool_use`, `server_tool_use`, `mcp_tool_use`. Known and not counted: `text`, `thinking`, `redacted_thinking`, `web_search_tool_result`, `web_fetch_tool_result`, `code_execution_tool_result`, `bash_code_execution_tool_result`, `text_editor_code_execution_tool_result`, `tool_search_tool_result`, `advisor_tool_result`, `mcp_tool_result`, `mcp_tool_listing`, `container_upload`, `compaction`, `fallback`.
- **Codex**, from each `response.output_item.done` (or the `output` of a whole JSON response): `function_call`, `custom_tool_call`, `local_shell_call`, `shell_call`, `apply_patch_call`, `tool_search_call`, `web_search_call`, `file_search_call`, `computer_call`, `code_interpreter_call`, `image_generation_call`, `mcp_call`, `clock_call`, `video_read_call`, `video_metadata_call`, `program`. Known and not counted: `message`, `agent_message`, `reasoning`, `reasoning_deadline`, `current_time_reminder`, `compaction`, `compaction_summary`, `context_compaction`, `configuration_update`, `additional_tools`, `mcp_list_tools`, `mcp_approval_request`, `mcp_approval_response`, and the results of the calls above (`*_call_output`, `tool_search_output`, `program_output`).

The field is absent when the count could not be observed completely: the reply failed, was incomplete or was cut short, its start event was not seen, an event was unparsed or above the observation limit (64 KiB per HTTP event, 1 MiB per WebSocket message), an item type is not listed above, or an item without a response ID arrived while several turns were open on one socket. Replies of another kind (compaction, token counting, model lists, images) have no count. Both fields are observations only: the relayed bytes, their timing and the commit rules do not depend on them. Older rows have neither field, and older cores ignore them.

Codex request rows carry `conv` and `conv_source`. `conv` is SHA-256 over `qb-conv-v1` followed by one NUL byte, then the group key (UTF-8), the `thread-id` value and the `x-openai-subagent` value, each written as its decimal byte length, `:` and the bytes. An absent subagent header is the single byte `-`, so an empty header (`0:`) and an absent one differ. Header values are taken as received, without case or whitespace normalization. The first six bytes are written as 12 lowercase hex characters, like `session`. `conv_source` is `thread` when `conv` was computed, and `none` when there is no `thread-id`, either header appears more than once, or the request has no group key; then `conv` is absent. Claude rows have neither field, because their `session` already identifies one conversation (C8). Both fields may be absent in older rows.

### Plan observations and provider date facts

Claude permission denials trigger a fresh, identity/token-fenced profile read. A confirmed Free organization without paid evidence produces durable `plan_without_claude_code`, not a six-hour retry. Recognized paid evidence can clear that entitlement hold; independent authentication, payment and user-state restrictions remain. Credential-only observations cannot erase confirmed Free evidence. Plan changes publish a bounded, typed event after persistence.

Codex usage `plan_type` and refreshed ID-token `chatgpt_plan_type` are descriptive plan observations. The newest fenced observation wins; reusing an unchanged older ID token cannot overwrite a newer usage observation. Codex Free is not automatically ineligible. Preserve explicit `pro`, `prolite` and `promax` categories, with the official names `Pro (More)`, `Pro` and `Pro (Max)`. These names do not establish a numeric multiplier. A busy account's newer quota headers or ordinary metadata edits may prevent quota replacement without preventing a valid newer plan/date update. That descriptive-only path cannot publish binding windows, complete a probe or mint a resume receipt.

A destructive Codex inventory replacement currently requires a known plan, boolean `rate_limit.limit_reached`, and explicit `primary_window` and `secondary_window` keys. Each slot must be null or contain numeric usage, a positive duration and a valid reset. An omitted field or malformed window is partial evidence. A newer complete inventory removes absent windows on a plan change, or after two consecutive complete omissions; partial reports interrupt that omission run. Preserve the native causing-window evidence across a failed metadata write. Only the quota hold attributed to a removed window may clear with `window_gone_after_plan_change`; stronger holds and independent rejections survive. Descriptive metadata is held equal on both sides of the unchanged exact quota-proof classifier.

Subscription dates are optional provider facts, never billing anchors or eligibility evidence. Claude displays only `organization.subscription_created_at`, without a monthly estimate, advance renewal note or manual setting. Codex stores the literal active-start, active-until and last-checked claims from a matching ID token; local refresh time must not replace provider last-checked. Display the end date, last-checked age when older than seven days, and an informational note only during the three days before the end. After an endpoint passes, obtain one successfully committed plan observation per exact endpoint using the existing poll/backoff path. A pre-end request held across the boundary does not discharge that check. The durable acknowledgement is not an admin/snapshot presentation field; old records without date facts remain valid.

<a id="moves"></a>

### C12.1 Codex conversation moves between Windows homes

- A move transfers responsibility for the current conversation and goal. Use same-volume staging, verify file identity and contents, preserve a last name throughout, and journal changes for recovery. Returning transfers the current state. Sharing leaves hardlinks in both homes with independent databases.
- A conversation that depends on ancestor history or has dependent descendants cannot move alone. Interactive resume offers only sharing for that dependency when safe. Preview and apply must agree on the required files. A refusal on unrelated safety grounds never authorizes sharing.
- Reopening a conversation already in the qb home reads only that conversation and its history and fork ancestors, located through the state database and file names. Those files keep every path, chain, conflict, link and writer check. If the database cannot place one of them, the whole home is read instead of skipping a check.
- Interactive resume may wait for a closed source to reach 120 seconds of inactivity before taking the store lock. A live writer or intervening change invalidates the attempt. Manual import retains its recent-write refusal.
- Independent staged moves may prepare concurrently. On store-lock contention, wait cancellably and retry acquisition. No FIFO order is guaranteed. Serialize mutations and revalidate the approved plan under lock, including source files, database state and relevant mappings. Never silently refresh consent onto a changed plan. Preserve live-session, conflicting-journal and recovery checks. This waiting rule does not extend to every share or recovery operation.

### C12.2 Hidden account names

`[tray] private_names = true` hides account names in the tray, the app window, alerts, `accounts list` and `status`. The admin state then carries `private_name` for each account that has an address or a label; it is absent while the mode is off. The admin API itself stays complete, because it serves the owner's token only.

- **One label per name, for good.** The running core gives a name its label the first time it is listed with the mode on, and never chooses again: not when accounts are added, removed or added again, and not when the mode is switched. Choosing again for each set of accounts cannot be safe. For any such rule that keeps accounts apart, a picture with two look-alike accounts exists for every character of a name, so enough pictures spell it.
- **Hard gate.** A label shows at most a third of the part before `@`, and never more than four characters, whatever the other accounts are. Every hidden run is `***`, whatever its length.
- **Choice.** The first character (the first two of names with nine or more) always shows. If another present name fits, the fewest further characters are added with which none fits; equally good choices are drawn at random. If none is enough, only the default part shows and the account ID tells the accounts apart.
- **Storage.** `private-names.json` keeps a random salt and maps the salted hash of a name to its label, also for removed accounts. If the file cannot be read or written, names show as `***`; the file is not replaced, since a new one would give out new labels.
- **Not covered:** the address in sign-in, import and takeover screens, conversation titles, folder names, logs, and account IDs.

## C13. Acceptance

See [architecture §16.3](architecture.md#163-acceptance-criteria) (A1–A5). Every row of C5 and C6 MUST have a `qb-testkit` test before M4a/M4b are accepted.
