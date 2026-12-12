# プロバイダーの注意

特別な扱いが要るプロバイダーを git-sc がどう起動するか、プラットフォームによって何が変わるかをまとめています。どのプロバイダーをどの順に、どのモデルやアカウントで使うかは [configuration.ja.md](configuration.ja.md) で設定します。

## Codex CLI

Codex で選択したモデルが Daybreak では利用できないと表示された場合は、生成用ステップを標準アクセスで実行できます。次の例は `codex features list` に `cli_daybreak` があるバージョンで使用できます。

```toml
providers = [{ provider = "codex", command = ["codex", "--disable", "cli_daybreak"] }]
```

この設定を使うときは `git-sc -n` で試してください。`-p codex` は設定したステップを置き換えるため、ステップの `command` が適用されません。

## Claude Code

git-sc は生成を 1 ターンに制限し、Claude が成功を返した JSON からメッセージを読み取ります。通常は `disableAllHooks` を指定した一時設定ファイルを子プロセスに渡し、利用者の Stop フックによる追加応答を防ぎます。`command` を指定した場合は、ラッパーの `--settings` を引き継ぐために `--safe-mode` を使います。このモードでは利用者のプラグインやプロジェクトの指示も読み込みません。管理者が定めたフックは引き続き適用されます。ラッパーは引数を Claude に渡し、Claude の JSON を標準出力に返してください。

## OpenCode

既定モデルは `opencode/big-pickle` です。無料期間中は送信した差分がモデルの改善に使われる場合があります。[提供元のデータ取り扱い方針](https://opencode.ai/docs/console/models/#privacy)を確認してください。

メッセージを受け取る前に OpenCode が `Transport: ECONNREFUSED` を返した場合、git-sc は `--standalone` を付けて専用の OpenCode サーバーで 1 回再試行します。`command` に `--server`、`--attach`、`--standalone` のいずれかを指定した場合は、その接続方法を使います。

## Grok CLI

Grok プロバイダーは Grok Build TUI（`grok`、xAI）を使います。この CLI はコーディングエージェントで、plan モード、セッションをまたぐ memory、web 検索、ツール実行が既定で有効です。そのため git-sc は、1 ターンの純粋関数として振る舞うよう、次のフラグで制約をかけて起動します。

| フラグ | 目的 |
|--------|------|
| `--output-format plain` | 対話 TUI ではなくヘッドレスのテキスト出力にする |
| `--sandbox read-only` | Codex のサンドボックスと同様にファイル書き込みとネットワークを禁止する |
| `--no-plan` / `--no-memory` | plan モードとセッションをまたぐ memory を無効化する（どちらも既定で有効） |
| `--disable-web-search` | web の取得と検索を無効化する |
| `--max-turns 1` | ツールのループを 1 ターンで打ち切る |
| `--verbatim` | CLI 側でプロンプトを書き換えさせない |
| `--prompt-file <一時ファイル>` | 大きな diff で `ARG_MAX` や cmd.exe のメタ文字問題を避ける |

- **モデル**: 既定の `grok = ""` では `-m` を付けず、Grok CLI がモデルを選びます。`[models].grok` またはステップの `model` に ID を指定すると、その値を `-m` に渡します。
- **入手**: `grok` を `PATH` から実行できるようにしてください。見つからない場合、このステップはスキップされて次のプロバイダーへ進みます。

## Apple Intelligence

Apple Intelligence プロバイダーは、[fm-rs](https://github.com/blacktop/fm-rs)（Apple の [Foundation Models](https://developer.apple.com/documentation/foundationmodels) フレームワークの Rust バインディング）を使い、推論をすべてデバイス上で行います。API キーやネットワーク接続は不要です。

- **動作要件**: macOS 26（Tahoe）以降、Apple Silicon、システム設定で Apple Intelligence が有効であること
- **仕組み**: Apple Intelligence が有効な状態で実行すると（macOS では既定で有効）、git-sc は fm-rs 経由で Foundation Models を直接呼び出します。生成のたびに、コミットメッセージ生成用の指示（`instructions`）を設定した `LanguageModelSession` を作成します。指示は解決済みのプレフィックス形式から組み立てるので、`prefix_type = "none"` / `"bracket"` / `"emoji"` や直近コミットからの自動判定がそのまま反映されます（常に Conventional Commits を強制することはありません）。
- **コンテキスト長**は端末のモデルから取得します。取得に失敗した場合は 4096 トークンを使います。git-sc は生成前にプロンプトのトークン数を計測し、収まらない場合は変更ファイル一覧を残したまま diff 本文を縮約してプロンプトを組み直します。この場合はメッセージが変更の一部だけを見て書かれることになるため、警告を表示します。縮約しても収まらないときは、コミットを失敗させずに次のプロバイダーへ進みます。
- **タイムアウト**: `provider_timeout_seconds`（既定 60 秒）が適用されます。CLI プロバイダーと同じ設定です。
- **失敗の扱い**: プロンプト起因の失敗（コンテキスト長超過・安全ガードレール・拒否・非対応言語）はクールダウンに入れません。クールダウンに入るのは、モデルが現在使えないことを示す失敗（アセット未取得・レート制限・タイムアウト）だけです。この失敗種別の判定には macOS 27 SDK 以降でのビルドが必要で、macOS 26 ではすべてプロバイダー側の失敗として扱われます。
- **ビルド**: `cargo build --features apple-ai`（macOS では `make build` / `make install` で自動的に有効）。macOS 27 以降でビルドすると Foundation Models 27 の機能（正確なトークン数計測・型付きエラー・応答ごとのトークン使用量）も有効になります。macOS 26 も引き続きサポートします。
- **クロスプラットフォーム**: Linux/Windows では Apple Intelligence は利用できず、自動的にスキップされます。

## プラットフォームの注意

Windows では `agy.exe` を直接起動し、複数行の差分を `-p` の引数 1 個として渡します。`command` で起動先を指定する場合は、ネイティブ実行ファイルのパスを指定してください。

OpenCode は `PATH` 上の実行ファイルと npm の `.cmd` に対応します。Bun のランチャーが OpenCode を見つけられないか起動できない場合は、同じインストール先の実行ファイルを優先します。これにより、`PATH` 上にある旧版がセッション DB を開いて失敗するのを防ぎます。`command` にフルパスを指定した場合はそのパスを使います。
