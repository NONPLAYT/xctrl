# xctrl

An Xray control plane for a NixOS fleet. One binary, three roles: `agent` on every node (drives xray over gRPC), `serve` on one host (quota enforcement and subscriptions) and management subcommands. Nix owns the config; xctrl keeps only what Nix cannot know.

## Architecture

| Module | Responsibility |
| ------ | -------------- |
| `config` | The read-only config from `/run/secrets/xctrl.json`, rendered by the operator's flake. |
| `agent` | Per node: user sync and traffic collection over xray's gRPC API. |
| `xray` | The xray gRPC client; `.proto` files in `proto/`, compiled by `build.rs`. |
| `controller`, `state`, `quota` | Summing traffic across nodes, the billing period, who is cut off or expired. |
| `serve`, `remote` | The HTTP side: subscriptions, the dashboard, calls to remote agents. |
| `subgen`, `detect` | Subscription documents per client format, picked by User-Agent. |
| `stats` | Observability only: traffic history and subscription fetches. |
| `cli` | Management subcommands. |

- Nix owns the config: no code path writes config, changes the roster or runs a setup wizard.
- No database. The only files are in `/var/lib/xctrl`: bytes spent, who is cut off, when the period rolled over.
- A new protocol is a config change (`Link`), except the account type in `xray::Credential`.

## Commands

```bash
nix develop                        # toolchain and protoc (or set PROTOC)
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
```

There is no CI: `cargo test` and a clean clippy are the check before calling anything done.

## Working on Tasks

- If the message is a question, investigate and answer only. Edit files only when asked to fix or implement.
- Stay within the scope of the request. Mention related problems you notice instead of fixing them.
- Fix the cause, not the symptom. No special-case constants or hardcoded lists to make one case work.
- When a change can't be verified without running the app, say so.
- Trust the user's reports about what they observed in the running app.
- Don't edit `CLAUDE.md` or `AGENTS.md` unless asked. Decisions, plans and progress don't belong in them.

## Code Guidelines

### Comments

- NO file-header banners and NO divider comments (`// --- helpers ---`).
- Avoid inline comments. Add one only where the code is genuinely non-obvious: a footgun, a wire-format quirk, a reason a thing is done backwards. One line, two at most.
- Why a thing is done this way, or the trap it avoids, is that one short comment at the code, not a paragraph and not an entry here.
- Doc comments on public items are fine; keep them to a sentence.

### Style

- rustfmt is the source of truth — never hand-format against it.
- Public repository: never commit anything resembling a real uuid, token, fqdn or reality key, in tests or docs. Tests use obvious fakes.

### User-facing strings

English.

### Testing

Tests live next to the code in `#[cfg(test)]` modules. One test per real trap, not one per function.

## Bash Guidelines

- Don't pipe output through `head`/`tail`/`less` to truncate — use tool-native flags (`git log -n 10`, `cargo clippy --message-format=short`). Read the full output.
- Don't create scratch files (scripts, notes) unless asked.
- When given failures, just fix them — don't argue about who introduced them.
