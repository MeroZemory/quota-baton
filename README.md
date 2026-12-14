# quota-baton

> [!WARNING]
> **Claude account suspension risk.** quota-baton stores and refreshes Claude OAuth tokens locally. Its proxy forwards the CLI’s request body with the selected account’s token and can switch accounts between requests. This conflicts with [Anthropic’s rules on storing and relaying Claude.ai credentials](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use). Under its [Consumer Terms](https://www.anthropic.com/legal/consumer-terms), Anthropic may suspend or terminate access without notice if it believes a material breach occurred.
>
> `claude-qb` launches your installed Claude Code CLI to preserve its interactive terminal. The [Agent SDK](https://code.claude.com/docs/en/agent-sdk/overview) embeds an agent in an application and provides no supported way to switch subscriptions inside an existing CLI session. To avoid this relay, sign in directly through Claude Code with no gateway configured.

**Run Claude Code and Codex CLI across your own subscription accounts.** A local proxy chooses an eligible account for each session and tries to keep it there across turns so the client can reuse its prompt cache.

On Windows, the tray shows how much quota remains and the dashboard shows which sessions are using it. Linux runs the headless core and CLI.

[Install on Windows](#quick-start-windows) · [Linux setup](docs/linux.md) · [Read the quota bars](#read-the-quota-bars) · [Paid credits](#paid-credits-in-codex) · [Reset credits](#reset-credits) · [한국어 사용법](docs/user-guide.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-overview-dark.png">
  <img alt="quota-baton dashboard overview showing active Claude and Codex sessions grouped by account, live quota bars, exhaustion forecasts and recent routing events" src="docs/assets/ui-overview-light.png">
</picture>

*Overview in the Windows dashboard. All interface screenshots use sample accounts and sessions.*

For the English interface shown here, set `language = "en"` under `[ui]` in `%LOCALAPPDATA%\quota-baton\config.toml`. The default is Korean.

In one week of local use (Oct 16–22, 2026), quota-baton relayed **116,611 requests** across **720 sessions** and **12 accounts**. There were **45 account moves**, and **96.5% of Codex input** came from cache.

## Dashboard and tray

Double-click the Windows tray icon to open **Overview**. Group sessions by account or search for a project. If a session hits its 5-hour limit, a short wait can preserve its prompt cache.

- **Urgent** favors switching accounts at a 5-hour limit. You can also turn it on during a wait.
- The **Move** button turns on urgency for a session already waiting for a reset. A short cache wait and routing rules still apply. On Claude rows, the *Move* note explains that Claude cannot resume automatically.

### Read the quota bars

Open the tray to check the **5-hour** and **weekly** limits separately. The filled part of each bar shows how much is **left**.

- **White line** — how much would remain if you used the allowance evenly until its scheduled reset. A bar extending past the line means you have more left than that pace would predict.
- **Pink line** — the same calculation for a reset credit that expires sooner. Hover over the line to see the deadline, time left and actual versus target usage. The marker is a planning aid. It does not schedule or spend a credit.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-flyout-dark.png">
  <img alt="Tray with separate 5-hour and weekly bars. The team account has a reset credit expiring before both limits reset." src="docs/assets/ui-flyout-light.png" width="380">
</picture>

For a longer view, open **Usage**. The top charts compare the remaining quota for each provider with an even pace. Two accounts with 50% left each add up to one **account-equivalent**, even if their plans differ. Each account timeline shows the previous 19 hours and the next 5 hours, including upcoming resets and forecasts.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-usage-dark.png">
  <img alt="Usage charts for Claude and Codex above four account timelines with reset times and projected remaining quota" src="docs/assets/ui-usage-light.png">
</picture>

### Trace an account switch

Open **Activity** to see which account hit a limit and where a session went. In this example, `test-harness` moved from `dana` to `team`. The summary shows estimated extra tokens reread after moves over the last hour and 24 hours. Unmeasured moves are counted separately.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-events-dark.png">
  <img alt="Activity shows the 5-hour limit, the resulting account switch and separate entries for paid credit use and quota resets" src="docs/assets/ui-events-light.png">
</picture>

### Paid credits in Codex

**Why did routing stop with 1% left?** With **Allow paid credits** off (the default), quota-baton stops sending new requests to a Codex account when it detects available credits and sees at least 99% of the five-hour or weekly allowance used. Enabling this option lets requests continue against the account’s credit balance.

**This safeguard cannot guarantee zero credit use.** Concurrent requests can exhaust the remaining allowance before the next usage update. [Codex CLI 0.177.4](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/codex-api/src/common.rs#L408-L502) has no request option to restrict spending to the subscription.

Turning off [OpenAI automatic reload](https://help.openai.com/en/articles/12642688-using-credits-for-flexible-usage-in-chatgpt-personal-plans) stops new automatic purchases. OpenAI can still use credits already in your account. Activity records permission changes, detected paid use and quota resets separately.

**Why does the tray say “Measuring rate”?** To estimate credits spent per hour, the tray needs at least 10 minutes of data and two separate drops in the account’s balance within the last 30 minutes. Measurement starts over when quota-baton detects a top-up.

**Will my measurements survive a restart?** The published v0.8.6 release starts from scratch. Builds from this source save recent quota and credit readings locally in `state/usage-forecast-v1.json` and reuse them after a restart or update. If the file is missing or damaged, or the readings are too old, measurement starts over automatically.

### Reset credits

**Check reset credits** in the account menu shows the available grants and their expiry dates. Opening the preview spends nothing. A reset credit restores eligible limits, and using one is irreversible.

**Use one now.** Choose **Confirm use…**, check the account and expiry, then type `I agree` (`동의합니다` in Korean) directly into the confirmation field. Pasting is disabled. Click **Use one reset credit** to authorize a single use. If the outcome is unclear, refresh the credit details before trying again.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-confirm-dark.png">
  <img alt="One-credit confirmation showing the selected account, expiry, typed consent and Cancel button" src="docs/assets/ui-confirm.png" width="440">
</picture>

**Use one before it expires.** Automatic use is **off by default**. In the tray, open **Settings → Automatic reset credit use**, select an account and choose **Set up automatic use**. Read the conditions, type the confirmation phrase and select **Enable for this account**. This permission also applies to future credits on that account.

<img alt="Automatic reset credit settings with per-account status, setup, history and Stop all" src="docs/assets/ui-automatic.png" width="670">

- **10 minutes before expiry**, the core records a reminder and the tray can notify you. If the core misses the reminder window, it skips that credit.
- **5 minutes before expiry**, the core checks eligibility again. You must have used **at least 5%** of an affected limit whose scheduled reset comes after the credit expires. Keep the PC awake and the core running.
- **Stop all** disables automatic use across accounts. If another automatic attempt occurs within an hour of any reset request, including a manual one, the core blocks it, disables automatic use for all accounts and records a warning. Check **History** before enabling it again.

## How routing works

`claude-qb` and `codex-qb` route official CLI traffic to the local core on `127.0.0.1:10200`. When a new session starts, the core checks each account's 5-hour and weekly windows and uses available headroom, model eligibility and routing preferences to choose an account. An account that just accepted a new session is held back from another burst launch until fresh usage data arrives, preventing sessions from piling onto one account.

A Claude limit that applies only to one model can leave other models available on that account. The [relay contract](docs/contract.md) describes how the proxy handles requests, rate limits and retries without translating between providers.

The default policy permits bounded rebalancing. `recover` switches only when the current account becomes ineligible. `strict` disables automatic switching. A switch can cost prompt-cache reuse. The proxy never replays a request on another account after delivery of the response has begun. [Paid credit protection](#paid-credits-in-codex) is on by default for each Codex account.

<details>
<summary>See two days of anonymized usage across Codex and Claude accounts</summary>

Weekly usage rose at different times across four Codex accounts.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/codex-weekly-dark.png">
  <img alt="Weekly usage of four Codex accounts over Oct 21 to 22, 2026 showing staggered consumption across accounts" src="docs/assets/codex-weekly-light.png">
</picture>

Each of these three Claude accounts has its own 5-hour reset schedule.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/claude-5h-dark.png">
  <img alt="5-hour usage of three Claude accounts over Oct 21 to 23, 2026 showing staggered 5-hour rolling cycles" src="docs/assets/claude-5h-light.png">
</picture>

Both charts are plotted from real local usage history with account names anonymized. See the [architecture guide](docs/architecture.md) for the full routing and memory model.

</details>

### Leave quota for other work

Each account can keep a separate reserve for its five-hour and weekly limits. Both are off by default. For example, with `reserve_5h = 20` and `reserve_7d = 10` under `[accounts."<account-id>"]`, quota-baton stops sending new requests to that account when either window reaches its reserve. Set either value to zero to remove that limit.

A protected account also waits for a fresh reading if the relevant quota is unknown. Requests already in flight and delayed usage reports can take the actual balance below the reserve.

## Quick start (Windows)

Run the installer in PowerShell:

```powershell
irm https://raw.githubusercontent.com/MeroZemory/quota-baton/main/install.ps1 | iex
```

The installer downloads the latest verified release (SHA-256 checked), installs to `%LOCALAPPDATA%\Programs\quota-baton`, previews the `claude-qb` and `codex-qb` launchers before applying changes, and registers the tray app at login. Running it again upgrades in place without dropping open sessions. To remove everything later, run `uninstall.ps1` (add `-RemoveData` only if you also want to delete saved accounts).

Next, log in to your accounts (add `--no-browser` on a headless machine):

```powershell
quota-baton accounts login claude
quota-baton accounts login codex
```

Start sessions with `claude-qb` or `codex-qb`. Your original `claude` and `codex` commands remain available for direct connections.

<details><summary>Manual installation or importing an existing login</summary>

1. Download the release archive from [Releases](https://github.com/MeroZemory/quota-baton/releases) or build from source with `cargo build --release --workspace` (Rust 1.93+, MSVC toolchain on Windows).
2. Preview and apply client wiring with `quota-baton wire` then `quota-baton wire --apply` (remove with `quota-baton unwire --apply`).
3. Launch `quota-baton-tray.exe`; it manages the local core automatically.
4. To transfer an existing login, run `quota-baton accounts takeover claude <home>` or `quota-baton accounts takeover codex <home>`. Review the account and warning before adding `--yes`. A full transfer renames the original credential file and immediately refreshes the login. Claude sessions can stay open, but they may lose authentication and require a new login. Close Codex first.

</details>

## Linux headless core

On Linux (`x86_64`, Ubuntu 24.04+ with systemd 255), quota-baton runs as a hardened headless systemd service serving local containers over per-box Unix sockets and scoped keys, with browserless OAuth login and zero-downtime `serve --takeover` upgrades. See [docs/linux.md](docs/linux.md) for installation and container wiring.

## Everyday commands

| Command | Purpose |
|---|---|
| `quota-baton status` | Core health, ports, and per-account quota summary |
| `quota-baton accounts list --detail` | Accounts, usage windows, and burn-rate forecasts |
| `quota-baton accounts refresh-usage <id>` | Force a fresh usage check for one account |
| `quota-baton accounts pause <id>` / `resume <id>` | Pause or resume placing new sessions on an account |
| `quota-baton accounts release-hold <id>` | Clear a quota hold manually and probe on the next request |
| `quota-baton routing ...` | Set per-project or per-session policy (`strict`, `recover`, `rebalance`) |
| `codex-qb resume <id>` | Resume a Codex conversation by ID |
| `codex-qb --account <id>` | Prefer an account and its model catalog for a new session |
| `codex-qb --images` | Launch a Codex session on an image-capable account |
| `codex-qb --urgent` / `claude-qb --urgent` | Prefer a switch at a 5-hour limit, subject to cache waits and routing rules |

To define a short launcher alias such as `codex-ab` for a specific account, add `short = "ab"` under that account in `config.toml` and re-run `quota-baton wire --apply`.

## Configuration and limits

- **Local-only by default.** Configuration lives in `%LOCALAPPDATA%\quota-baton\config.toml` (override with `QB_HOME`). The core binds strictly to `127.0.0.1` (port `10200` for client traffic, `10201` for the authenticated admin API) and encrypts tokens with Windows DPAPI (or systemd credentials on Linux).
- **Subscription accounts only.** Supports Claude subscriptions (Claude Code) and ChatGPT subscriptions (Codex CLI). Pay-per-token API keys are not mixed into subscription pools.
- **Platform split.** The native tray, dashboard, and `*-qb` launchers are Windows 11 (`x64`) only; Linux runs the headless core and CLI.
- **Cache cost on moves.** Switching accounts can require a session to reread context. Codex may also lose access to earlier reasoning state.
- **Forecasts are estimates.** Exhaustion times are computed from recent local observations, not provider guarantees.
- **Your accounts, your terms.** Use quota-baton only with accounts you own, in compliance with each provider's terms.

## Documentation and development

- [Product intent](docs/product-intent.md) · [Documentation map](docs/README.md)
- [Architecture](docs/architecture.md): system structure, memory bounds, routing, and verification
- [Behaviour contract](docs/contract.md): normative rules tested by the suite
- [Decision log](docs/decisions.md): design choices and rationale
- [Linux guide](docs/linux.md): headless systemd core and container setup
- [User guide (Korean)](docs/user-guide.md)

Build and verify from source (set `QB_HOME` to a scratch directory when running a development core):

```powershell
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## TODO — Recheck Codex billing controls

When reviewing [Codex CLI releases](https://github.com/openai/codex/releases) or OpenAI billing changes, check these capabilities separately.

- [ ] **Subscription-only requests.** If OpenAI adds a server-side spending block, verify that it prevents use of existing credits even when concurrent requests cross the limit. Once verified, use it to allow the full subscription allowance. Keep the 1% safeguard wherever the block is unavailable or unconfirmed.
- [ ] **Automatic reload.** Check whether the [Codex account API](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/codex-backend-openapi-models/src/models/credit_status_details.rs#L14-L40) supports reading or changing this setting. If supported, show the confirmed status and require explicit consent for changes. Never infer that existing credits are protected from the reload setting.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. The vendored `vendor/tungstenite` retains its own license.
