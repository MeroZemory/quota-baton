# quota-baton

> [!WARNING]
> **Routing Claude Code through quota-baton risks account suspension.** The proxy stores Claude OAuth tokens, which conflicts with [Anthropic’s credential rules](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use). [Anthropic can suspend access without notice](https://www.anthropic.com/legal/consumer-terms). To avoid this risk, run `claude` directly without a gateway.

**[한국어 사용자 안내서](docs/user-guide.md)** · [English user guide](docs/user-guide.en.md)

**Keep coding in the same conversation.** quota-baton is a local proxy for Codex CLI and Claude Code. When one account hits a limit, it can automatically switch to another account you own while keeping the same provider and model.

Install on [Windows](docs/user-guide.en.md#quick-start-windows) or [Linux](docs/linux.md#install) · [Full dashboard](docs/user-guide.en.md#example)

<p align="center">
  <picture>
    <source media="(max-width: 1180px) and (prefers-color-scheme: dark)" srcset="docs/assets/ui-recent-dark.png">
    <source media="(max-width: 1180px)" srcset="docs/assets/ui-recent-light.png">
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-sessions-dark.png">
    <img src="docs/assets/ui-sessions-light.png" alt="Windows dashboard with sample accounts. The Codex session test-harness continues on team after dana reaches its five-hour limit.">
  </picture>
</p>

*Windows dashboard with sample data.* When `dana` hits its five-hour limit, the next request in `test-harness` goes to `team`. Interrupted replies may require a retry.

- Switching accounts can cause prompt cache misses and cost extra tokens. quota-baton [limits repeat switches](docs/user-guide.en.md#how-repeated-switches-are-limited) and spreads new sessions across accounts.
- [Reserve quota](docs/user-guide.en.md#leave-quota-for-other-work) per account for other work.
- [Claude API fallback](docs/user-guide.en.md#optional-claude-api-fallback-on-windows) and paid Codex credits are off by default. [Codex can still spend credits](docs/user-guide.en.md#paid-credits-in-codex).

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

On Windows, check `quota-baton status` in a new terminal. If the approved account is missing, have the user sign in locally with `quota-baton accounts login codex` or `quota-baton accounts login claude`. Ask the user to send a short prompt through `codex-qb` or `claude-qb` and check **Overview** with **Group by account** selected.

On Linux, use the [service checks](docs/linux.md#install), let the user [sign in](docs/linux.md#log-in-without-a-server-browser) if needed and verify a request from the intended client.

Report whether the service is running and whether a request reached the intended account. If only the service check passed, say that routing is unverified. One successful request doesn’t prove failover. Never exhaust an account to test it.

</details>

[Developer docs](docs/README.md) · [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE)
