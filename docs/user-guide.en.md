# quota-baton user guide

> [!WARNING]
> **Using quota-baton with Claude Code risks account suspension.** quota-baton stores and refreshes Claude OAuth tokens locally and relays requests with them. This conflicts with [Anthropic’s credential rules](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use). Its [Consumer Terms](https://www.anthropic.com/legal/consumer-terms) allow suspension without notice. To avoid the relay, use `claude` directly with no gateway.

**Keep a long coding session going when one account runs out of quota.** quota-baton is a local proxy for Codex CLI and Claude Code. It can send your next request to another of your accounts with the same provider and model. You can keep the conversation open without signing in again.

[Project home](../README.md) · [Install on Windows](#quick-start-windows) · [Set up Linux](linux.md) · [Read the quota bars](#read-the-quota-bars) · [Control spending](#optional-claude-api-fallback-on-windows) · [한국어 사용법](user-guide.md)

## Example

In this example, `dana` has **36% left this week** and **0% left in its five-hour window**. The Codex session `test-harness` continues on `team`. Open **Overview** to see which account is handling each conversation.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/ui-overview-dark.png">
  <img alt="Overview shows the Codex session test-harness on team after dana reached its five-hour limit. Other conversations are grouped by account." src="assets/ui-overview-light.png">
</picture>

*Sample accounts and conversations.*

- **Keep your cache when possible.** New sessions can use spare capacity first. [Switch limits](#how-repeated-switches-are-limited) keep load balancing from repeatedly sending long conversations to a new account.
- **Keep quota in reserve.** [Set a floor](#leave-quota-for-other-work) for each account or [track a personal deadline](#set-a-personal-codex-deadline) alongside the scheduled reset.
- **Choose when to spend.** [Claude API fallback](#optional-claude-api-fallback-on-windows), [Codex paid credits](#paid-credits-in-codex) and [automatic reset credit use](#reset-credits) are separate and off by default. The Codex buffer cannot guarantee zero spending.

## Quick start (Windows)

On Windows 11 x64, install the CLI you want to use first.

- Both launchers go in `%APPDATA%\npm`. Make sure this folder exists and is on your user `PATH`, even for a Claude-only setup.
- For Codex, install the CLI through npm so that `%APPDATA%\npm\codex.cmd` exists. For Claude Code, check that `claude --version` works in a new terminal.

Review your provider’s terms first. The installer proposes launchers for all detected clients and enables startup at sign-in. Use [manual installation](#manual-installation) to choose just one client or skip automatic startup.

Download [install.ps1](../install.ps1) in PowerShell and inspect it before running it.

```powershell
$installer = Invoke-RestMethod -Uri 'https://raw.githubusercontent.com/MeroZemory/quota-baton/main/install.ps1'
$installer
```

Run the script you just reviewed with English prompts.

```powershell
& ([scriptblock]::Create($installer)) -Lang en
```

The installer verifies the release archive’s SHA-256 checksum, installs the binaries and updates your user `PATH` before it previews the launchers. Check the preview before you confirm. Pressing Enter accepts the proposed launchers and enables startup at sign-in. Your existing `codex` and `claude` commands retain their settings.

### Sign in and verify the connection

For **Codex**, open a new terminal and run these commands. For **Claude Code**, skip to [Claude sign-in](#claude-sign-in).

```powershell
quota-baton accounts login codex
quota-baton status
codex-qb
```

Send a prompt, then double-click the tray icon. In **Overview**, select **Group by account**. If your session appears under the account you just added, the connection works. Repeat the login step to add a second account for switching.

**Want the tray in English?** Open **설정 → 모든 설정…**, click the value on the **언어** row and choose **English**. Every setting is one row with an icon and its current value in that list, so you can also change the theme, the tray limit layout, notifications and placement for new sessions in **All settings** without restarting. By default the tray stacks the five-hour and weekly limits and shows each one on one line: label, remaining, gauge and reset time. Choose **Above gauge** under **Time and remaining** to put the text above each gauge, or set `limit_text = "above"` under `[tray]` in `config.toml`. The installer’s `-Lang en` flag only changes its own prompts.

### Claude sign-in

Read the [credential rules](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use) before connecting. In the tray, add a Claude account and choose **Copy URL** or **Open browser**. You can also run `quota-baton accounts login claude` from a terminal. Start the CLI with `claude-qb`. Send a prompt and check **Overview** with **Group by account** selected. You can leave paid API access off.

On a fresh install, `claude-qb` requests a one-hour prompt cache for the main conversation unless you’ve set a cache lifetime yourself. It leaves subagent settings alone. To use the client default, run `quota-baton wire --cache-only --claude-main-cache-ttl default --apply`. See the [cache settings guide in Korean](user-guide.md#claude-qb-주-대화의-1시간-캐시).

### Manual installation

For a manual installation, extract a [Windows release](https://github.com/MeroZemory/quota-baton/releases) or run `cargo build --release --workspace` with Rust 1.93+ and MSVC. Put both executables on your `PATH`. Start `quota-baton-tray.exe` to run the core. Preview the command for the clients you use.

| Clients | Preview |
|---|---|
| Codex | `quota-baton wire --codex-mode dedicated --claude-mode none` |
| Claude Code | `quota-baton wire --codex-mode none --claude-mode dedicated` |
| Both | `quota-baton wire --codex-mode dedicated --claude-mode dedicated` |

By default, the tray and core start when you sign in to Windows. To opt out on a new installation, add `--no-autostart` to the preview command. Review the preview and repeat the same command with `--apply`. Return to [sign-in and verification](#sign-in-and-verify-the-connection) for your chosen client.

To remove the launchers, preview the changes with `quota-baton unwire` and apply them with `quota-baton unwire --apply`.

### Update or uninstall

Rerun the installer to update quota-baton in `%LOCALAPPDATA%\Programs\quota-baton`. [uninstall.ps1](../uninstall.ps1) keeps your account data unless you add `-RemoveData`.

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

Switching accounts mid-conversation can use up the very quota you hoped to save. If the current account is still usable, quota-baton limits how often it can [switch accounts to balance load](contract.md#c71-session-spreading-and-overload-rebalance-d15).

- **Per provider**, quota-baton allows up to four such switches in ten minutes. It keeps the current account if the input size is unknown or exceeds 8 MiB. It also waits 30 minutes between switches for the same session group. Recovery from an unusable account is exempt from these limits.
- **Per session**, the usual limit is one switch in ten minutes and three per hour. A newly confirmed failure can allow emergency recovery.
- **Across all accounts**, a seventh distinct incident in ten minutes pauses switching for four minutes. Several sessions leaving the same failed account can count as one incident.

**Activity** shows why a session switched accounts and which account took over. The dashboard estimates how many extra tokens the new account had to read by comparing uncached input on the next turn with earlier turns. It reports totals for the last hour and day, with a separate count for switches it couldn’t measure. These [estimates of extra input tokens](contract.md#move-protection) can warn about this overhead only after a switch. They cannot cap the total cost of switching several sessions.

<details>
<summary>See the limit and account switch in Activity</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/ui-events-dark.png">
  <img alt="Activity records dana hitting its five-hour limit, test-harness moving to team, and separate events for credit use and resets." src="assets/ui-events-light.png">
</picture>

</details>

## Read the quota bars

Click the Windows tray icon to check the five-hour and weekly limits. The filled portion of each bar shows the quota **remaining**.

- The **white marker** shows the remaining quota at a steady usage rate through the reset time. Two hours into a five-hour window, the line is at 60%. If you have 75% left, you’re using quota more slowly than that rate.
- The **teal triangle** tracks a [personal weekly goal](#set-a-personal-codex-deadline) for Codex. Hover over it to see the pace you need from now until your deadline.
- If a reset credit expires before the next scheduled reset, the **pink marker** shows the pace that would use up your quota by then. Hover over it to see when the credit expires. The marker does not schedule or spend a credit.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/ui-flyout-dark.png">
  <img alt="Tray showing separate five-hour and weekly balances. Pink markers on team show an earlier reset credit expiry." src="assets/ui-flyout-light.png" width="380">
</picture>

<details>
<summary>Compare forecasts and account timelines in Usage</summary>

This example uses 19 hours of recorded usage from four accounts. We replaced the account names and shifted all timestamps by the same amount. The gaps between readings and the reset intervals are unchanged.

In the top two charts, **Pace** shows how much quota would remain at a steady rate. In each account chart below, the lines to the left of **Now** show past readings. Dotted lines to the right show forecasts for up to five hours.

Forecasts change with your workload. If two accounts each have 50% left, the dashboard counts that as one full account. Plans can have different limits, so this total doesn’t tell you how many tokens you have left.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/ui-usage-dark.png">
  <img alt="Usage compares remaining quota with an even pace and shows each account’s upcoming resets and forecast." src="assets/ui-usage-light.png">
</picture>

</details>

<details>
<summary>See two days of anonymized local usage</summary>

Weekly quota usage increased at different times across four Codex accounts.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/codex-weekly-dark.png">
  <img alt="Weekly usage across four Codex accounts on October 21 and 22, 2026." src="assets/codex-weekly-light.png">
</picture>

These three Claude accounts had different five-hour reset schedules.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/claude-5h-dark.png">
  <img alt="Five-hour usage across three Claude accounts from October 21 to 23, 2026." src="assets/claude-5h-light.png">
</picture>

</details>

### Set a personal Codex deadline

Suppose you have 90% left at 3 pm and want to finish by 9 am tomorrow. That’s 5 percentage points per hour, with 45% left at midnight. The white line still tracks the provider’s reset. The triangle tracks your deadline. If the bar extends past the triangle, you’re using quota more slowly than planned.

<img src="assets/weekly-goal.png" width="360" alt="The weekly bar shows 86% left against a target of 88.5%. The tooltip estimates 4.9 percentage points per hour to meet the deadline.">

<details>
<summary>Set a one-time goal in codex-weekly-goals.json</summary>

Create this UTF-8 file in `%LOCALAPPDATA%\quota-baton` or your custom `QB_HOME`. Use `quota-baton accounts list --detail` to find the account ID. Replace the example ID, starting percentage and timestamps. Match `reset_at` to the current weekly reset and set an earlier `deadline`. Include the time zone.

```json
{
  "cx-000001": {
    "start": "2026-12-19T15:00:00+09:00",
    "deadline": "2026-12-20T09:00:00+09:00",
    "remaining_pct": 90,
    "reset_at": "2026-12-26T14:00:00+09:00"
  }
}
```

Restart the tray to load the file. The marker disappears at the deadline or when the weekly window changes. The goal respects any weekly reserve. It only changes the display. It won’t change routing, move a reset or spend credits.

</details>

### Prefer accounts with more weekly quota

In the tray, open **Settings → All settings… → Conversation spreading** and change **Weekly quota used**. The default is 90%. Once projected usage reaches that threshold, Quota Baton prefers other accounts for new conversations. Changes take effect on the next placement. A separate threshold applies near reset.

If the only eligible account has 4% left and no reserve, you can still start or resume a conversation on it. To stop assigning requests at a specific remaining percentage, set an account reserve. Requests already in flight can still use quota.

If a launch or resume fails, check the terminal for each account’s status, available actions and any known reset time in your local time zone. Claude selects an account on the first request.

### Leave quota for other work

In the tray, open **Settings → All settings… → Reserve for other work** and choose **Manage** next to the account. Save a five-hour or weekly reserve. The next routing decision uses the new values. A reserve of 0% turns that limit off.

For file-based configuration, under `[accounts."<account-id>"]` in `config.toml`, set `reserve_5h = 20` to keep 20% of the five-hour allowance or `reserve_7d = 10` to keep 10% of the weekly allowance. Both default to zero.

If you set a reserve, the proxy checks that limit before routing requests. The proxy stops using the account at the reserve or if it can’t verify the current balance. It treats an idle window as full when the last known reset has passed or a fresh snapshot shows no active window. In-flight requests, delayed usage reports and usage outside quota-baton can still reduce the balance below the reserve.

If a reserve stops a running Codex conversation and no other account can take it, Codex shows "You’ve hit your usage limit" followed by a quota-baton line that names the account, its remaining and reserved percentages and where to lower the reserve (it says Settings > Subscriptions; the tray now lists that page as **Reserve for other work**).

## Optional Claude API fallback on Windows

If you want Claude Code to keep working after subscriptions run out, choose **Add Claude API key** in the tray. The key appears under Claude with its own status and estimated daily spend. It starts off. Enter a daily limit in USD and confirm paid use to enable it. This permission covers existing and new conversations. A long conversation can be expensive to send again. Each new request tries subscriptions first. Sessions pinned to an account and sessions in `strict` mode cannot switch to a paid key.

Keys for the same Anthropic organization share daily and lifetime limits within one quota-baton data directory. Each separate `QB_HOME` has its own budget. The lowest configured limit wins, including limits on disabled keys. quota-baton reserves the estimated maximum cost before sending a request. It may decline a request even when some budget remains. Choose the key in the tray to stop new paid requests immediately.

**Check funding in the [Claude Console](https://platform.claude.com/spending/billing).** quota-baton cannot tell which balance paid for a request. [Subscriber API credits](https://platform.claude.com/docs/en/about-claude/api-credits-for-subscribers) exclude Claude Code. Purchased funds or automatic reload may be used. A blocked key in the tray means quota-baton has stopped sending paid requests. The key may still work in other apps. The estimate can differ from your invoice. Requests sent directly by other apps are outside quota-baton’s spending limits and estimates. See the [Windows guide](user-guide.md#claude-api-키) for limits and recovery.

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
  <source media="(prefers-color-scheme: dark)" srcset="assets/ui-confirm-dark.png">
  <img alt="Confirmation identifies the account, limits, expiry and consent required to spend one reset credit." src="assets/ui-confirm.png" width="440">
</picture>

### Use one before it expires

Automatic use is **off by default**. In the tray, open **Settings**, then **Automatic reset credit use**. Select an account and **Set up automatic use**. Type the confirmation phrase and click **Enable for this account**. This authorization also applies to future reset credits on that account.

<img alt="Automatic reset credit settings with account status, setup, history and Stop all." src="assets/ui-automatic.png" width="670">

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

The core sends requests to the same provider. On Windows, Claude Code can also use a paid Anthropic API key if you explicitly enable fallback. The client and admin endpoints use separate credentials and listen on `127.0.0.1` at ports `10200` and `10201`, respectively.

Windows protects saved OAuth tokens with DPAPI for the current user. Programs running as that user may still access them. `QB_HOME` overrides the data directory.

The [headless Linux service](linux.md) on Ubuntu 24.04+ uses a master key supplied through systemd credentials. The guide covers browserless login, per-container access and upgrades with `serve --takeover`.

## Documentation and development

[Product intent](product-intent.md) · [Documentation map](README.md) · [Architecture](architecture.md) · [Behaviour contract](contract.md) · [Decision log](decisions.md) · [한국어 사용법](user-guide.md)

Use a separate `QB_HOME` for development. Check the workspace from the repository root.

```powershell
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
```

<details>
<summary>TODO — Recheck Codex billing controls</summary>

When reviewing [Codex CLI releases](https://github.com/openai/codex/releases) or billing changes, check these controls separately.

- [ ] **Subscription-only requests.** Verify that any new server-side block protects existing credits even when concurrent requests cross the limit. Use the full subscription allowance where this protection has been verified. Retain the 1% buffer elsewhere.
- [ ] **Automatic reload.** Check whether the [Codex account API](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/codex-backend-openapi-models/src/models/credit_status_details.rs#L14-L40) can read or change this setting. Show only confirmed status and require consent for changes. Verify protection of existing credits independently.

</details>

## License

Available under either the [MIT](../LICENSE-MIT) or [Apache-2.0](../LICENSE-APACHE) license. The vendored `vendor/tungstenite` retains its own license.
