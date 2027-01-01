# quota-baton user guide

> [!WARNING]
> **Using quota-baton with Claude Code risks account suspension.** quota-baton stores and refreshes Claude OAuth tokens locally and relays requests with them. This conflicts with [Anthropic’s credential rules](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use). Its [Consumer Terms](https://www.anthropic.com/legal/consumer-terms) allow suspension without notice. To avoid the relay, use `claude` directly with no gateway.

**Keep a long coding session going when one account runs out of quota.** quota-baton is a local proxy for Codex CLI and Claude Code. It can send your next request to another of your accounts with the same provider and model. You can keep the conversation open without signing in again.

[Project home](../README.md) · [Install on Windows](#quick-start-windows) · [Set up Linux](linux.md) · [Read the quota bars](#read-the-quota-bars) · [Control spending](#optional-claude-api-fallback-on-windows) · [한국어 사용법](user-guide.md)

## Example

In this example, `dana` has **36% left this week** and **0% left in its five-hour window**. The Codex session `test-harness` continues on `team`. Open **Conversations** in the app window to see which account is handling each one.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/ui-overview-dark.png">
  <img alt="The Conversations page grouped by account. The Codex session test-harness is on team after dana reached its five-hour limit." src="assets/ui-overview-light.png">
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

Send a prompt, then double-click the tray icon. The app window opens. Select **Conversations**. If your session shows the account you just added, the connection works. Repeat the login step to add a second account for switching.

**Want the tray in English?** Choose **설정** at the bottom of the tray, then **English** under **화면 → 언어**. The tray and the app window change at once. The same page has the theme, the tray’s limit layout, alerts and placement for new conversations. By default the tray stacks the five-hour and weekly limits and shows each one on one line: label, remaining, bar and reset time. Choose **Bar below text** under **Text and bar in the tray** to put the text above each bar, or set `limit_text = "above"` under `[tray]` in `config.toml`. Turn on **Hide account names** on the same page before you share a screenshot; the tray, the app window, alerts, `quota-baton accounts list` and `quota-baton status` then show names like `m***r***`. It shows the characters that tell your accounts apart, never more than a third of a name, and falls back to the account ID when that is not enough. A name keeps the same form when accounts are added or removed, so several screenshots reveal no more than one. Sign-in and import screens still show the address, and conversation titles and folder names are not hidden. The installer’s `-Lang en` flag only changes its own prompts.

The notification icon follows the Windows taskbar. It uses a light symbol on a dark taskbar and a dark symbol on a light taskbar, even when you choose a different theme for the app.

### Claude sign-in

Read the [credential rules](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use) before connecting. In the tray, add a Claude account. The app window opens; choose **Copy address** or **Open in browser**. You can also run `quota-baton accounts login claude` from a terminal. Start the CLI with `claude-qb`. Send a prompt and check **Conversations** with **Group by account** selected. You can leave paid API access off.

On a fresh install, `claude-qb` requests a one-hour prompt cache for the main conversation unless you’ve set a cache lifetime yourself. It leaves subagent settings alone. To use the client default, run `quota-baton wire --cache-only --claude-main-cache-ttl default --apply`. See the [cache settings guide in Korean](user-guide.md#claude-qb-주-대화의-1시간-캐시).

### Manual installation

For a manual installation, extract a [Windows release](https://github.com/MeroZemory/quota-baton/releases) or run `cargo build --release --workspace` with Rust 1.93+ and MSVC. Keep `quota-baton.exe`, `quota-baton-tray.exe` and `quota-baton-app.exe` (the app window) in one folder and add it to your `PATH`. Start `quota-baton-tray.exe` to run the core. Preview the command for the clients you use.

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

For **active sessions**, a short wait for a five-hour reset can preserve the prompt cache. A forecast or shared reset alone won’t trigger a switch. **Include existing chats** lets eligible chats move on their next request only when the destination has its own earlier deadline or no shared deadline applies. Switching requires an eligible account and may discard cached input or earlier reasoning state.

The proxy never switches accounts mid-stream. Once it starts sending a response to the CLI, it won’t retry the request on another account. If the CLI stops, you may need to retry in the same conversation.

### Pause an account and check a conversation

The tray opens on **Accounts**, showing the five-hour and weekly balances. You can switch to **Chats** at the top. Reopening the tray brings you back to your accounts. Select the two bars on the account row to pause it. New conversations and the next request in an existing conversation skip that account. Usage checks continue. Use the triangle in the same spot to resume. Both commands also have text labels in the account menu. Pausing alone keeps the row in place across refreshes and reopening the tray while the app runs. If two accounts share a name, check the ID before the name.

To keep existing conversations on the account while declining new ones, choose **Stop accepting new conversations**. Turning the account off also stops usage checks and moves it to **Not used**. Accounts requiring sign-in or missing Claude Code access can also appear there.

Double-click the tray icon, or choose **Open app**, for the app window. It is quota-baton’s own window, not a browser page, and closing it leaves the tray and the core running. **Accounts** compares what every account has left; choose one for its status, reserves, reset credits and sign-in. **Account settings** in the tray’s account menu opens that account directly. **Conversations** shows which account each conversation uses and what it waits for. Search it by name, number, account or model, and choose a conversation for its recent requests and today’s accounts. An account move records an assignment. Check the response in the original conversation before retrying.

### Choose when a session can switch

| Policy | When a session can switch accounts |
|---|---|
| `rebalance` (default) | For recovery, sustained overload or after a long idle period when the original account is too busy or low on quota |
| `recover` | Only when the current account becomes ineligible |
| `strict` | No automatic switch. The request can fail if the account is unavailable |

To keep a long review on its current account while that account remains eligible, get the full root session ID from `quota-baton routing list` and run `quota-baton routing session <id> --mode recover`. Child agents inherit the policy.

In **Conversations**, set a conversation to **Switch** under **At the 5-hour limit** to favor switching. It does not override the policy or guarantee an immediate switch. Claude Code cannot resume automatically.

### How repeated switches are limited

Switching accounts mid-conversation can use up the very quota you hoped to save. If the current account is still usable, quota-baton limits how often it can [switch accounts to balance load](contract.md#c71-session-spreading-and-overload-rebalance-d15).

- **Per provider**, quota-baton allows up to four such switches in ten minutes. It keeps the current account if the input size is unknown or exceeds 8 MiB. It also waits 30 minutes between switches for the same session group. Recovery from an unusable account is exempt from these limits.
- **Per session**, the usual limit is one switch in ten minutes and three per hour. A newly confirmed failure can allow emergency recovery.
- **Across all accounts**, a seventh distinct incident in ten minutes pauses switching for four minutes. Several sessions leaving the same failed account can count as one incident.

**Activity** shows why a session switched accounts and which account took over. The summary in **Accounts** estimates how many extra tokens the new account had to read by comparing uncached input on the next turn with earlier turns. It reports totals for the last hour and day, with a separate count for switches it couldn’t measure. These [estimates of extra input tokens](contract.md#move-protection) can warn about this overhead only after a switch. They cannot cap the total cost of switching several sessions.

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

This example shows 24 hours of recorded use of four accounts. We replaced the account names and shifted all times by the same amount. The measured values are unchanged. Output tokens were not recorded yet at that time, so the token total leaves them out.

In the top two charts, the dashed **Even use** line shows how much quota would remain at a steady rate. **Used** counts the tokens, requests and tool calls that went through quota-baton in the last 24 hours, 7 days or 30 days, by account or by model. In each account chart below, the lines to the left of **Now** show past readings. Dotted lines to the right show forecasts for up to five hours.

Forecasts change with your workload. If two accounts each have 50% left, the app window counts that as one full account. Plans can have different limits, so this total doesn’t tell you how many tokens you have left.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/ui-usage-dark.png">
  <img alt="Recorded, anonymized activity. Usage compares the weekly limits left with even use, shows tokens used per hour, and charts each account’s resets and forecast." src="assets/ui-usage-light.png">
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

In the tray, choose **Settings** and change **Hold back accounts near their weekly limit** under **Placing new conversations**. The default is 90%. Once projected usage reaches that threshold, Quota Baton prefers other accounts for new conversations. Changes take effect on the next placement. A separate threshold applies near reset.

If the only eligible account has 4% left and no reserve, you can still start or resume a conversation on it. To stop assigning requests at a specific remaining percentage, set an account reserve. Requests already in flight can still use quota.

If a launch or resume fails, check the terminal for each account’s status, available actions and any known reset time in your local time zone. Claude selects an account on the first request.

### Leave quota for other work

In the tray, choose **Account settings** in the account’s menu. Next to the usage left, drag the handle or enter the five-hour or weekly amount to keep, then save. The next routing decision uses the new values. A reserve of 0% turns that limit off.

For file-based configuration, under `[accounts."<account-id>"]` in `config.toml`, set `reserve_5h = 20` to keep 20% of the five-hour allowance or `reserve_7d = 10` to keep 10% of the weekly allowance. Both default to zero.

Hover over **Fixed** or **Flexible**, or focus either option with Tab, to see how it works before you choose.

- **Fixed** stops new requests at the threshold. Choose this to leave quota for someone else. Existing reserves keep this behavior when you upgrade.
- **Flexible** is the default for new reserves in the app. It can use part of the reserve only if doubling the faster of the recent and average rates would still leave more than one percentage point unused at reset. If the estimate is uncertain, the reserve stays in place.
- In both modes, 100% blocks all new requests. In-flight requests, delayed reports and usage outside quota-baton can still reduce the balance. Paid credits have a separate switch.

At the threshold, the account list shows whether the reserve allows new chats, allows only chats already assigned here, or blocks the next request. Open the account to see which limit applies. For example, a flexible five-hour reserve can allow a request while a fixed weekly reserve blocks it. If the reading is missing or stale, check the status again before relying on it.

**Requests in progress** includes connection attempts and retries at the last check. A request already sent can finish after the next one is blocked. The number beside the account name counts recently active conversations.

If a reserve stops a running Codex conversation and no other account can take it, Codex shows "You’ve hit your usage limit" followed by a quota-baton line that names the account, its remaining and reserved percentages and where to lower the reserve (**Keep unused** under Accounts in the quota-baton app).

## Pace Codex usage

Open **Settings → Codex speed control**. Choose a mode, set the local time you want to use your quota by, select the accounts and click **Apply speed control**. The default is **Off**. Accounts you add later stay out until you select them.

New plans have **Allow 3 extra hours if the reset is late** turned on. With a 10 a.m. target, the selected mode and reserve rules can continue until 1 p.m. if a fresh reading confirms the same quota window. Each account stops when it resets. Turn this option off to stop at the target time. Existing plans keep their original end time.

New plans default to **Use reserves**. While the plan is active, new chats and the next turn of existing chats can use the selected accounts’ 5-hour and weekly reserves of 1–99%, whether fixed or flexible. For example, if you have 40% left and a fixed reserve of 40%, that quota becomes available. Choose **Follow account rules** to keep fixed reserves and let the usual pace checks decide when to use flexible reserves.

A 100% block, pauses, service limits and paid credit protection still apply. Access to a reserve does not guarantee Fast. Ending the plan restores the saved rules. Setting a shared deadline or loading an older plan never unlocks reserves on its own.

- **Balance** requests Fast more often as you fall behind. If the gap is large, it requests Fast on every eligible turn. If you’re likely to reach your reserve early, it can request Standard instead. Turn off **Allow slowing CLI Fast to Standard** to keep explicit Fast requests even when you’re ahead of schedule.
- **Boost** requests Fast on every eligible turn. You may run out early. Fast can use more quota, and the provider decides which speed you get.

An earlier planned Codex reset or account deadline ends Balance early. If you chose a reset credit as the account deadline, the target is five minutes before it expires. If the expiry time is unknown, Balance waits for confirmation even if there’s a shared deadline. If changing a planned reset changes the effective deadline, control stops. Reapply the plan to resume. Speed control never spends a reset credit, starts extra requests or moves conversations.

**Global first** temporarily takes priority over a selected account’s speed override. An unexpired override resumes when control ends. Choose **Account first** to keep overrides active. Balance counts measured usage on those accounts toward the total for the same deadline.

If the remaining quota jumps unexpectedly, **Checking reset** shows the last confirmed value. Forecasts for that window and automatic acceleration pause while the reset is unconfirmed. Neither mode automatically speeds up accounts near the effective limit or closed to new chats. Both require paid credit use to be off and a confirmed zero credit balance. Concurrent requests and delayed readings can still take you below the reserve. Check the last request in the app to see what happened. After a core restart, review and reapply the saved plan.

## Temporarily change the speed of one Codex account

Under **Accounts**, select a Codex account and find **Response speed**. Choose **Fast** or **Standard**, check the end time on this PC, then select **Apply speed**. If a future Codex reset is scheduled, its time is filled in for you. Changing the reset later won’t change an end time you’ve saved.

Unless **Global first** takes priority, the override starts with the next request, including in existing conversations. The CLI keeps its own setting and display. To stop early, select the first option (Balance, Boost or Follow CLI) and click **Apply speed**. When the override ends, the active plan applies. Without a plan, each conversation follows its CLI setting.

Fast requires a supported model and can use more quota. This setting leaves account assignment, reserves and paid credit permissions unchanged. If the relay cannot apply the selected speed and blocks a request, clear the override and retry. To follow the CLI, also turn off speed control or remove the account from the plan.

## Plan for a reset

Open **Accounts → Summary → Set planned reset** to enter a local time for Codex or Claude. If an account has an earlier deadline under **Assignment priority**, it takes precedence. For example, a 4 pm shared deadline leaves a 2 pm account deadline in place and brings a 6 pm deadline forward to 4 pm. You can also clear the shared time in Settings.

A shared deadline guides new conversations and any active Balance plan. Setting a deadline alone does not move existing conversations, enable Fast mode or spend a reset credit. On Codex, you can also prioritize an account until five minutes before its earliest eligible credit expires. Automatic use requires separate consent.

In rebalance mode, to let an account take over existing conversations, turn on **Include existing chats** under **Assignment priority** for that account. Its deadline must be earlier than the shared deadline, or there must be no shared deadline. A tie goes to the shared deadline.

If the account is likely to have quota left at the deadline, an eligible conversation can move on its next request. The previous request must have been at most 512 KiB. Resending context can use extra quota. After the assigned conversation count changes, the account waits at least a minute before taking another priority transfer.

When measurements are reliable, quota-baton compares how many input tokens each account can still handle after reserves and current work. The tighter of its five-hour and weekly limits wins. An account already on track to run out early can yield to another one. Without enough observations, quota-baton skips that comparison.

Check **Summary** or **Usage** to see whether all eligible accounts are on track. The multiplier belongs to the account that needs the largest increase. For example, with 60% left, a 20% reserve and four hours to go, you need ten percentage points per hour. If that account is using five points per hour, it needs twice its current pace. Other accounts may already be on track.

The top of the tray shows how many accounts are available for each provider. A planned reset adds a deadline and a pace check for that provider. Hover over the provider for the next account likely to run out, or over a limit bar for the forecast and reserve. If increasing the pace could exhaust a five-hour limit, the tray flags that risk.

Choose **Open app → Accounts → Summary**. Expand the weekly balance to see which accounts count toward it. Open **Pace by account** to compare each account’s current and required rates and estimated finish time. If recent samples are sparse, the app checks the last one or two hours in the same window, then falls back to the average since reset. A missing estimate or a five-hour limit that could interrupt the work prevents an overall multiplier. Reassigning work can change the estimates.

A planned reset is an estimate. The provider might issue a credit instead.

**Accounts** and **Usage** show the recent drop in each limit in percentage points per hour (pp/h). Rates cover at least 10 minutes within the past 30 minutes and disappear six minutes after the last reading. The summary adds up weekly limits and Free 30-day limits separately for Codex and Claude. For example, 6 pp/h on one account and 4 pp/h on another count as 0.1 account limits per hour. The total excludes five-hour limits to avoid double counting. Check the number of active accounts measured alongside the rate.

By default, the core checks eligible active accounts about every five minutes, with longer waits after errors. Under **Usage → Observation gap**, choose a slope or a step at the next reading for dashed lines spanning more than 12 minutes between readings. Hovering inside a gap shows **No reading**. Lines break at resets or conflicting readings.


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

A reset credit restores eligible limits early. It is separate from a paid credit balance. Choose **Check reset credits** in the account menu to preview the effects and expiry without spending one. Even if Codex shows zero, you can check again for newly issued credits. Codex selects the eligible credit that expires first. If Claude offers several, choose one before confirming. Spending a reset credit is irreversible.

**To use one now**, choose **Confirm use…**, verify the account and expiry, then type `I agree` (`동의합니다` in Korean). Pasting is disabled. Click **Use one reset credit**. If the outcome is unclear, refresh the details before trying again.

The ten-minute alert is a reminder. Automatic use checks again five minutes before expiry. If you use the scheduled Codex credit manually on this PC and the provider confirms it, quota-baton cancels that attempt without substituting another credit. Recurring consent stays in effect for future expiries.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/ui-confirm-dark.png">
  <img alt="Confirmation identifies the account, limits, expiry and consent required to spend one reset credit." src="assets/ui-confirm.png" width="440">
</picture>

### Use one before it expires

Automatic use is **off by default**. In the app window, choose the account under **Accounts** and turn on **Use automatically before expiry** under **Reset credits**. Type the confirmation phrase and choose **Turn on for this account**. This authorization also applies to future reset credits on that account.

- **Ten minutes before expiry**, the core records a reminder. It skips the credit if it misses this window. Keep the PC awake and the core running.
- **Five minutes before expiry**, the core rechecks eligibility. At least 5% of an affected limit must be used, and its scheduled reset must come after expiry.
- **Stop all automatic use**, under **Settings → Stop everything**, disables it for every account. Muting alerts does not. Neither cancels a request already sent.

An automatic attempt within an hour of any reset request, even a manual one, is blocked and disables automatic use for all accounts. An automatic attempt with an uncertain outcome also disables automatic use. Check the record in the same place before turning it on again.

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
| `quota-baton accounts training` | Show, for every Claude account, whether Anthropic may train on its conversations. Add an ID and `off`, or `on --yes`, to change it. Use this, or **Privacy** on the account’s page in the app window, instead of `/privacy-settings`, which Claude Code cannot open behind quota-baton |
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

Available under either the [MIT](../LICENSE-MIT) or [Apache-2.0](../LICENSE-APACHE) license. The vendored `vendor/tungstenite` retains its own license. The app window includes components under other licenses; see [third-party notices](../THIRD-PARTY-NOTICES.md).
