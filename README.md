# quota-baton

> [!WARNING]
> **Using quota-baton with Claude Code risks account suspension.** quota-baton stores and refreshes Claude OAuth tokens locally and relays requests with them. This conflicts with [Anthropic’s credential rules](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use). Its [Consumer Terms](https://www.anthropic.com/legal/consumer-terms) allow suspension without notice. To avoid the relay, use `claude` directly with no gateway.

**Keep a code review going when one account hits its limit.** quota-baton is a local proxy for Codex CLI and Claude Code. It can send your next turn to another of your own accounts with the same provider and model, saving you a manual login switch.

- **Protect long conversations.** New sessions can use spare capacity while active ones usually stay put. [Limits on switching](#how-routing-works) reduce how often a new account has to reread your prompt.
- **See what will run out first.** The Windows dashboard shows each session’s account, five-hour and weekly limits, and projected exhaustion times.
- **Save quota for later.** [Set a reserve](#leave-quota-for-other-work) on either limit per account. Paid Codex credits and automatic reset credit use are both off by default in quota-baton.

[Install on Windows](#quick-start-windows) · [Linux setup](docs/linux.md) · [Quota bars](#read-the-quota-bars) · [Paid credits](#paid-credits-in-codex) · [Reset credits](#reset-credits) · [한국어 사용법](docs/user-guide.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-overview-dark.png">
  <img alt="Overview shows the Codex session test-harness on team after dana reached its five-hour limit. Other conversations are grouped by account." src="docs/assets/ui-overview-light.png">
</picture>

*Sample data. The Codex account `dana` has 36% left for the week but no five-hour quota. The session `test-harness` has moved to `team`.*

## Quick start (Windows)

Start with Codex CLI or Claude Code installed on Windows 11 x64. Review your provider’s terms and [install.ps1](install.ps1), then run the installer in PowerShell with English prompts.

```powershell
$installer = Invoke-RestMethod -Uri 'https://raw.githubusercontent.com/MeroZemory/quota-baton/main/install.ps1'
& ([scriptblock]::Create($installer)) -Lang en
```

The installer verifies the release archive’s SHA-256 checksum and previews the new launchers. Accept to install them and start the tray at sign-in. Your original `codex` and `claude` commands keep their settings.

Open a new terminal. Repeat the login command for each ChatGPT subscription you want to use.

```powershell
quota-baton accounts login codex
quota-baton status
codex-qb
```

You can use Codex alone. For Claude Code, `quota-baton accounts login claude` adds a login and `claude-qb` launches your installed CLI.

Send a prompt, then double-click the tray icon. In **Overview**, select **Group by account** to find the session and the account serving it.

The tray defaults to Korean. For English, set `language = "en"` under `[ui]` in `%LOCALAPPDATA%\quota-baton\config.toml` and restart the tray. `-Lang en` applies only to the installer.

<details>
<summary>Update, uninstall or install manually</summary>

Rerun the installer to upgrade in `%LOCALAPPDATA%\Programs\quota-baton`. [uninstall.ps1](uninstall.ps1) keeps your account data unless you add `-RemoveData`.

For manual setup, extract a [Windows release](https://github.com/MeroZemory/quota-baton/releases) or run `cargo build --release --workspace` with Rust 1.93+ and MSVC. Put both executables on your `PATH`. Start `quota-baton-tray.exe` to run the core, preview changes with `quota-baton wire` and apply them with `quota-baton wire --apply`. Undo with `quota-baton unwire --apply`.

</details>

<details>
<summary>Transfer an existing login to quota-baton</summary>

Close Codex first. Preview with `quota-baton accounts takeover codex <home>` or `quota-baton accounts takeover claude <home>` using the original client’s home directory. Read the warning before adding `--yes`. A full transfer renames the credential file and immediately refreshes the login. Open Claude sessions may need to sign in again.

</details>

## How routing works

For **new sessions**, the proxy checks model access, quota, reset times and current load. It accounts for recent launches while waiting for usage updates so a burst of sessions is less likely to land on one account.

For **active sessions**, a short wait for a five-hour reset can preserve the prompt cache. A forecast or an earlier reset elsewhere won’t trigger a move. Switching requires an eligible account and may lose cached input or earlier reasoning state.

The proxy never moves a running stream or replays a request on another account once delivery starts. If the CLI stops, you may need to retry in the same conversation.

### Choose when a session can switch

| Policy | When an account can change |
|---|---|
| `rebalance` (default) | For recovery, sustained overload or after a long idle period when the original account is too busy or low on quota |
| `recover` | Only when the current account becomes ineligible |
| `strict` | No automatic switch. The request can fail if the account is unavailable |

To keep a long review on its account while it remains usable, get the full root session ID from `quota-baton routing list` and run `quota-baton routing session <id> --mode recover`. Child agents inherit the policy.

In **Overview**, **Urgent** favors switching at a five-hour limit. **Move** marks a waiting session urgent. Neither overrides the policy or guarantees an immediate switch. Claude Code cannot resume automatically.

### How repeated switches are limited

Moving a long conversation can use up the very quota you hoped to save. The default rules limit both the size and frequency of [optional moves](docs/contract.md#c71-session-spreading-and-overload-rebalance-d15).

- **Per provider**, quota-baton allows up to four optional moves in ten minutes. It skips requests with unknown input size or more than 8 MiB of input and waits 30 minutes between optional moves for the same session group. Recovery from an unusable account is exempt from these limits.
- **Per session**, the usual limit is one move in ten minutes and three per hour. A newly confirmed failure can allow emergency recovery.
- **Across all accounts**, a seventh distinct incident in ten minutes pauses moves for four minutes. Several sessions leaving the same failed account can count as one incident.

**Activity** shows why a session moved and where it went. The dashboard estimates how many extra tokens the new account had to read by comparing uncached input on the next turn with earlier turns. It reports totals for the last hour and day, with unmeasured moves counted separately. These [reread estimates](docs/contract.md#move-protection) warn after the fact. They cannot cap the total cost of moving several sessions.

<details>
<summary>See the limit and account switch in Activity</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-events-dark.png">
  <img alt="Activity records dana hitting its five-hour limit, test-harness moving to team, and separate events for credit use and resets." src="docs/assets/ui-events-light.png">
</picture>

</details>

## Read the quota bars

Click the Windows tray icon to check the five-hour and weekly limits. The filled part of each bar shows how much is **left**.

- **White** marks an even pace until reset. Two hours into a five-hour window, the line is at 60%. With 75% left, you’re using quota more slowly.
- **Pink** marks the same pace against an earlier reset credit expiry. Hover for the deadline. The marker never schedules or spends a credit.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-flyout-dark.png">
  <img alt="Tray showing separate five-hour and weekly balances. Pink markers on team show an earlier reset credit expiry." src="docs/assets/ui-flyout-light.png" width="380">
</picture>

<details>
<summary>Compare forecasts and account timelines in Usage</summary>

Forecasts change with your workload. Two accounts with 50% left each add up to one account-equivalent, even across different plans. That sum doesn’t measure remaining tokens.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-usage-dark.png">
  <img alt="Usage compares remaining quota with an even pace and shows each account’s upcoming resets and forecast." src="docs/assets/ui-usage-light.png">
</picture>

</details>

<details>
<summary>See two days of anonymized local usage</summary>

Weekly usage grew at different times across four Codex accounts.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/codex-weekly-dark.png">
  <img alt="Weekly usage across four Codex accounts on October 21 and 22, 2026." src="docs/assets/codex-weekly-light.png">
</picture>

These three Claude accounts had different five-hour reset schedules.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/claude-5h-dark.png">
  <img alt="Five-hour usage across three Claude accounts from October 21 to 23, 2026." src="docs/assets/claude-5h-light.png">
</picture>

</details>

### Leave quota for other work

Under `[accounts."<account-id>"]` in `config.toml`, set `reserve_5h = 20` to keep 20% of the five-hour allowance or `reserve_7d = 10` to keep 10% of the weekly allowance. Both default to zero.

When a limit reaches its configured reserve or lacks a fresh reading, the proxy stops sending requests to that account. In-flight requests, delayed reports and outside use can still take the balance below the reserve.

## Paid credits in Codex

**Allow paid credits** lets an account continue after its subscription allowance runs out. It’s off by default. With it off, the proxy stops sending requests to an account when it detects available credits and sees either the five-hour or weekly limit at least 99% used.

**The 1% buffer cannot guarantee zero spending.** Concurrent requests can cross the limit between readings. [Codex CLI 0.177.4](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/codex-api/src/common.rs#L408-L502) has no subscription-only request option. Turning off [OpenAI automatic reload](https://help.openai.com/en/articles/12642688-using-credits-for-flexible-usage-in-chatgpt-personal-plans) stops automatic purchases. Existing credits can still be spent.

<details>
<summary>Why the tray says “Measuring rate” and what survives a restart</summary>

The hourly rate tracks the entire account’s balance. It needs at least ten minutes of readings and two balance drops within the past 30 minutes. A detected top-up restarts measurement.

The published v0.8.6 release starts over after a restart. Builds from this source reuse recent quota and credit readings from `state/usage-forecast-v1.json` unless the file is missing, damaged or stale.

</details>

## Reset credits

A reset credit restores eligible limits early. It is separate from a paid credit balance. Choose **Check reset credits** in the account menu to preview the effects and expiry without spending one. Codex selects the eligible credit that expires first. If Claude offers several, choose one before confirming. Spending a reset credit is irreversible.

**To use one now**, choose **Confirm use…**, verify the account and expiry, then type `I agree` (`동의합니다` in Korean). Pasting is disabled. Click **Use one reset credit**. If the outcome is unclear, refresh the details before trying again.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-confirm-dark.png">
  <img alt="Confirmation identifies the account, limits, expiry and consent required to spend one reset credit." src="docs/assets/ui-confirm.png" width="440">
</picture>

### Use one before it expires

Automatic use is **off by default**. In the tray, open **Settings**, then **Automatic reset credit use**. Select an account and **Set up automatic use**. Type the confirmation phrase and click **Enable for this account**. Permission covers future credits on that account too.

<img alt="Automatic reset credit settings with account status, setup, history and Stop all." src="docs/assets/ui-automatic.png" width="670">

- **Ten minutes before expiry**, the core records a reminder. It skips the credit if it misses this window. Keep the PC awake and the core running.
- **Five minutes before expiry**, the core rechecks eligibility. At least 5% of an affected limit must be used, and its scheduled reset must come after expiry.
- **Stop all** disables automatic use across accounts. Muting alerts does not. Neither cancels a request already sent.

An automatic attempt within an hour of any reset request, even a manual one, is blocked and disables automatic use for all accounts. An uncertain automatic result also stops automation. Check **History** before opting in again.

## Everyday commands

<details>
<summary>Account controls, routing policies and launcher shortcuts</summary>

| Command | What it does |
|---|---|
| `quota-baton status` | Check the core, ports and accounts |
| `quota-baton accounts list --detail` | Show account IDs, limits and forecasts |
| `quota-baton accounts refresh-usage <id>` | Request a fresh reading |
| `quota-baton accounts pause <id>` | Stop using an account. Existing sessions may move |
| `quota-baton accounts resume <id>` | Make the account available again |
| `quota-baton accounts release-hold <id>` | Retry a quota hold on the next request. Paid credit protection still applies |
| `quota-baton routing list` | Inspect project policies and root session IDs |
| `codex-qb resume <id>` | Reopen a Codex conversation by its conversation ID |
| `codex-qb --account <id>` | Prefer an account for a new session |
| `codex-qb --images` | Start an image session in a separate Codex home |
| `codex-qb --urgent` or `claude-qb --urgent` | Prefer switching at the five-hour limit |

For a shortcut such as `codex-ab`, set `short = "ab"` under the Codex account in `config.toml` and rerun `quota-baton wire --apply`.

</details>

## Local data and access

The core forwards CLI request bodies unchanged to the provider. It uses subscription accounts only. Client traffic and administration use separate credentials on `127.0.0.1`, ports `10200` and `10201` respectively.

Windows protects saved OAuth tokens with DPAPI for the current user. Programs running as that user may still access them. `QB_HOME` overrides the data directory.

The [headless Linux service](docs/linux.md) on Ubuntu 24.04+ uses a master key supplied through systemd credentials. The guide covers browserless login, per-container access and upgrades with `serve --takeover`.

## Documentation and development

[Product intent](docs/product-intent.md) · [Documentation map](docs/README.md) · [Architecture](docs/architecture.md) · [Behaviour contract](docs/contract.md) · [Decision log](docs/decisions.md) · [한국어 사용법](docs/user-guide.md)

Use a separate `QB_HOME` for development. Check the workspace from the repository root.

```powershell
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

<details>
<summary>TODO — Recheck Codex billing controls</summary>

When reviewing [Codex CLI releases](https://github.com/openai/codex/releases) or billing changes, check these controls separately.

- [ ] **Subscription-only requests.** Verify that any new server-side block protects existing credits even when concurrent requests cross the limit. Use the full allowance where verified. Keep the 1% safeguard elsewhere.
- [ ] **Automatic reload.** Check whether the [Codex account API](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/codex-backend-openapi-models/src/models/credit_status_details.rs#L14-L40) can read or change this setting. Show only confirmed status and require consent for changes. Verify protection of existing credits independently.

</details>

## License

Choose [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE). The vendored `vendor/tungstenite` retains its own license.
