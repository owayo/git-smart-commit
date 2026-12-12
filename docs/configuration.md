# Configuration

Every setting git-sc reads, from the provider fallback chain to the optional integrations. git-sc works without any configuration file; the [README](../README.md#configuration) has a short example.

## Initial Setup

Initialize configuration with `git-sc init`, or create `~/.config/git-sc/config.toml` manually:

```bash
git-sc init
```

This creates a configuration file with default settings at `~/.config/git-sc/config.toml`.

Use `--force` to overwrite an existing configuration:

```bash
git-sc init --force
```

## Hierarchical Configuration

git-sc supports hierarchical configuration with project-level overrides:

| File | Scope | Description |
|------|-------|-------------|
| `~/.config/git-sc/config.toml` | Global | User-wide default settings |
| `.git-sc` | Project | Repository-specific overrides (in repo root) |

Project settings override global settings. Fields not specified in project config inherit from global config. You can specify only the fields you want to override — partial `[models]` sections are supported.

Syntax errors, wrong value types, and invalid enum values produce a warning on stderr with the file path and, when available, the line and column. Settings and parser messages are omitted because either can contain credentials. Invalid global configuration falls back to defaults; invalid project configuration falls back to global settings. Neither file is rewritten.

## Example Configuration

```toml
# AI provider priority
# "antigravity" is the successor of the legacy Gemini CLI (`agy` command).
# Writing "gemini" instead is still accepted as a backward-compatible alias.
providers = ["opencode", "grok", "antigravity", "codex", "claude", "apple-intelligence"]

# Commit message language
language = "Japanese"

# Commit prefix format (optional)
# Values: conventional, bracket, colon, emoji, plain, none
prefix_type = "conventional"

# Auto-push after commit (optional)
auto_push = true

# Codex reasoning effort passed via `-c model_reasoning_effort=<value>`
# Values: "low" (default), "medium", "high", "xhigh", or "" to omit and use codex default
codex_reasoning_effort = "low"

# Provider cooldown (minutes)
provider_cooldown_minutes = 60

# Provider timeout (seconds) per call
provider_timeout_seconds = 60

# Model configuration
# Use a display name or slug from `agy models`. An empty string omits --model.
# The legacy gemini key is also accepted.
# Grok CLI supports `-m`: pass a model ID from `grok models`.
# An empty string omits `-m` and lets grok pick its own default.
[models]
antigravity = "gemini-4-hydrogen-low"
codex = "gpt-5.6-luna"
claude = "haiku"
opencode = "opencode/big-pickle"
grok = ""
```

## Configuration Options

| Option | Description | Default |
|--------|-------------|---------|
| `providers` | Provider fallback chain — each entry is a provider name string **or** a `{provider, model, effort, command, env, name}` table (see "Advanced: Provider Fallback Chain" below; `antigravity` recommended, `gemini` accepted as an alias) | `["opencode", "grok", "antigravity", "codex", "claude", "apple-intelligence"]` (`apple-intelligence` only on macOS builds with the `apple-ai` feature) |
| `language` | Commit message language | `"Japanese"` |
| `prefix_type` | Commit prefix format | Auto-detect |
| `auto_push` | Auto-push after commit | `false` |
| `codex_reasoning_effort` | Codex `-c model_reasoning_effort` value (`low`, `medium`, `high`, `xhigh`, or `""` to omit) | `"low"` |
| `models.*` | Model for each provider | See config |
| `provider_cooldown_minutes` | Failed provider cooldown; extremely large values are treated as effectively indefinite | `60` |
| `provider_timeout_seconds` | Deadline per provider call, including transfer of the prompt and response | `60` |
| `prefix_rules` | URL-based prefix format | `[]` |
| `prefix_scripts` | External prefix scripts | `[]` |
| `ai_usage` | Residual quota gate via the `ai-usage` CLI (see "Residual Quota Gate") | disabled |
| `dev_log` | Developer generation log (global config only; see "Developer Generation Log") | disabled |

Omitting `[models]` uses the bundled models shown above. Set a value to `""` to use that CLI’s default. When a CLI reports that a named model is unknown or unavailable, git-sc tries the bundled model on the same account, followed by the CLI’s own default. Authentication and quota errors advance to the next provider.

Provider cooldown state normalizes legacy aliases before reordering providers, so `gemini`/`agy` cooldown entries still apply to `antigravity`, and legacy `apple-ai` / `apple_intelligence` entries still apply to `apple-intelligence`. Running with `--debug` also prints a one-time notice when a legacy `gemini` provider alias is found in your config, reminding you that it is normalized to `antigravity`.

Cooldown state is shared by every repository (`~/.config/git-sc/.providers-state`), while `provider_cooldown_minutes` can differ per project. Each run decides whether a step is demoted with its own value, and a failure in one repository never erases records the others rely on, so a project with a short cooldown (or `0` to turn it off) does not reset the cooldowns of other repositories. A response that is empty although the CLI exited successfully, and one cut off mid-sentence, count as a one-off bad generation and do not put the step into cooldown: an empty response moves on to the next step, and a cut-off subject is retried once on the same step before moving on.

## API providers

`openai-api` connects directly to the OpenAI Responses API over HTTPS, and `claude-api` connects to the Anthropic Messages API. Preview a message for staged changes with `git-sc -n -p openai-api` or `git-sc -n -p claude-api`.

| Provider | API key setting | Environment fallback | Model setting and default | Effort setting |
|---|---|---|---|---|
| `openai-api` | `api_keys.openai` | `OPENAI_API_KEY` | `models.openai_api` (`gpt-6-luna`) | `openai_api_effort` |
| `claude-api` | `api_keys.claude` | `ANTHROPIC_API_KEY` | `models.claude_api` (`claude-haiku-5-5`) | `claude_api_effort` |

Add this configuration to `~/.config/git-sc/config.toml` to try the OpenAI API first, then fall back to the Claude API.

```toml
providers = ["openai-api", "claude-api"]
openai_api_effort = "low"
claude_api_effort = "low"

[api_keys]
openai = "your-openai-api-key"
claude = "your-anthropic-api-key"

[models]
openai_api = "gpt-6-luna"
claude_api = "claude-haiku-5-5"
```

- Store API keys in your global configuration. On macOS and Linux, use `chmod 600 ~/.config/git-sc/config.toml` to restrict access to the file.
- API steps support `provider`, `model`, `effort`, and `name`. The chain skips a step if the key is missing from both the global configuration and the environment.
- If `OPENAI_BASE_URL` or `ANTHROPIC_BASE_URL` points to a custom gateway, the corresponding API step fails before sending any data. Use the official base URL or unset the variable to use that step.
- Claude Code inherits `ANTHROPIC_API_KEY` when it runs in the same environment and can use it for API billing. [Claude Code authentication](https://code.claude.com/docs/en/authentication)
- A step such as `{ provider = "claude-api", model = "claude-haiku-5-5", effort = "medium" }` overrides the model and effort for that step. When you select a provider with `-p`, git-sc uses the provider-level settings in the table.
- Omit effort or set it to `""` to use the model's default. Supported values depend on the model. [OpenAI models](https://developers.openai.com/api/docs/models), [Claude effort](https://platform.claude.com/docs/en/build-with-claude/effort)
- The selected API receives the prompt, including the diff. Each service's API billing and data handling terms apply.

### Store API keys in a separate file

If you track `config.toml` in Git, store keys in a `.env` file outside version control. Add its path to the top level of the global configuration.

```toml
api_keys_file = "~/.local/share/git-sc/.env"
```

git-sc reads keys from the global `[api_keys]` table first, then `api_keys_file`, then the environment. Relative paths are resolved from the directory containing `config.toml`.

git-sc parses the file as dotenv regardless of its filename, and reads `OPENAI_API_KEY` and `ANTHROPIC_API_KEY`.

If the file sets `OPENAI_BASE_URL` or `ANTHROPIC_BASE_URL` to a custom gateway, git-sc skips the corresponding key from that file.

```dotenv
OPENAI_API_KEY="your-openai-api-key"
ANTHROPIC_API_KEY="your-anthropic-api-key"
```

## Advanced: Provider Fallback Chain (model / account / command)

Each entry in `providers` can be either a plain string (provider name only) **or** a table that also specifies `model`, `command`, and `env`. This lets you build a fallback chain where the *same* provider appears multiple times with different models or accounts — useful when one provider splits its quota per model family or per account/contract.

```toml
providers = [
  # Same provider, different accounts (switch via env: CODEX_HOME / CLAUDE_CONFIG_DIR).
  { provider = "codex", model = "gpt-5.6-luna", env = { CODEX_HOME = "~/.codex" } },       # account 1
  { provider = "codex", model = "gpt-5.6-luna", env = { CODEX_HOME = "~/.codex-work" } },  # account 2
  # Same provider, different model families (separate quotas).
  { provider = "antigravity", model = "gemini-4-hydrogen-low" },
  { provider = "antigravity", model = "<another ID from agy models>" },
  # A plain string is still accepted (provider name only).
  "claude",
]
```

Per-step fields:

| Field | Description |
|-------|-------------|
| `provider` | Required. Provider type that decides the CLI argument convention (`codex`, `antigravity`, `claude`, `opencode`, `grok`, `apple-intelligence`; `gemini`/`agy` accepted as aliases). |
| `model` | Optional. Model for this step. If omitted, falls back to `[models].<provider>`, then the CLI's own default. |
| `command` | Optional. Executable (and fixed args) to run instead of the provider's default binary — e.g. a wrapper script. `~` is expanded. The provider's standard arguments (`--disable hooks` etc. for codex) are still applied. |
| `env` | Optional. Environment variables set explicitly via `Command::env()` when launching this step. `~` in values is expanded; the key must be a valid POSIX name. Dynamic-loader / interpreter pre-load keys (`LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`, `NODE_OPTIONS`, `PYTHONPATH` etc.) are rejected case-insensitively with a config error to prevent code-injection via project-level `.git-sc`. |
| `name` | Optional. Identifier used for the cooldown key and log label. If omitted, it is derived deterministically from provider + model + env + command. |

**Account switching (recommended: `env`).** Codex and Claude Code pick their account/credentials from `CODEX_HOME` / `CLAUDE_CONFIG_DIR`. Setting these per step via `env` lets you fall back across accounts, each with its own quota. git-sc applies them with an explicit `Command::env()` override, so the launched CLI is **not** affected by whatever `CODEX_HOME` / `CLAUDE_CONFIG_DIR` happens to be exported in the shell that runs git-sc. A wrapper script via `command` works too, but `env` is preferred because it is explicit and its keys are shown in `--debug`; values are hidden because they may contain credentials. The AI prompt is still shown in full and can contain the staged diff.

**Independent cooldown.** The cooldown key includes provider + model + env (+ command, or an explicit `name`), so each step is demoted independently: if `codex` on account 1 hits a rate limit, `codex` on account 2 — and `antigravity` on a different model — stay available.

Concurrent runs preserve each other’s cooldown records in the shared state file.

## prefix_type Values

| Value | Example | Description |
|-------|---------|-------------|
| `conventional` | `feat: add new feature` | Conventional Commits format |
| `bracket` | `[Add] new feature` | Bracket-style prefix |
| `colon` | `Add: new feature` | Simple colon prefix |
| `emoji` | `✨ add new feature` | Emoji prefix |
| `plain` | `Add new feature` | No prefix |
| `none` | `Add new feature` | No prefix (same as `plain`) |

When you select `conventional`, git-sc checks for an English type followed by a colon and a space. A scope and a breaking-change marker (`!`) are optional. If the type is missing or translated, git-sc retries once with the same model, then moves to the next step. Automatic style detection does not require a type.

## Prefix Rules

Specify commit format by remote URL:

```toml
[[prefix_rules]]
url_pattern = "github\\.com[:/]myorg/"
prefix_type = "conventional"  # conventional, bracket, colon, emoji, plain, none
```

`prefix_type` in a matching rule must be one of the valid values above. Invalid matching rules are skipped with a warning, so later prefix rules, configured `prefix_type`, or auto detection can still apply.

## Prefix Scripts

Custom prefix generation via external scripts:

```toml
[[prefix_scripts]]
url_pattern = "^https://gitlab\\.example\\.com/"
script = "/path/to/prefix-generate.py"
```

If a prefix script returns a valid `prefix_type` name (e.g. `conventional`, `bracket`, `emoji`, etc.) instead of a literal prefix string, git-sc interprets it as a Rule mode. This allows scripts to dynamically select the commit format based on branch name or remote URL.

For literal prefix strings, trailing line endings (`\n`/`\r\n`) from common script output such as `echo` are removed, while intentional trailing spaces are preserved.

If a prefix script returns empty output (exit `0` with no text), git-sc keeps the generated message as-is, except it removes a leading Conventional Commit type prefix (for example `feat:`, `fix(scope):`, `feat!:`) when present.

If a prefix script exits with code `1`, git-sc keeps the AI-generated message without adding a prefix. Other non-zero exit codes are treated as script execution failures, so git-sc falls back to the next matching prefix script, prefix rule, configured `prefix_type`, or auto detection.

For project-level `.git-sc`, relative `script` paths are resolved from the Git repository root, and the script runs with the Git root as its working directory.

```bash
#!/bin/bash
# Example: return "conventional" to use Conventional Commits format
echo "conventional"
```

## Auto Push

Enable auto-push in your config file:

```toml
# In ~/.config/git-sc/config.toml or .git-sc
auto_push = true
```

When enabled, `git-sc` will run `git push` after a successful commit or squash.

## Residual Quota Gate (`ai-usage`)

If you have the `ai-usage` CLI installed, git-sc can drop providers whose account is nearly out of quota before spending a call on them. Disabled by default.

```toml
[ai_usage]
enabled = true
command = ["ai-usage", "--json"]  # optional (`~` in the executable path is expanded)
threshold_percent = 95            # skip a step at or above this usage
window = "nearest"                # weekly | five_hour | nearest (the higher of the two)
timeout_seconds = 10
```

git-sc runs the command once at startup and checks each step in the fallback chain against the matching account. Steps at or above `threshold_percent` are removed **for that run only** — the provider cooldown state is untouched.

Each provider step can say which account it belongs to:

```toml
[[providers]]
provider = "codex"
ai_usage_profile = "Work"          # exact, case-sensitive match on the ai-usage `profile`
env = { CODEX_HOME = "~/.codex-work" }

[[providers]]
provider = "antigravity"
ai_usage_group = "Claude&GPT"      # case-insensitive match on `group_label`
```

`ai_usage_group` exists because one account's quota can be split per model family — Antigravity reports separate `Gemini` and `Claude&GPT` pools that run out independently. Without `ai_usage_profile`, git-sc judges the step against the least-used account for that provider; note this only affects the *decision*, since the account a step actually runs as is decided by its `env`. Set both if you want the gate and the execution to agree.

Failure handling is deliberately asymmetric: if the command cannot be run, times out, or returns unparseable output, the chain is left as-is and the commit proceeds, because a broken helper must never block a commit. But if the usage data is read successfully and *every* step is over the threshold, git-sc stops with an error rather than falling back to the default chain — falling back would call the very providers the gate just refused.

A project-level `.git-sc` can override individual fields; anything it does not mention keeps the global value.

## Developer Generation Log

Records what prompt was sent and what came back, so prompt changes can be evaluated against real data instead of guesswork. Disabled by default.

```toml
# ~/.config/git-sc/config.toml only — a project .git-sc cannot enable this
[dev_log]
enabled = true
content = "metadata"   # metadata | full
retention_days = 14
max_total_mb = 500
```

Each run writes one JSON file to `~/.config/git-sc/logs/YYYY-MM-DD/`, containing the prompt digest and diff statistics, every provider attempt (raw response before cleanup, model, duration, quality findings, and whether it was accepted, retried, or fell through), and the outcome — including the commit hash when one was made. Files are written to a temporary name and renamed into place, so concurrent `git-sc` runs never interleave, and partially written records never appear as finished ones.

Failures before prompt construction, such as staging failures, are also recorded with `result.status = "failed"`, the error in `result.error`, and `prompt = null`. Successful runs that skip generation (for example, `--all` with no changes or invocation outside a repository) do not create a log. Logging begins after configuration has loaded, so configuration-loading errors are not recorded.

The outcome is recorded in `result.status`: `committed`, `dry-run`, `declined` (the confirmation was answered no), `skipped`, `generated` (`--generate-for`), or `failed`. `skipped` means a message was generated, but the staged changes were gone by the time of the commit — for example when another git-sc run started by a hook committed them first. `result.commit_hash` is the commit that was written; after `--reword` of an older commit it is that commit, not `HEAD`.

Analyze them by streaming the files into JSONL:

```bash
find ~/.config/git-sc/logs -name '*.json' | sort | xargs jq -c .

# e.g. how often each provider produced a defective subject
find ~/.config/git-sc/logs -name '*.json' | xargs jq -r \
  '.attempts[] | select(.findings | length > 0) | "\(.provider)\t\(.findings[0])"' | sort | uniq -c
```

**Privacy.** `content = "metadata"` (the default) keeps prompt statistics and a digest but not the prompt itself, and drops provider stderr as well — Codex echoes the prompt there, so keeping it would put your diff in the log by another route. `content = "full"` stores the exact prompt, which means your staged diff is written to disk in plain text. Raw provider responses are kept at both levels, since a cleaned-up message alone is not enough to diagnose a bad generation. Environment overrides are recorded by name only, never by value. Logs are created mode `0600` inside `0700` directories, are removed after `retention_days`, and are trimmed oldest-first once they exceed `max_total_mb`. Cleanup runs at most once a day. If a log cannot be written, `git-sc` prints one warning (suppressed under `--quiet`) and commits anyway.

This setting is global-only on purpose: a cloned repository's `.git-sc` must not be able to turn on logging or choose where your code gets written. A project-level `[dev_log]` is ignored with a warning.

Cleanup only considers git-sc record names (`<timestamp>-<pid>-<counter>.json` and stale `.<same-id>.tmp`) directly inside `YYYY-MM-DD` directories. Other files and directories are preserved, and symlinks inside the log directory are not followed or removed.
