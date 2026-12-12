# Provider Notes

How git-sc launches the providers that need special handling, and what changes per platform. Which providers run, in what order, and with which model or account is set in [configuration.md](configuration.md).

## Codex CLI

If Codex reports that Daybreak is unavailable for the selected model, configure the generation step to use standard access. This example applies to Codex CLI versions that list `cli_daybreak` in `codex features list`.

```toml
providers = [{ provider = "codex", command = ["codex", "--disable", "cli_daybreak"] }]
```

Test this configuration with `git-sc -n`. The `-p codex` override replaces the configured step and skips its `command`.

## Claude Code

git-sc requests a single turn and reads the message from Claude's successful JSON result. The default launcher passes a temporary settings file with `disableAllHooks` so a user Stop hook cannot start another turn. When you set a custom `command`, git-sc passes `--safe-mode` to preserve any `--settings` supplied by your wrapper. This mode also skips user customizations such as plugins and project instructions. Managed hooks still apply. Wrappers must forward the arguments and return Claude's JSON on stdout.

## OpenCode

The default model is `opencode/big-pickle`. During its free period, submitted diffs may be used for model improvement. See [OpenCode’s data policy](https://opencode.ai/docs/console/models/#privacy).

If OpenCode reports `Transport: ECONNREFUSED` before returning a message, git-sc retries once with `--standalone` to start a private OpenCode server. If `command` already specifies `--server`, `--attach`, or `--standalone`, git-sc uses the selected connection mode for the entire call.

## Grok CLI

The Grok provider drives the Grok Build TUI (`grok`, xAI). That CLI is a full coding agent — plan mode, cross-session memory, web search, and tool execution are all on by default — so git-sc constrains it to behave as a single-turn pure function:

| Flag | Why |
|------|-----|
| `--output-format plain` | Headless text output instead of the interactive TUI |
| `--sandbox read-only` | Forbids filesystem writes and network, like Codex's sandbox |
| `--no-plan` / `--no-memory` | Blocks plan mode and cross-session memory (both default on) |
| `--disable-web-search` | Cuts web fetch/search |
| `--max-turns 1` | Stops any tool loop after one turn |
| `--verbatim` | Prevents the CLI from rewriting the prompt |
| `--prompt-file <temp file>` | Avoids `ARG_MAX` limits and cmd.exe metacharacter issues for large diffs |

- **Model**: With the default `grok = ""`, git-sc omits `-m` and lets the Grok CLI choose. Set `[models].grok` or the step’s `model` to pass a specific ID with `-m`.
- **Availability**: put `grok` on `PATH`. If it is unavailable, this step is skipped and the chain moves on to the next provider.

## Apple Intelligence

Apple Intelligence provider uses [fm-rs](https://github.com/blacktop/fm-rs) (Rust bindings for Apple's [Foundation Models](https://developer.apple.com/documentation/foundationmodels) framework) for fully on-device inference. No API key or network connection is required.

- **Requirements**: macOS 26 (Tahoe) or later, Apple Silicon, Apple Intelligence enabled in System Settings
- **How it works**: With Apple Intelligence enabled (default on macOS), git-sc calls Foundation Models directly via fm-rs. A `LanguageModelSession` is created with commit-message-specific instructions for each generation. The instructions are built from the resolved prefix type, so `prefix_type = "none"` / `"bracket"` / `"emoji"` and auto-detection from recent commits are respected instead of always forcing Conventional Commits.
- **Context window**. git-sc reads the limit from the on-device model and uses 4096 tokens if the lookup fails. It measures the prompt before generating and, when it does not fit, rebuilds it from a compacted diff that keeps the full list of changed files and truncates the bodies. A warning is printed when this happens, because the resulting message was written from a partial view of the change. If even the compacted prompt does not fit, the run moves on to the next provider instead of failing the commit.
- **Timeout**: bounded by `provider_timeout_seconds` (default 60), the same setting the CLI providers use.
- **Failures**: a failure caused by the prompt itself (context size, safety guardrail, refusal, unsupported language) does not put the provider into cooldown — only failures that mean the model is currently unusable (assets not downloaded, rate limited, timed out) do. Typed failure classification requires building against the macOS 27 SDK or later; on macOS 26 all failures are treated as provider failures.
- **Build**: `cargo build --features apple-ai` (automatic with `make build` / `make install` on macOS). Building on macOS 27 or later additionally enables Foundation Models 27 features (exact token counts, typed errors, per-response token usage); macOS 26 remains supported.
- **Cross-platform**: On Linux/Windows, Apple Intelligence is not available and is automatically skipped

## Platform Notes

On Windows, git-sc launches `agy.exe` directly and passes the multiline prompt as a single `-p` argument. For a custom `command`, specify the path to a native executable.

OpenCode supports executables and npm batch shims on `PATH`. If a Bun launcher fails to locate or start OpenCode, git-sc tries the executable from the same installation first. This avoids opening the session database with an older version elsewhere on `PATH`. An explicit executable path in `command` pins the launcher.
