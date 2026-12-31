# quota-baton

> [!WARNING]
> **Routing Claude Code through quota-baton risks account suspension.** The proxy stores Claude OAuth tokens, which conflicts with [Anthropic’s credential rules](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use). [Anthropic can suspend access without notice](https://www.anthropic.com/legal/consumer-terms). To avoid this risk, run `claude` directly without a gateway.

**[한국어 사용자 안내서](docs/user-guide.md)** · [English user guide](docs/user-guide.en.md)

**Keep coding in the same conversation.** This local proxy for Codex CLI and Claude Code normally keeps each conversation on one account, preserving its prompt cache. When you hit a limit, it can switch to another of your accounts without changing providers or models.

Install on [Windows](docs/user-guide.en.md#quick-start-windows) or [Linux](docs/linux.md#install)

Double-click the Windows tray icon to open the app. Here, `dana` hit its five-hour limit and `test-harness` continues on `team`.

<a href="docs/assets/ui-overview-light.png?raw=1">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-overview-dark.png">
    <img src="docs/assets/ui-overview-light.png" alt="The Conversations page groups Claude Code and Codex conversations by account. dana has reached its limit, and test-harness has moved to team.">
  </picture>
</a>

Click once to check remaining quota.

<p align="center">
  <a href="docs/assets/ui-flyout-light.png?raw=1"><picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-flyout-dark.png">
    <img width="380" src="docs/assets/ui-flyout-light.png" alt="Windows tray. Each account shows its five-hour and weekly limits on one line each, with remaining quota, a gauge and the reset time.">
  </picture></a>
</p>

**Usage** shows whether your quota is likely to last until reset. For Codex, [Balance](docs/user-guide.en.md#pace-codex-usage) adjusts speed toward a deadline. Boost requests Fast whenever eligible. Both are opt-in. Fast can use more quota.

The chart uses recorded activity with names and dates changed. Other screenshots use sample data.

<a href="docs/assets/ui-usage-light.png?raw=1">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-usage-dark.png">
    <img src="docs/assets/ui-usage-light.png" alt="The Usage page with recorded, anonymized activity: the weekly limits left for Claude and Codex, tokens used in each of the last 24 hours, and a chart for each account with forecasts to the right of Now.">
  </picture>
</a>

<details>
<summary>Compare your accounts</summary>

<a href="docs/assets/ui-accounts-light.png?raw=1">
  <picture>
    <source media="(max-width: 767px) and (prefers-color-scheme: dark)" srcset="docs/assets/ui-accounts-narrow-dark.png">
    <source media="(max-width: 767px)" srcset="docs/assets/ui-accounts-narrow-light.png">
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-accounts-dark.png">
    <img src="docs/assets/ui-accounts-light.png" alt="The Accounts page lists Claude and Codex accounts with the quota left in each five-hour and weekly window. The selected account, team, shows its forecast and its own settings.">
  </picture>
</a>

</details>

<details>
<summary>See why the account switched</summary>

<a href="docs/assets/ui-events-light.png?raw=1">
  <picture>
    <source media="(max-width: 767px) and (prefers-color-scheme: dark)" srcset="docs/assets/ui-recent-dark.png">
    <source media="(max-width: 767px)" srcset="docs/assets/ui-recent-light.png">
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-events-dark.png">
    <img src="docs/assets/ui-events-light.png" alt="The activity log shows when dana ran out of quota and which session moved to team.">
  </picture>
</a>

</details>

<details>
<summary>See the settings</summary>

<a href="docs/assets/ui-settings-light.png?raw=1">
  <picture>
    <source media="(max-width: 767px) and (prefers-color-scheme: dark)" srcset="docs/assets/ui-settings-narrow-dark.png">
    <source media="(max-width: 767px)" srcset="docs/assets/ui-settings-narrow-light.png">
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-settings-dark.png">
    <img src="docs/assets/ui-settings-light.png" alt="The Settings page holds what applies to every account: placing new conversations, language, theme, tray layout and hiding account names, alerts, stopping paid keys and automatic reset credits, and files and version.">
  </picture>
</a>

</details>

- Switching can cost extra tokens, so quota-baton [limits repeat switches](docs/user-guide.en.md#how-repeated-switches-are-limited). Interrupted replies may need a retry.
- [Reserve quota](docs/user-guide.en.md#leave-quota-for-other-work) per account. [Claude API fallback](docs/user-guide.en.md#optional-claude-api-fallback-on-windows) and paid Codex credits are off by default. [Codex can still spend credits](docs/user-guide.en.md#paid-credits-in-codex).

<details>
<summary><strong>For AI agents · Setup and verification</strong></summary>

Copy this prompt into your coding agent.

```text
Help me set up quota-baton. Use the “For AI agents” section in
the local or attached quota-baton README. If unavailable, check
https://raw.githubusercontent.com/MeroZemory/quota-baton/main/README.md
If the section or its linked guide is missing, stop and tell me.
Check my platform and installed clients first. Show me what would
change and wait for my approval before installing anything.
Leave sign-in to me. Keep my current logins and spending settings.
Verify the connection with me and tell me what you could confirm.
```

**Before making changes**

1. Ask which client to connect. Check the OS, CLI and any existing quota-baton installation. If the user only wants a diagnosis, stop after read-only checks. Keep tokens, login URLs, account identifiers and raw command output out of chat.
2. Explain which launchers, startup settings and files would change. If Claude Code is involved, explain the [OAuth restriction](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use) and suspension risk before asking for approval. Offer direct `claude` use without the proxy.
3. Preserve existing sessions and credentials. Setup does not authorize transferring logins, changing reserves, enabling [paid API fallback](docs/user-guide.en.md#optional-claude-api-fallback-on-windows) or [paid credits](docs/user-guide.en.md#paid-credits-in-codex), or spending [reset credits](docs/user-guide.en.md#reset-credits).

**Install only what the user approved**

- **Windows 11 x64.** Follow the [Windows guide](docs/user-guide.en.md#quick-start-windows). Check that `%APPDATA%\npm` exists and is on the user’s `PATH`. For a new Codex setup, check for `codex.cmd` there. For Claude Code, check `claude --version`. Review [install.ps1](install.ps1) before running it. Use [manual installation](docs/user-guide.en.md#manual-installation) if the user wants only one of two detected clients or wants to skip automatic startup. Never pass `-Yes` to skip review.
- **Headless Linux.** Follow the [systemd guide](docs/linux.md). Check the distribution, systemd version, architecture and glibc first. Confirm the service account and who may use the proxy before installing a shared service.

**Verify the result**

On Windows, check `quota-baton status` in a new terminal. If the approved account is missing, have the user sign in locally with `quota-baton accounts login codex` or `quota-baton accounts login claude`. Ask the user to send a short prompt through `codex-qb` or `claude-qb` and check **Conversations** in the app window with **Group by account** selected.

On Linux, use the [service checks](docs/linux.md#install), let the user [sign in](docs/linux.md#log-in-without-a-server-browser) if needed and verify a request from the intended client.

Report whether the service is running and whether a request reached the intended account. If only the service check passed, say that routing is unverified. One successful request doesn’t prove failover. Never exhaust an account to test it.

</details>

[Developer docs](docs/README.md) · [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) · [Third-party notices](THIRD-PARTY-NOTICES.md)
