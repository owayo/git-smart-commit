//! プロバイダー別のコマンド構築とデバッグ表示
//!
//! 各 AI CLI の引数仕様(プロンプトの受け渡し方法・モデル指定・出力ファイル)を
//! ここに閉じ込める。プラットフォーム固有の制約(Windows の cmd /C 経由起動と
//! その安全性ガード、ARG_MAX 事前チェック)もこのモジュールが担当する。

use std::fs;
#[cfg(windows)]
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use colored::Colorize;

use crate::error::AppError;

use super::process::TempFile;
use super::service::{AiProvider, AiService};
use crate::config::ProviderStep;

impl AiService {
    /// npm は拡張子なしの POSIX スクリプトも配置する。Windows 用の起動先だけを選ぶ。
    #[cfg(windows)]
    fn windows_launchers<'a>(
        bin: &'a str,
        step: &'a ProviderStep,
    ) -> impl Iterator<Item = (PathBuf, bool)> + 'a {
        Self::binary_paths(bin, &step.env).filter_map(|path| {
            let ext = path.extension()?.to_str()?;
            let via_shell = if ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("com") {
                path.file_name()?.eq_ignore_ascii_case("cmd.exe")
            } else if ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat") {
                true
            } else {
                return None;
            };
            Some((path, via_shell))
        })
    }

    #[cfg(windows)]
    pub(super) fn is_bun_launcher_error(stderr: &str) -> bool {
        stderr.contains("Bun failed to remap this bin to its proper location within node_modules.")
            || stderr
                .lines()
                .any(|line| line.trim() == "error: could not find bin metadata file")
    }

    /// Bun のシムがパッケージを起動できなかった場合に、既存のインストール先を使う。
    #[cfg(windows)]
    pub(super) fn opencode_alternatives(step: &ProviderStep, failed: &Path) -> Vec<PathBuf> {
        use std::io::Read;

        let mut alternatives = Vec::new();
        let mut add = |path: PathBuf| {
            if path != failed && !alternatives.contains(&path) {
                alternatives.push(path);
            }
        };
        let bin = step
            .command
            .as_ref()
            .and_then(|argv| argv.first())
            .map_or("opencode", String::as_str);
        if !bin.eq_ignore_ascii_case("opencode") && !bin.eq_ignore_ascii_case("opencode.exe") {
            return Vec::new();
        }
        let launchers = Self::windows_launchers(bin, step)
            .map(|(path, _)| path)
            .filter(|path| path != failed);
        // 同じインストール先の実体を先に試す。PATH 上の旧版を先に起動すると、
        // 旧版が読めないセッション DB を開いて失敗することがある。
        for path in std::iter::once(failed.to_path_buf()).chain(launchers) {
            add(path.clone());
            let Some(bin_dir) = path.parent() else {
                continue;
            };
            let npm = bin_dir.join("node_modules");
            let bun = bin_dir
                .parent()
                .filter(|_| bin_dir.ends_with("bin"))
                .map(|root| root.join("install/global/node_modules"));
            for modules in std::iter::once(npm).chain(bun) {
                for package in [
                    "@opencode/cli",
                    "opencode-ai",
                    #[cfg(target_arch = "x86_64")]
                    "@opencode/cli-windows-x64-baseline",
                    #[cfg(target_arch = "x86_64")]
                    "opencode-windows-x64-baseline",
                    #[cfg(target_arch = "aarch64")]
                    "@opencode/cli-windows-arm64",
                    #[cfg(target_arch = "aarch64")]
                    "opencode-windows-arm64",
                ] {
                    let path = modules.join(package).join("bin/opencode.exe");
                    // postinstall 未実行だと .exe が説明用のシェルスクリプトの場合がある。
                    let mut magic = [0; 2];
                    if fs::File::open(&path)
                        .and_then(|mut f| f.read_exact(&mut magic))
                        .is_ok()
                        && &magic == b"MZ"
                    {
                        add(path);
                    }
                }
            }
        }
        alternatives
    }

    /// デバッグ用にコマンド文字列をフォーマット
    ///
    /// `model` は解決済みモデル(空なら省略)、`step` は env と command(実行バイナリ)の
    /// 表示に使う。env の値は資格情報を含みうるので伏せる。
    pub(super) fn format_command_for_debug(
        &self,
        provider: &AiProvider,
        model: &str,
        step: &ProviderStep,
        prompt: &str,
        temp_file_path: Option<&std::path::Path>,
    ) -> String {
        let escaped_prompt = prompt.replace('\'', "'\\''");
        // 明示上書きされる env はキーだけを示し、値を伏せる。
        let env_prefix = step
            .env
            .keys()
            .map(|k| format!("{k}='<redacted>' "))
            .collect::<String>();
        // 実行バイナリ(command 指定があれば優先)と、その固定引数。
        let bin = step
            .command
            .as_ref()
            .and_then(|c| c.first())
            .map(|s| s.as_str())
            .unwrap_or_else(|| provider.command());
        let fixed_args = step
            .command
            .as_ref()
            .map(|c| {
                c.iter()
                    .skip(1)
                    .map(|a| format!(" '{}'", a.replace('\'', "'\\''")))
                    .collect::<String>()
            })
            .unwrap_or_default();
        // --model 用(antigravity/codex/claude)。opencode は -m を使うので別途組み立てる。
        let model_arg = if model.is_empty() {
            String::new()
        } else {
            format!(" --model '{}'", model)
        };
        match provider {
            AiProvider::Antigravity => {
                // Antigravity CLI (`agy`) は `--model` に対応。空でなければ付与する。
                // プロンプトは `-p` で 1 引数として渡す(`--debug` フラグは無い)。
                format!(
                    "{env_prefix}{bin}{fixed_args}{model_arg} -p '{}'",
                    escaped_prompt
                )
            }
            AiProvider::Codex => {
                let effort_arg = if self.codex_reasoning_effort.is_empty() {
                    String::new()
                } else {
                    format!(
                        " -c model_reasoning_effort='{}'",
                        self.codex_reasoning_effort
                    )
                };
                let output_arg = temp_file_path
                    .and_then(|p| p.to_str())
                    .map(|s| s.replace('\\', "/"))
                    .unwrap_or_else(|| "<output_file>".to_string());
                format!(
                    "echo '{}' | {env_prefix}{bin}{fixed_args} --disable hooks{} exec{} -o '{}'",
                    escaped_prompt, effort_arg, model_arg, output_arg
                )
            }
            AiProvider::Claude => {
                let hook_option = temp_file_path.map_or_else(
                    || "--safe-mode".to_string(),
                    |path| {
                        format!(
                            "--settings '{}'",
                            path.display().to_string().replace('\'', "'\\''")
                        )
                    },
                );
                format!(
                    "echo '{}' | {env_prefix}{bin}{fixed_args}{model_arg} {hook_option} --max-turns 1 --output-format json -p",
                    escaped_prompt
                )
            }
            AiProvider::Opencode => {
                let file_display = temp_file_path
                    .and_then(|p| p.to_str())
                    .map(|s| s.replace('\\', "/"))
                    .unwrap_or_else(|| "<temp_file>".to_string());
                let opencode_model = if model.is_empty() {
                    String::new()
                } else {
                    format!(" -m '{}'", model)
                };
                format!(
                    "{env_prefix}{bin}{fixed_args} run 'Follow the instructions in the attached file exactly. Output only the commit message.'{} -f '{}' --print-logs",
                    opencode_model, file_display
                )
            }
            AiProvider::Grok => {
                // grok は TUI エージェント CLI で subagent / plan / web-search / memory /
                // sandbox 等の副作用機能がデフォルト有効。commit メッセージ生成は 1 ターン
                // 純粋関数として扱いたいので、これらをすべて off にした上で `--prompt-file`
                // 経由でプロンプトを渡す(引数長制限と cmd.exe メタ文字問題を回避)。
                // --verbatim は「プロンプトを整形せずそのまま送る」フラグ。
                let file_display = temp_file_path
                    .and_then(|p| p.to_str())
                    .map(|s| s.replace('\\', "/"))
                    .unwrap_or_else(|| "<temp_file>".to_string());
                let grok_model = if model.is_empty() {
                    String::new()
                } else {
                    format!(" -m '{}'", model)
                };
                format!(
                    "{env_prefix}{bin}{fixed_args} --output-format plain --sandbox read-only \
                     --no-plan --no-memory --disable-web-search --max-turns 1 --verbatim{} \
                     --prompt-file '{}'",
                    grok_model, file_display
                )
            }
            AiProvider::AppleIntelligence => {
                format!("echo '{}' | {env_prefix}{bin}", escaped_prompt)
            }
            AiProvider::Api(_) => unreachable!("API providers do not have a CLI command"),
        }
    }

    /// プロバイダー固有の Command を構築する。
    /// 返り値: (Command, stdin を使用するか)
    pub(super) fn build_provider_command(
        &self,
        provider: &AiProvider,
        step: &ProviderStep,
        model: &str,
        prompt: &str,
        temp_file: Option<&TempFile>,
        codex_output_file: Option<&TempFile>,
    ) -> Result<(Command, bool), AppError> {
        // 実行バイナリ + 固定引数を解決する。command 指定があればそれを優先し、
        // 無ければ provider 既定バイナリ(codex/agy/claude/opencode)を使う。
        // command の先頭バイナリの `~` は Config::load 時に展開済み。
        let argv: Vec<String> = match step.command.as_ref().filter(|c| !c.is_empty()) {
            Some(c) => c.clone(),
            None => vec![provider.command().to_string()],
        };
        let (bin, fixed_args) = argv
            .split_first()
            .ok_or_else(|| AppError::AiProviderError("empty command".to_string()))?;

        // agy のプロンプトは改行や引用符を含むため、Windows でも通常の argv で渡す。
        // OpenCode も解決したファイルを指定し、Bun が同じ場所の .bunx を参照できるようにする。
        #[cfg(windows)]
        let (mut cmd, via_shell) =
            if matches!(provider, AiProvider::Antigravity | AiProvider::Opencode) {
                let agy = matches!(provider, AiProvider::Antigravity);
                let (path, via_shell) = Self::windows_launchers(bin, step)
                .find(|(_, via_shell)| !agy || !via_shell)
                .ok_or_else(|| AppError::AiProviderError(if agy {
                    format!("No native executable for {bin}. Set command to the path to agy.exe.")
                } else {
                    format!("{bin} not found")
                }))?;
                // Rust は .cmd / .bat を cmd.exe で起動し、スクリプトのパスを引用する。
                (Command::new(path), via_shell)
            } else if matches!(provider, AiProvider::Claude)
                && let Some((path, false)) = Self::windows_launchers(bin, step).next()
            {
                (Command::new(path), false)
            } else {
                let mut cmd = Command::new("cmd");
                cmd.args(["/C", bin]);
                (cmd, true)
            };
        #[cfg(not(windows))]
        let mut cmd = Command::new(bin);

        // command で指定された固定引数(ラッパーに渡す追加フラグ等)を先に積む。
        cmd.args(fixed_args);

        // アカウント切替等の env を明示的に上書きする(token-burn の継承バグ対策)。
        // env_clear() はしない(PATH/HOME 継承が必要)。明示上書きは親シェルの値に勝つ。
        for (key, value) in &step.env {
            cmd.env(key, value);
        }

        // AI CLI とその子プロセスへ「git-sc の内側で動いている」ことを伝える。
        // AI CLI はコーディングエージェントでもあるため自身の stop hook を発火させ、
        // そこに git-sc が登録されていると再帰起動されて意図しないコミットが起きる
        // (詳細は main.rs の NESTED_ENV_KEY を参照)。設定ミスで無効化されないよう、
        // ユーザー指定の env より後に設定する。
        cmd.env(crate::NESTED_ENV_KEY, "1");

        // プロバイダー固有の引数を追加
        // model が空文字列の場合、モデルパラメータを省略する
        let uses_stdin = match provider {
            AiProvider::Antigravity => {
                Self::check_arg_size_limit(prompt)?;
                if !model.is_empty() {
                    cmd.args(["--model", model]);
                }
                cmd.args(["-p", prompt]);
                false
            }
            AiProvider::Codex => {
                // Codex のフックを常に無効化する。
                // git-sc は Codex をメッセージ生成器として使用しており、
                // stop hook が発火すると git-sc が再帰的に呼ばれて
                // 先にコミットされてしまう問題を防ぐ。
                cmd.args(["--disable", "hooks"]);
                if !self.codex_reasoning_effort.is_empty() {
                    cmd.args([
                        "-c",
                        &format!("model_reasoning_effort={}", self.codex_reasoning_effort),
                    ]);
                }
                cmd.arg("exec");
                if !model.is_empty() {
                    cmd.args(["--model", model]);
                }
                if let Some(output_file) = codex_output_file {
                    cmd.arg("-o").arg(output_file.path());
                }
                true
            }
            AiProvider::Claude => {
                if !model.is_empty() {
                    cmd.args(["--model", model]);
                }
                if let Some(settings) = temp_file {
                    cmd.arg("--settings").arg(settings.path());
                } else {
                    cmd.arg("--safe-mode");
                }
                cmd.args(["--max-turns", "1", "--output-format", "json", "-p"]);
                true
            }
            AiProvider::Opencode => {
                // `opencode run` の `-f` で、すべての指示を書いた一時ファイルを渡す。
                if let Some(tf) = temp_file {
                    // Windows: バックスラッシュをフォワードスラッシュに正規化
                    // cmd /C 経由やCLIツール間でのパス受け渡しの互換性対策
                    let path_str = tf.path().to_str().unwrap_or("").replace('\\', "/");
                    cmd.args([
                        "run",
                        "Follow the instructions in the attached file exactly. Output only the commit message.",
                    ]);
                    if !model.is_empty() {
                        cmd.args(["-m", model]);
                    }
                    cmd.args(["-f", &path_str]);
                    // デバッグモードの場合は --print-logs を追加
                    if self.debug {
                        cmd.arg("--print-logs");
                    }
                }
                false
            }
            AiProvider::Grok => {
                // grok は subagent / plan mode / cross-session memory / web search / tool 実行
                // など副作用機能をデフォルトで持つ TUI エージェント CLI。commit
                // メッセージ生成は 1 ターンの純粋関数として扱いたいので:
                //   --output-format plain: headless テキスト出力 (JSON/streaming ではない)
                //   --sandbox read-only:   ファイル書き込み・ネットワークを禁止 (Codex と同じ発想)
                //   --no-plan:             plan mode を無効 (単発応答で十分)
                //   --no-memory:           前回セッションの memory を持ち込ませない (再現性)
                //   --disable-web-search:  web fetch/search を無効
                //   --max-turns 1:         1 ターンで打ち切り (tool ループを止める)
                //   --verbatim:            プロンプトを CLI 側で加工させず送る
                // プロンプトは `--prompt-file` で一時ファイル経由で渡す。`-p <PROMPT>` で
                // diff を引数として渡すと OS の ARG_MAX や cmd.exe メタ文字問題に触れるため。
                if let Some(tf) = temp_file {
                    // Windows: バックスラッシュをフォワードスラッシュに正規化
                    // cmd /C 経由や CLI ツール間でのパス受け渡しの互換性対策
                    let path_str = tf.path().to_str().unwrap_or("").replace('\\', "/");
                    cmd.args([
                        "--output-format",
                        "plain",
                        "--sandbox",
                        "read-only",
                        "--no-plan",
                        "--no-memory",
                        "--disable-web-search",
                        "--max-turns",
                        "1",
                        "--verbatim",
                    ]);
                    if !model.is_empty() {
                        cmd.args(["-m", model]);
                    }
                    cmd.args(["--prompt-file", &path_str]);
                }
                false
            }
            AiProvider::AppleIntelligence => {
                // fm-rs feature 有効時はネイティブ呼び出しのため、ここには到達しない
                return Err(AppError::AiProviderError(
                    "Apple Intelligence requires the apple-ai feature flag".to_string(),
                ));
            }
            AiProvider::Api(_) => unreachable!("API providers do not have a CLI command"),
        };

        // 完成したコマンドを検査し、設定値に加えて -f / --prompt-file / -o の
        // 一時パスも保護する。TEMP やユーザー名に含まれるメタ文字も対象になる。
        #[cfg(windows)]
        if via_shell {
            Self::validate_windows_command_args(provider, &cmd)?;
        }

        // Claude Code はネスト実行を CLAUDECODE 環境変数で検出してブロックするため、
        // git-sc から Claude を呼ぶ場合は除去する
        if matches!(provider, AiProvider::Claude) {
            cmd.env_remove("CLAUDECODE");
        }

        // stdin/stdout/stderr のパイプ設定
        if uses_stdin {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        Ok((cmd, uses_stdin))
    }

    /// デバッグモード: 実行するコマンド情報を表示
    pub(super) fn print_debug_command(
        &self,
        provider: &AiProvider,
        step: &ProviderStep,
        model: &str,
        prompt: &str,
        temp_file: Option<&TempFile>,
    ) {
        let silent = self.debug_to_stderr;
        let cmd_str = self.format_command_for_debug(
            provider,
            model,
            step,
            prompt,
            temp_file.map(|tf| tf.path()),
        );
        Self::emit_debug_line(silent, "");
        Self::emit_debug_line(
            silent,
            &"=== DEBUG: AI Provider Command ==="
                .yellow()
                .bold()
                .to_string(),
        );
        Self::emit_debug_line(silent, &"─".repeat(50).dimmed().to_string());
        Self::emit_debug_line(silent, &cmd_str.cyan().to_string());
        // env の値と cooldown_key は資格情報を含みうるので表示しない。
        if !step.env.is_empty() {
            Self::emit_debug_line(silent, &"  env (explicit override):".dimmed().to_string());
            for key in step.env.keys() {
                Self::emit_debug_line(silent, &format!("    {key}=<redacted>"));
            }
        }
        // 一時ファイル使用時はファイル情報を表示
        if let Some(tf) = temp_file {
            match fs::metadata(tf.path()) {
                Ok(meta) => Self::emit_debug_line(
                    silent,
                    &format!(
                        "  {} temp_file: {} ({} bytes)",
                        "✓".green(),
                        tf.path().display(),
                        meta.len()
                    ),
                ),
                Err(e) => Self::emit_debug_line(
                    silent,
                    &format!("  {} temp_file: {} ({})", "✗".red(), tf.path().display(), e),
                ),
            }
        }
        Self::emit_debug_line(silent, &"─".repeat(50).dimmed().to_string());
        Self::emit_debug_line(silent, "");
    }

    /// プロンプト長が OS の引数長制限を超えていないか事前チェックする。
    ///
    /// macOS は約 1 MB (ARG_MAX = 1,048,576)、Linux は約 2 MB (ARG_MAX = 2,097,152) が一般的だが、
    /// 環境変数や他の引数も同じ領域を共有するため、安全側に倒して 512 KiB を上限とする。
    /// diff の本文は `MAX_DIFF_CHARS` で打ち切られるが、全ファイルの一覧には上限が無いので、
    /// 数千ファイルを変えるコミットでは超えることがある。この差分に限った失敗なので、
    /// クールダウンに入れない `AiProviderInputError` にする。
    pub(super) fn check_arg_size_limit(prompt: &str) -> Result<(), AppError> {
        const MAX_ARG_BYTES: usize = 512 * 1024;
        if prompt.len() > MAX_ARG_BYTES {
            return Err(AppError::AiProviderInputError(format!(
                "Prompt is too large for Antigravity CLI argument: {} bytes > {} byte limit. \
                 Reduce the diff size or use a different provider.",
                prompt.len(),
                MAX_ARG_BYTES
            )));
        }
        Ok(())
    }

    /// Windows の `cmd /C` 経由起動で危険な cmd.exe メタ文字を含むかを判定する。
    ///
    /// `cmd /C <bin> <args...>` で起動する場合、Rust 標準の
    /// 引数クォートは「空白・タブ・空文字」のときだけ引用し、`&`/`|`/`<`/`>`/`^` などの
    /// cmd.exe メタ文字は素通しする。そのため空白を含まない細工値(例: `model = "x&calc"`)は
    /// 引用されず `cmd /C codex --model x&calc ...` となり、cmd.exe が `&` をコマンド区切りと
    /// 解釈して任意コマンドを実行してしまう(CVE-2024-24576 と同クラス)。安全に渡せる確実な
    /// 手段が無いため、これらのメタ文字を含むトークンは拒否してフォールバックさせる。
    /// 空白や括弧を含む正規のモデル名(例: "GPT-OSS 120B (Medium)")は Rust が引用するため対象外。
    ///
    /// この純粋関数はプラットフォーム非依存でテスト可能だが、呼び出すガードは Windows 限定の
    /// ため、非テストの非 Windows ビルドでは未使用 dead_code にならないよう cfg を絞る。
    #[cfg(any(windows, test))]
    pub(super) fn windows_cmd_arg_has_metachar(arg: &str) -> bool {
        arg.chars().any(|c| {
            matches!(
                c,
                '&' | '|' | '<' | '>' | '^' | '%' | '!' | '"' | '\r' | '\n'
            )
        })
    }

    #[cfg(any(windows, test))]
    fn validate_windows_command_args(
        provider: &AiProvider,
        command: &Command,
    ) -> Result<(), AppError> {
        for arg in std::iter::once(command.get_program()).chain(command.get_args()) {
            let arg = arg.to_string_lossy();
            if Self::windows_cmd_arg_has_metachar(&arg) {
                return Err(AppError::AiProviderError(format!(
                    "refusing to launch {} via cmd.exe: argument {:?} contains a cmd.exe \
                     metacharacter (&, |, <, >, ^, %, !, \", newline) that cannot be passed safely",
                    provider.name(),
                    arg
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn detects_bun_shim_failure_without_matching_other_process_errors() {
        assert!(AiService::is_bun_launcher_error(
            "error: could not find bin metadata file\n"
        ));
        assert!(AiService::is_bun_launcher_error(concat!(
            "error: could not create process\n\n",
            "Bun failed to remap this bin to its proper location within node_modules.\n",
        )));
        assert!(!AiService::is_bun_launcher_error(
            "error: could not create process\n"
        ));
    }

    #[cfg(windows)]
    #[test]
    fn broken_bun_shim_tries_its_package_before_another_path_entry() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let modules = dir.path().join("install/global/node_modules");
        let packaged = modules.join("@opencode/cli/bin/opencode.exe");
        let stub = modules.join("opencode-ai/bin/opencode.exe");
        for path in [&packaged, &stub] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        fs::create_dir(&bin).unwrap();
        let failed = bin.join("opencode.EXE");
        fs::write(&failed, []).unwrap();
        fs::write(&packaged, b"MZ").unwrap();
        fs::write(&stub, b"echo postinstall required").unwrap();
        let npm = dir.path().join("npm");
        fs::create_dir(&npm).unwrap();
        let other_launcher = npm.join("opencode.CMD");
        fs::write(&other_launcher, []).unwrap();
        let mut step = ProviderStep::from_provider("opencode");
        let path = std::env::join_paths([bin, npm]).unwrap();
        step.env.insert("PATH".into(), path.into_string().unwrap());
        step.env.insert("PATHEXT".into(), ".EXE;.CMD".into());
        assert_eq!(
            AiService::opencode_alternatives(&step, &failed),
            [packaged, other_launcher]
        );
    }

    /// 設定値以外に、プロンプト・応答ファイルのパスにもメタ文字検査を適用する。
    #[test]
    fn test_windows_command_validation_covers_temporary_file_arguments() {
        for flag in ["-f", "--prompt-file", "-o"] {
            for path in [r"C:\Temp\a&b\prompt.txt", r"C:\Temp\%ACCOUNT%\prompt.txt"] {
                let mut command = Command::new("cmd");
                command.args(["/C", "provider", flag, path]);
                assert!(
                    AiService::validate_windows_command_args(&AiProvider::Opencode, &command)
                        .is_err()
                );
            }
            let mut command = Command::new("cmd");
            command.args(["/C", "provider", flag, r"C:\Temp\safe directory\prompt.txt"]);
            assert!(
                AiService::validate_windows_command_args(&AiProvider::Opencode, &command).is_ok()
            );
        }
    }
}
