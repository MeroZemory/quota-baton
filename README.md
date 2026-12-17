# quota-baton

> [!WARNING]
> **Using quota-baton with Claude Code risks account suspension.** quota-baton stores and refreshes Claude OAuth tokens locally and relays requests with them. This conflicts with [Anthropic’s credential rules](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use). Its [Consumer Terms](https://www.anthropic.com/legal/consumer-terms) allow suspension without notice. To avoid the relay, use `claude` directly with no gateway.

**Keep reviewing code when one account hits its limit.** quota-baton is a local proxy for Codex CLI and Claude Code. If another of your accounts can run the same model with the same provider, quota-baton can route your next request there without making you sign in again.

- **Protect long conversations.** New sessions can use spare capacity while active sessions usually stay on their current account. [Limits on switching](#how-routing-works) reduce how often another account has to reprocess your prompt.
- **See what will run out first.** The Windows dashboard shows each session’s account, five-hour and weekly limits, and when each account is likely to hit a limit.
- **Save quota for later.** [Set a reserve](#leave-quota-for-other-work) on either limit per account. By default, both **Allow paid credits** for Codex and **Automatic reset credit use** are off.

[Install on Windows](#quick-start-windows) · [Linux setup](docs/linux.md) · [Quota bars](#read-the-quota-bars) · [Paid credits](#paid-credits-in-codex) · [Reset credits](#reset-credits) · [한국어 사용법](docs/user-guide.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-overview-dark.png">
  <img alt="Overview shows the Codex session test-harness on team after dana reached its five-hour limit. Other conversations are grouped by account." src="docs/assets/ui-overview-light.png">
</picture>

*Sample data. The Codex account `dana` has 36% left for the week but no five-hour quota. The session `test-harness` has moved to `team`.*

## Quick start (Windows)

Install Codex CLI or Claude Code on Windows 11 x64 first. Review your provider’s terms and [install.ps1](install.ps1), then run the installer in PowerShell with English prompts.

```powershell
$installer = Invoke-RestMethod -Uri 'https://raw.githubusercontent.com/MeroZemory/quota-baton/main/install.ps1'
& ([scriptblock]::Create($installer)) -Lang en
```

The installer verifies the release archive’s SHA-256 checksum and previews the new launchers. Confirm the changes to install the launchers and start the tray app at sign-in. Your existing `codex` and `claude` commands retain their settings.

Open a new terminal. Repeat the login command for each ChatGPT subscription you want to use.

```powershell
quota-baton accounts login codex
quota-baton status
codex-qb
```

You can use Codex alone. For Claude Code, run `quota-baton accounts login claude` to add an account, then use `claude-qb` to launch your installed CLI. Like a direct subscription login, `claude-qb` asks for a one-hour prompt cache for the main conversation and keeps the five-minute default for subagents, unless you chose a lifetime yourself in an environment variable, a settings file or a managed policy. Turn it off with `quota-baton wire --claude-main-cache-ttl default --apply`; details are in the [user guide](docs/user-guide.md#claude-qb-주-대화의-1시간-캐시).

Send a prompt, then double-click the tray icon. In **Overview**, select **Group by account** to find the session and the account serving it.

The tray defaults to Korean. For English, set `language = "en"` under `[ui]` in `%LOCALAPPDATA%\quota-baton\config.toml` and restart the tray. `-Lang en` applies only to the installer.

<details>
<summary>Update, uninstall or install manually</summary>

Rerun the installer to update quota-baton in `%LOCALAPPDATA%\Programs\quota-baton`. [uninstall.ps1](uninstall.ps1) keeps your account data unless you add `-RemoveData`.

For a manual installation, extract a [Windows release](https://github.com/MeroZemory/quota-baton/releases) or run `cargo build --release --workspace` with Rust 1.93+ and MSVC. Put both executables on your `PATH`. Start `quota-baton-tray.exe` to run the core, preview changes with `quota-baton wire` and apply them with `quota-baton wire --apply`. Undo with `quota-baton unwire --apply`.

</details>

<details>
<summary>Transfer an existing login to quota-baton</summary>

Close Codex first. Preview with `quota-baton accounts takeover codex <home>` or `quota-baton accounts takeover claude <home>` using the original client’s home directory. Read the warning before adding `--yes`. A full transfer renames the credential file and immediately refreshes the OAuth tokens. Open Claude sessions may need to sign in again.

</details>

## How routing works

For **new sessions**, the proxy checks model access, quota, reset times and current load. It also accounts for recently launched sessions while waiting for usage updates, reducing the chance that a burst of new sessions will all use the same account.

For **active sessions**, a short wait for a five-hour reset can preserve the prompt cache. A usage forecast or an earlier reset on another account won’t trigger a switch. Switching requires an eligible account and may discard cached input or earlier reasoning state.

The proxy never switches accounts mid-stream. Once it starts sending a response to the CLI, it won’t retry the request on another account. If the CLI stops, you may need to retry in the same conversation.

### Choose when a session can switch

| Policy | When a session can switch accounts |
|---|---|
| `rebalance` (default) | For recovery, sustained overload or after a long idle period when the original account is too busy or low on quota |
| `recover` | Only when the current account becomes ineligible |
| `strict` | No automatic switch. The request can fail if the account is unavailable |

To keep a long review on its current account while that account remains eligible, get the full root session ID from `quota-baton routing list` and run `quota-baton routing session <id> --mode recover`. Child agents inherit the policy.

In **Overview**, **Urgent** favors switching at a five-hour limit. **Move** marks a waiting session urgent. Neither overrides the policy or guarantees an immediate switch. Claude Code cannot resume automatically.

### How repeated switches are limited

Switching accounts mid-conversation can use up the very quota you hoped to save. If the current account is still usable, quota-baton limits how often it can [switch accounts to balance load](docs/contract.md#c71-session-spreading-and-overload-rebalance-d15).

- **Per provider**, quota-baton allows up to four such switches in ten minutes. It keeps the current account if the input size is unknown or exceeds 8 MiB. It also waits 30 minutes between switches for the same session group. Recovery from an unusable account is exempt from these limits.
- **Per session**, the usual limit is one switch in ten minutes and three per hour. A newly confirmed failure can allow emergency recovery.
- **Across all accounts**, a seventh distinct incident in ten minutes pauses switching for four minutes. Several sessions leaving the same failed account can count as one incident.

**Activity** shows why a session switched accounts and which account took over. The dashboard estimates how many extra tokens the new account had to read by comparing uncached input on the next turn with earlier turns. It reports totals for the last hour and day, with a separate count for switches it couldn’t measure. These [estimates of extra input tokens](docs/contract.md#move-protection) can warn about this overhead only after a switch. They cannot cap the total cost of switching several sessions.

<details>
<summary>See the limit and account switch in Activity</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-events-dark.png">
  <img alt="Activity records dana hitting its five-hour limit, test-harness moving to team, and separate events for credit use and resets." src="docs/assets/ui-events-light.png">
</picture>

</details>

## Read the quota bars

Click the Windows tray icon to check the five-hour and weekly limits. The filled portion of each bar shows the quota **remaining**.

- The **white marker** shows the remaining quota at a steady usage rate through the reset time. Two hours into a five-hour window, the line is at 60%. If you have 75% left, you’re using quota more slowly than that rate.
- If a reset credit expires before the next scheduled reset, the **pink marker** shows the pace that would use up your quota by then. Hover over it to see when the credit expires. The marker does not schedule or spend a credit.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-flyout-dark.png">
  <img alt="Tray showing separate five-hour and weekly balances. Pink markers on team show an earlier reset credit expiry." src="docs/assets/ui-flyout-light.png" width="380">
</picture>

<details>
<summary>Compare forecasts and account timelines in Usage</summary>

Forecasts change with your workload. If two accounts each have 50% left, the dashboard counts that as one full account. Plans can have different limits, so this total doesn’t tell you how many tokens you have left.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-usage-dark.png">
  <img alt="Usage compares remaining quota with an even pace and shows each account’s upcoming resets and forecast." src="docs/assets/ui-usage-light.png">
</picture>

</details>

<details>
<summary>See two days of anonymized local usage</summary>

Weekly quota usage increased at different times across four Codex accounts.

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

If you set a reserve, the proxy checks that limit before routing requests. When the remaining quota reaches the reserve or there’s no recent reading, the proxy stops sending requests to that account. In-flight requests, delayed usage reports and usage outside quota-baton can still reduce the balance below the reserve.

## Paid credits in Codex

**Allow paid credits** lets an account continue after its subscription allowance runs out. It’s off by default. When it is disabled, the proxy stops sending requests to an account if it detects available credits and either the five-hour or weekly allowance is at least 99% used.

The account menu hides the option to lift the hold while this protection is active.

**The 1% buffer cannot guarantee zero spending.** Concurrent requests can cross the limit between readings. [Codex CLI 0.177.4](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/codex-api/src/common.rs#L408-L502) has no subscription-only request option. Turning off [OpenAI automatic reload](https://help.openai.com/en/articles/12642688-using-credits-for-flexible-usage-in-chatgpt-personal-plans) stops automatic purchases. Existing credits can still be spent.

<details>
<summary>Why the tray says “Measuring rate” and what survives a restart</summary>

The hourly spending rate is calculated from changes in the account’s total credit balance. It needs at least ten minutes of readings and two balance drops within the past 30 minutes. A detected top-up restarts measurement.

Starting with v0.9.0, quota-baton resumes estimates after a restart using recent readings from `state/usage-forecast-v1.json`. If the file is missing, damaged or stale, measurement starts over.

If you select **Refresh usage** too soon, the tray shows how long to wait before trying again. The default interval is five minutes per account. A failed check can extend the wait. You can keep working while you wait if the account is available.

</details>

## Reset credits

A reset credit restores eligible limits early. It is separate from a paid credit balance. Choose **Check reset credits** in the account menu to preview the effects and expiry without spending one. Codex selects the eligible credit that expires first. If Claude offers several, choose one before confirming. Spending a reset credit is irreversible.

**To use one now**, choose **Confirm use…**, verify the account and expiry, then type `I agree` (`동의합니다` in Korean). Pasting is disabled. Click **Use one reset credit**. If the outcome is unclear, refresh the details before trying again.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-confirm-dark.png">
  <img alt="Confirmation identifies the account, limits, expiry and consent required to spend one reset credit." src="docs/assets/ui-confirm.png" width="440">
</picture>

### Use one before it expires

Automatic use is **off by default**. In the tray, open **Settings**, then **Automatic reset credit use**. Select an account and **Set up automatic use**. Type the confirmation phrase and click **Enable for this account**. This authorization also applies to future reset credits on that account.

<img alt="Automatic reset credit settings with account status, setup, history and Stop all." src="docs/assets/ui-automatic.png" width="670">

- **Ten minutes before expiry**, the core records a reminder. It skips the credit if it misses this window. Keep the PC awake and the core running.
- **Five minutes before expiry**, the core rechecks eligibility. At least 5% of an affected limit must be used, and its scheduled reset must come after expiry.
- **Stop all** disables automatic use across accounts. Muting alerts does not. Neither cancels a request already sent.

An automatic attempt within an hour of any reset request, even a manual one, is blocked and disables automatic use for all accounts. An automatic attempt with an uncertain outcome also disables automatic use. Check **History** before enabling automatic use again.

## Everyday commands

<details>
<summary>Account controls, routing policies and launcher shortcuts</summary>

| Command | What it does |
|---|---|
| `quota-baton status` | Check the core, ports and accounts |
| `quota-baton accounts list --detail` | Show account IDs, limits and forecasts |
| `quota-baton accounts refresh-usage <id>` | Request a fresh reading |
| `quota-baton accounts pause <id>` | Stop using an account. Existing sessions may switch accounts |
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

The core forwards CLI request bodies unchanged to the provider. It uses subscription accounts only. The client and admin endpoints use separate credentials and listen on `127.0.0.1` at ports `10200` and `10201`, respectively.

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

- [ ] **Subscription-only requests.** Verify that any new server-side block protects existing credits even when concurrent requests cross the limit. Use the full subscription allowance where this protection has been verified. Retain the 1% buffer elsewhere.
- [ ] **Automatic reload.** Check whether the [Codex account API](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/codex-backend-openapi-models/src/models/credit_status_details.rs#L14-L40) can read or change this setting. Show only confirmed status and require consent for changes. Verify protection of existing credits independently.

</details>

## License

Available under either the [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) license. The vendored `vendor/tungstenite` retains its own license.
