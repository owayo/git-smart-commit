# 設定

git-sc が読む設定を、プロバイダーのフォールバックチェーンから任意の連携機能まで、すべてまとめています。設定ファイルが無くても git-sc は動きます。短い設定例は [README](../README.ja.md#設定) にあります。

## 初期設定

`git-sc init` で設定ファイルを初期化するか、`~/.config/git-sc/config.toml` を手動で作成します:

```bash
git-sc init
```

これにより、既定値を書き込んだ設定ファイルが `~/.config/git-sc/config.toml` に作成されます。

既存の設定を上書きするには `--force` を使用します:

```bash
git-sc init --force
```

## 階層的設定

git-sc の設定は階層構造になっており、プロジェクト単位で上書きできます:

| ファイル | スコープ | 説明 |
|---------|---------|------|
| `~/.config/git-sc/config.toml` | グローバル | ユーザー全体の既定の設定 |
| `.git-sc` | プロジェクト | リポジトリ固有の上書き設定（リポジトリルートに配置） |

プロジェクト設定はグローバル設定を上書きします。プロジェクト設定に書かれていないフィールドは、グローバル設定の値を引き継ぎます。そのため、上書きしたいフィールドだけを書けば足ります。`[models]` セクションも、一部のキーだけを書けます。ただし、次の項目は扱いが違います。

- グローバルの `prefix_rules` がリモート URL に一致するリポジトリでは、`.git-sc` の `prefix_type` は使われません。形式を変えるには、`.git-sc` にも `prefix_rules` を書いてください（グローバルの一覧と置き換わります）。
- `providers`・`prefix_rules`・`prefix_scripts` の空の配列は、未指定として扱います。グローバル設定の値は消せません。
- `[api_keys]` と `api_keys_file` は、グローバル設定だけに書けます。`.git-sc` に書くと、エラーで停止します。

構文や値の型に誤りがある場合と、`ai_usage.window` の値が不正な場合は、そのファイル全体を無視します。このとき、ファイルのパスと、取得できれば行・列を標準エラー出力に警告します。設定値とパーサーの診断本文は、認証情報を含む場合があるため表示しません。グローバル設定を無視したときは既定値を、プロジェクト設定を無視したときはグローバル設定を使います。設定ファイル自体は書き換えません。

次の値の誤りは、その設定だけに影響します。

- `prefix_type`: 書かれた値と有効な値を警告し、その設定を使いません。
- `providers` のプロバイダー名: `--quiet` でも警告し、そのステップを飛ばします。使える名前が 1 つも残らなければ、既定のチェーンを使います。
- `dev_log.content`: 警告せず、`metadata` として扱います。
- `codex_reasoning_effort`: 値を確かめずに Codex へ渡します。

設定ファイルがあるのに読めない場合（リンク切れや権限なし）は、既定値では動かさず、エラーで停止します。

## 設定例

```toml
# AIプロバイダーの優先順位
# "antigravity" は旧 Gemini CLI の後継 (`agy`)。"gemini" と書いても後方互換のため同じプロバイダーとして扱う
providers = ["opencode", "grok", "antigravity", "codex", "claude", "apple-intelligence"]

# コミットメッセージの言語
language = "Japanese"

# コミットプレフィックス形式（オプション）
# 値: conventional, bracket, colon, emoji, plain, none
prefix_type = "conventional"

# コミット後に自動プッシュ（オプション）
auto_push = true

# Codex 呼び出し時に `-c model_reasoning_effort=<値>` として渡す推論深度
# 値: "low"（デフォルト）/ "medium" / "high" / "xhigh" / "" (codex 既定動作を使う場合は空文字列)
codex_reasoning_effort = "low"

# プロバイダークールダウン（分）
provider_cooldown_minutes = 60

# プロバイダータイムアウト（秒）
provider_timeout_seconds = 60

# モデル設定
# Antigravity のモデル名は `agy models` で確認できます。表示名と slug の両方に対応します。
# 空文字列なら --model を省略します。旧キー gemini も使えます。
# Grok CLI は `-m` に対応。`grok models` が返す ID をそのまま指定します。
# 空文字列なら `-m` を省略し grok 自身の既定モデルに委ねます。
[models]
antigravity = "gemini-4-hydrogen-low"
codex = "gpt-5.6-luna"
claude = "haiku"
opencode = "opencode/big-pickle"
grok = ""
```

`providers`・`prefix_type`・`auto_push` などのトップレベルのキーは、最初の `[テーブル]` より上に書いてください。TOML では、`[models]` の後ろに書いたキーはそのテーブルのものになるため、警告なしで無視されます。

## 設定オプション

| オプション | 説明 | 既定値 |
|-----------|------|-----------|
| `providers` | プロバイダーのフォールバックチェーン。各要素はプロバイダー名の文字列、または `model` や `env` などをステップごとに指定するテーブル（下記「応用: プロバイダーフォールバックチェーン」を参照。`antigravity` を推奨、`gemini` も後方互換で受理） | `["opencode", "grok", "antigravity", "codex", "claude", "apple-intelligence"]`（`apple-intelligence` は `apple-ai` 機能付きでビルドした macOS 版のみ） |
| `language` | コミットメッセージの言語。空白だけの値は未指定として扱う | `"Japanese"` |
| `prefix_type` | コミットプレフィックス形式 | 自動検出 |
| `auto_push` | コミット後に自動プッシュ | `false` |
| `codex_reasoning_effort` | Codex の `-c model_reasoning_effort` に渡す値（`low`、`medium`、`high`、`xhigh`、または空文字列で省略） | `"low"` |
| `models.*` | 各プロバイダーのモデル | 設定例を参照 |
| `provider_cooldown_minutes` | 失敗したプロバイダーのクールダウン。極端に大きい値は実質無期限として扱う | `60` |
| `provider_timeout_seconds` | プロバイダー呼び出しごとの期限。プロンプトの送信と応答の受信を含む。`0` は無制限ではなく、どの呼び出しもすぐに失敗する | `60` |
| `prefix_rules` | URL ベースのプレフィックス形式 | `[]` |
| `prefix_scripts` | 外部プレフィックススクリプト | `[]` |
| `ai_usage` | `ai-usage` CLI による残量ゲート（「残量ゲート」を参照） | 無効 |
| `dev_log` | 開発者向け生成ログ（グローバル設定のみ。「開発者向け生成ログ」を参照） | 無効 |

`[models]` を省略すると上記の同梱モデルを使います。値を `""` にするとその CLI の既定モデルを使います。CLI が指定モデルを認識できない場合や、そのモデルの提供が終了している場合は、同じアカウントで同梱モデル、CLI の既定モデルの順に試します。認証エラーやクォータ超過では次のプロバイダーに進みます。

プロバイダーを並び替える前に、クールダウン状態に残っている旧エイリアスを正規化します。そのため、`gemini` / `agy` のクールダウンは `antigravity` に、旧 `apple-ai` / `apple_intelligence` のキーは `apple-intelligence` に、引き続き適用されます。`--debug` 付きで実行すると、設定の `providers` に旧 `gemini` エイリアスが残っている場合は、「`antigravity` に正規化される」という注意が 1 回だけ表示されます。

クールダウンの状態は全リポジトリで共有します（`~/.config/git-sc/.providers-state`）。一方、`provider_cooldown_minutes` はプロジェクトごとに変えられます。ステップの優先度を下げるかどうかは、実行ごとにそのリポジトリの値で判定します。あるリポジトリでの失敗が、ほかのリポジトリの使う記録を消すことはありません。そのため、短いクールダウン（無効にする `0` を含む）を設定したプロジェクトがあっても、ほかのリポジトリのクールダウンは解除されません。CLI が正常終了したのに空だった応答と、文の途中で切れた応答は、1 回限りの生成の失敗として扱い、そのステップをクールダウンに入れません。空の応答なら次のステップへ進み、途中で切れた件名なら同じステップで 1 回だけ生成し直してから次へ進みます。

## API プロバイダー

`openai-api` は OpenAI Responses API、`claude-api` は Anthropic Messages API に HTTPS で接続します。`git-sc -n -p openai-api` や `git-sc -n -p claude-api` で、ステージ済みの変更からメッセージを生成してプレビューできます。

| プロバイダー | API キーの設定名 | 設定が空のときに使う環境変数 | モデル設定と既定モデル | effort 設定 |
|---|---|---|---|---|
| `openai-api` | `api_keys.openai` | `OPENAI_API_KEY` | `models.openai_api`（`gpt-6-luna`） | `openai_api_effort` |
| `claude-api` | `api_keys.claude` | `ANTHROPIC_API_KEY` | `models.claude_api`（`claude-haiku-5-5`） | `claude_api_effort` |

次の例を `~/.config/git-sc/config.toml` に設定すると、OpenAI API を先に試し、失敗したら Claude API に進みます。`git-sc init` で作ったファイルには、`providers`、2 つの effort、`[models]` がすでに書かれています。例を書き足さず、元の値を書き換えてください。同じキーが 2 つあると構文エラーになり、git-sc はファイル全体を無視して、OpenCode から始まる既定のチェーンで動きます。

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

- API キーはユーザーのグローバル設定に書きます。キーを直接書く場合は macOS や Linux で `chmod 600 ~/.config/git-sc/config.toml` を実行し、ファイルへのアクセスを本人に限定できます。
- API のステップで使える設定は `provider`、`model`、`effort`、`name` です。グローバル設定と環境変数のどちらにもキーがなければ、そのステップはスキップします。
- `OPENAI_BASE_URL` や `ANTHROPIC_BASE_URL` が独自のゲートウェイを指す場合、その API ステップは送信前に失敗します。公式 API を使う場合は、該当する変数を解除するか公式のベース URL を設定してください。
- 同じ環境で Claude Code を起動すると、Claude Code も `ANTHROPIC_API_KEY` を引き継ぎ、API 課金で動作する場合があります。[Claude Code の認証](https://code.claude.com/docs/en/authentication)
- `providers` に `{ provider = "claude-api", model = "claude-haiku-5-5", effort = "medium" }` と書くと、そのステップのモデルと effort を上書きできます。`-p` でプロバイダーを選択した場合は、上の表にあるプロバイダー別の設定を使います。
- effort を省略するか `""` を指定すると、モデル側の既定値を使います。利用可能な値はモデルごとに異なります。[OpenAI モデル一覧](https://developers.openai.com/api/docs/models)、[Claude の effort](https://platform.claude.com/docs/en/build-with-claude/effort)
- 差分を含むプロンプトは、選択した API に送信されます。API の利用料金とデータの取り扱いには、各サービスの契約が適用されます。

### API キーを別のファイルに置く

`config.toml` を Git で管理している場合は、Git 管理外の `.env` ファイルにキーを保存し、グローバル設定のトップレベルにパスを書きます。

```toml
api_keys_file = "~/.local/share/git-sc/.env"
```

キーはグローバル設定の `[api_keys]`、`api_keys_file`、環境変数の順に探します。相対パスは `config.toml` のあるディレクトリが基準です。

指定したファイルは名前や拡張子にかかわらず dotenv 形式で読み込みます。使用する項目は `OPENAI_API_KEY` と `ANTHROPIC_API_KEY` です。

`OPENAI_BASE_URL` や `ANTHROPIC_BASE_URL` がファイル内で独自のゲートウェイを指す場合、対応するキーは読み飛ばします。

```dotenv
OPENAI_API_KEY="your-openai-api-key"
ANTHROPIC_API_KEY="your-anthropic-api-key"
```

## 応用: プロバイダーフォールバックチェーン（モデル/アカウント/コマンド）

`providers` の各要素は、プロバイダー名のみの文字列に加えて、`model` / `command` / `env` を持つテーブルでも書けます。テーブルを使うと、同じプロバイダーをモデルやアカウントを変えて何度も並べたフォールバックチェーンを組めます。1 つのプロバイダーがモデル系統ごと、またはアカウントや契約ごとにクォータを分けている場合に役立ちます。

```toml
providers = [
  # 同じプロバイダー・別アカウント(env で CODEX_HOME / CLAUDE_CONFIG_DIR を切替)
  { provider = "codex", model = "gpt-5.6-luna", env = { CODEX_HOME = "~/.codex" } },       # アカウント1
  { provider = "codex", model = "gpt-5.6-luna", env = { CODEX_HOME = "~/.codex-work" } },  # アカウント2
  # 同じプロバイダー・別モデル系統(クォータが別)
  { provider = "antigravity", model = "gemini-4-hydrogen-low" },
  { provider = "antigravity", model = "<agy models で確認した別のモデル>" },
  # 従来どおり文字列(プロバイダー名のみ)も使えます
  "claude",
]
```

ステップごとのフィールド:

| フィールド | 説明 |
|------------|------|
| `provider` | 必須。呼び出し方を決めるプロバイダーの種類（`codex` / `antigravity` / `claude` / `opencode` / `grok` / `apple-intelligence` / `openai-api` / `claude-api`。`gemini` / `agy` はエイリアス）。 |
| `model` | 任意。このステップのモデル。省略時は `[models].<provider>`、それもなければ各 CLI の既定モデルを使う。 |
| `effort` | 任意。`openai-api` と `claude-api` の推論の深さ。ほかのプロバイダーでは無視する。Codex の値はトップレベルの `codex_reasoning_effort` で指定する。 |
| `command` | 任意。プロバイダー既定のバイナリの代わりに実行するバイナリ（と固定引数）。ラッパースクリプトなど。`~` は展開される。Codex の `--disable hooks` などの標準引数は引き続き付与される。 |
| `env` | 任意。このステップの起動時に `Command::env()` で明示的に設定する環境変数。値の `~` は展開され、キーは POSIX の変数名でなければならない。動的ローダーやインタープリターの事前ロード系のキー（`LD_PRELOAD`、`DYLD_INSERT_LIBRARIES`、`NODE_OPTIONS`、`PYTHONPATH` など）は、プロジェクト側の `.git-sc` からのコード注入を防ぐため、大文字小文字を区別せずに設定エラーとして拒否する。 |
| `name` | 任意。クールダウンキーとログ表示に使う識別子。省略時は `provider` + `model` + `env` + `command` の組み合わせから決まった規則で導出する。 |
| `ai_usage_profile`、`ai_usage_group` | 任意。このステップが使う `ai-usage` のアカウント（「残量ゲート」を参照）。 |

**アカウントの切り替え（推奨: `env`）。** Codex と Claude Code は、`CODEX_HOME` / `CLAUDE_CONFIG_DIR` を見て使うアカウントと認証情報を決めます。これらをステップごとに `env` で設定すると、クォータが別々のアカウントをまたいでフォールバックできます。git-sc は `Command::env()` で明示的に上書きするので、git-sc を起動したシェルで `CODEX_HOME` / `CLAUDE_CONFIG_DIR` が export されていても、起動される CLI はその影響を受けません。`command` でラッパースクリプトを使う方法もありますが、`env` のほうが明示的で、`--debug` にはキーを表示します。認証情報を含みうる値は伏せます。AI プロンプトは全文を表示し、ステージした差分が含まれる場合があります。

**独立したクールダウン。** クールダウンキーには `provider` + `model` + `env`（と `command`、または明示した `name`）が含まれるため、ステップごとに独立して優先度が下がります。`codex` のアカウント 1 がレート制限に達しても、`codex` のアカウント 2 や、別モデルの `antigravity` は引き続き使えます。

複数のリポジトリで同時に実行しても、共有するクールダウン状態にそれぞれの失敗記録が残ります。

## prefix_type の値

| 値 | 例 | 説明 |
|----|-----|------|
| `conventional` | `feat: add new feature` | Conventional Commits 形式 |
| `bracket` | `[Add] new feature` | ブラケット形式 |
| `colon` | `Add: new feature` | シンプルなコロン形式 |
| `emoji` | `✨ add new feature` | 絵文字形式 |
| `plain` | `Add new feature` | プレフィックスなし |
| `none` | `Add new feature` | プレフィックスなし（`plain` と同じ） |

`conventional` を指定すると、git-sc は件名の先頭に英語の種別とコロン、空白があるかを確認します。スコープと破壊的変更を示す `!` も使えます。種別の翻訳や欠落を検出すると、同じモデルで一度だけ再生成します。再び失敗すると次のステップに進みます。履歴からの自動判定では種別を必須にしません。

## プレフィックスルール

リモート `origin` の URL でコミット形式を指定:

```toml
[[prefix_rules]]
url_pattern = "github\\.com[:/]myorg/"
prefix_type = "conventional"  # conventional, bracket, colon, emoji, plain, none
```

一致したルールの `prefix_type` には、上記の有効な値を書く必要があります。値が無効なルールは警告を出してスキップされ、後続のプレフィックスルール、設定済みの `prefix_type`、自動判定の順に判定が続きます。

## プレフィックススクリプト

外部スクリプトでカスタムプレフィックスを生成:

```toml
[[prefix_scripts]]
url_pattern = "^https://gitlab\\.example\\.com/"
script = "/path/to/prefix-generate.py"
```

スクリプトには、1 つ目の引数にリモート `origin` の URL を、2 つ目の引数にブランチ名を渡します。`origin` が無いときと、detached HEAD のときは実行しません。`script` の先頭の `~` は展開します。

プレフィックススクリプトが有効な `prefix_type` の名前（`conventional`、`bracket`、`emoji` など）を返した場合、その出力はプレフィックスの文字列としてではなく、その `prefix_type` を指定したものとして扱われます。そのため、ブランチ名やリモート URL に応じて、スクリプトでコミット形式を切り替えられます。

プレフィックスの文字列をそのまま返すと、その文字列が種別の代わりに付きます。たとえば `JIRA-1 ` を返すと、件名は `feat:` の付かない `JIRA-1 ログイン機能を追加` になります。取り除くのは、`echo` などの一般的なスクリプト出力に含まれる末尾の改行（`\n` / `\r\n`）だけです。意図して付けた末尾のスペースは残ります。

プレフィックススクリプトが空の出力を返した場合（終了コード `0` で標準出力なし）、git-sc は生成したメッセージをそのまま使います。ただし先頭が Conventional Commits の type プレフィックス（例: `feat:`、`fix(scope):`、`feat!:`）の場合に限り、そのプレフィックスを取り除きます。

プレフィックススクリプトが終了コード `1` で終了した場合、git-sc はプレフィックスを付けず、AI が生成したメッセージをそのまま使います。

スクリプトを起動できない場合と、0 と 1 以外の終了コードで終わった場合は、実行の失敗として扱います。このときは、次に一致するプレフィックススクリプト、プレフィックスルール、設定済みの `prefix_type`、自動判定の順にフォールバックします。スクリプトのパスと失敗の理由は、`--quiet` や `--generate-for` のときも標準エラー出力に警告として表示します。

プロジェクトの `.git-sc` に書いた相対パスの `script` は Git リポジトリのルートから解決され、スクリプトの作業ディレクトリも Git のルートになります。

```bash
#!/bin/bash
# 例: "conventional" を返すと Conventional Commits 形式が適用される
echo "conventional"
```

## 自動プッシュ

設定ファイルで自動プッシュを有効にできます:

```toml
# ~/.config/git-sc/config.toml または .git-sc に記述
auto_push = true
```

有効にすると、`git-sc` はコミットまたは squash 成功後に、オプションなしの `git push` を実行します。`--amend` と `--reword` の後には実行しません。

push に失敗すると、コミットを残したまま終了コード 1 で終わります。たとえば、upstream の無いブランチ（`push.autoSetupRemote` を設定していない場合）と、push 済みのコミットを `--squash` でまとめた後は失敗します。後者では、結果を確かめてから、自分で `git push --force-with-lease` を実行してください。

## 残量ゲート（`ai-usage` 連携）

`ai-usage` CLI がインストールされている場合、残量が尽きかけているアカウントのプロバイダーを、呼び出す前にフォールバックチェーンから外せます。既定では無効です。

```toml
[ai_usage]
enabled = true
command = ["ai-usage", "--json"]  # 省略可（実行ファイルのパスの `~` は展開されます）
threshold_percent = 95            # この使用率以上のステップを除外する
window = "nearest"                # weekly / five_hour / nearest (両者のうち高い方)
timeout_seconds = 10
```

git-sc は起動時にこのコマンドを 1 回だけ実行し、フォールバックチェーンの各ステップを対応するアカウントの使用率と照合します。`threshold_percent` 以上のステップは **その実行に限り** チェーンから外れます（プロバイダーのクールダウン状態には影響しません）。

各ステップがどのアカウントに属するかは、次のフィールドで指定できます。

```toml
[[providers]]
provider = "codex"
ai_usage_profile = "Work"          # ai-usage の `profile` と完全一致 (大文字小文字を区別)
env = { CODEX_HOME = "~/.codex-work" }

[[providers]]
provider = "antigravity"
ai_usage_group = "Claude&GPT"      # `group_label` と一致 (大文字小文字を区別しない)
```

`[[providers]]` は、`providers = [...]` の別の書き方です。1 つのファイルでは、どちらか一方だけを使ってください。両方あると構文エラーになり、ファイル全体が無視されます。

`ai_usage_group` があるのは、1 つのアカウントの枠がモデル系統ごとに分かれている場合があるためです。Antigravity は `Gemini` と `Claude&GPT` という別々の枠を報告し、それぞれ独立に消費されます。`ai_usage_profile` を指定しない場合、git-sc はそのプロバイダーで最も使用率の低いアカウントを基準に判定します。ただしこれは **判定にしか影響しません**。ステップが実際にどのアカウントで動くかは `env` が決めるため、判定と実行を一致させたい場合は `ai_usage_profile` と `env` の両方を指定してください。

失敗時の扱いは意図的に非対称です。コマンドを実行できない・タイムアウトする・出力を解釈できない場合は、チェーンをそのままにしてコミットを続行します（補助ツールの不調でコミットを止めてはならないため）。一方、使用率の取得に成功したうえで **すべてのステップ** が閾値超過だった場合は、既定のチェーンへフォールバックせずエラーで停止します。フォールバックすると、ゲートが今しがた除外したプロバイダーをそのまま呼ぶことになるためです。

プロジェクトの `.git-sc` からはフィールド単位で上書きできます。書かなかったフィールドはグローバル設定の値がそのまま残ります。

## 開発者向け生成ログ

どのプロンプトを渡して何が返ってきたかを記録します。プロンプトを変更したときの効果を、印象ではなく実データで比較するためのものです。既定では無効です。

```toml
# ~/.config/git-sc/config.toml のみ有効（プロジェクトの .git-sc からは有効化できません）
[dev_log]
enabled = true
content = "metadata"   # metadata | full
retention_days = 14
max_total_mb = 500
# dir = "~/git-sc-logs"  # 既定は "logs"。相対パスは ~/.config/git-sc が基準
```

1 回の実行につき 1 つの JSON ファイルを `~/.config/git-sc/logs/YYYY-MM-DD/` に書き出します。記録する内容は、プロンプトのハッシュと差分の統計、各プロバイダーの試行、実行の結末です。試行ごとに整形前の生応答・モデル・所要時間・品質判定と、採用/引き直し/フォールバックのどれだったかを残し、結末にはコミットした場合のハッシュも含めます。実行ごとに別のファイルに書くので、`git-sc` を同時に走らせても記録が混ざりません。また、一時ファイルに書き切ってから rename して公開するため、書きかけのファイルが完成品として解析対象に紛れ込むこともありません。

ステージング失敗など、プロンプト作成前の失敗も `result.status = "failed"`、`result.error` にエラー、`prompt = null` として記録します。変更がない場合の `--all` やリポジトリ外での起動など、生成せず正常にスキップした実行は記録しません。ログ収集は設定読み込み後に始まるため、設定読み込み自体のエラーは記録対象外です。

実行の結末は `result.status` に記録します。値は `committed`、`dry-run`、`declined`（確認で拒否した）、`skipped`、`generated`（`--generate-for`）、`failed` のいずれかです。`skipped` は、メッセージを生成したものの、コミットの直前にはステージ済みの変更が無くなっていて見送った実行です（フックで動いた別の git-sc が先にコミットした場合など）。`result.commit_hash` は書き込んだコミットのハッシュです。古いコミットを `--reword` した場合も、記録するのは書き換えたそのコミットです。

ファイル群は、そのまま JSONL に流し込んで解析できます:

```bash
find ~/.config/git-sc/logs -name '*.json' | sort | xargs jq -c .

# 例: プロバイダーごとに壊れた件名が出た回数を数える
find ~/.config/git-sc/logs -name '*.json' | xargs jq -r \
  '.attempts[] | select(.findings | length > 0) | "\(.provider)\t\(.findings[0])"' | sort | uniq -c
```

**ログに残る情報**

- 既定の `content = "metadata"` では、プロンプトの統計とハッシュを残し、プロンプト本文とプロバイダーの標準エラー出力は保存しません。`content = "full"` ではプロンプト本文と標準エラー出力の抜粋も保存するため、差分が平文でディスクに残ります。
- どちらの設定でも、生の応答と失敗理由を記録します。Codex の失敗理由を選ぶ際は、標準エラー出力から送信したプロンプトと一致する行を除きます。応答や診断文に含まれる機密情報には注意してください。環境変数の上書きは名前だけを記録します。

ログのファイルは `0600`、新しく作るディレクトリは `0700` です。既存のディレクトリの権限は変更しません。1 日 1 回まで、`retention_days` を過ぎたログを削除し、`max_total_mb` を超えた分を古い順に削除します。書き込みに失敗した場合は警告を出し（`--quiet` では非表示）、コミットを続行します。

グローバル設定専用にしているのは意図的です。clone したリポジトリの `.git-sc` が、ログ出力を有効にしたり、手元のコードの書き出し先を決めたりできてはいけないためです。プロジェクト側の `[dev_log]` は警告を出して無視します。

掃除の対象は、`YYYY-MM-DD` ディレクトリの直下にある `<時刻>-<PID>-<連番>.json` と、古い `.<同じ ID>.tmp` だけです。他のファイルやディレクトリは残します。ログの走査ではシンボリックリンクをたどらず、リンクも削除しません。掃除の時刻を記録する `.cleanup-stamp` は毎回作り直すため、ここにリンクがある場合は参照先を変更せず、リンク自体を通常ファイルに置き換えます。
