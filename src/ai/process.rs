//! サブプロセス実行と出力解釈
//!
//! タイムアウト付きのプロセス待機(stdin writer / stdout / stderr の 3 スレッドを
//! 並行実行してパイプ双方向デッドロックを防ぐ)、一時ファイルの RAII 管理、
//! プロバイダー出力の検証・エラー抽出を担当する。並行設計の不変条件は
//! `run_process_with_timeout` のコメントを参照。

use std::borrow::Cow;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, ExitStatus};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use colored::Colorize;

use crate::error::AppError;
use crate::subprocess::wait_for_process;

use super::prompt::CleanedResponse;
use super::service::{AiProvider, AiService, CapturedOutput};

#[derive(serde::Deserialize)]
struct ClaudeResult {
    #[serde(rename = "type")]
    kind: String,
    subtype: String,
    is_error: bool,
    result: Option<String>,
    #[serde(default)]
    errors: Vec<String>,
    stop_reason: Option<String>,
}

/// EOF を待たずに期限までに読めたデータを取り出せるよう、行を共有バッファに蓄積する。
/// バッファが回収されたら、次の読み取りでスレッドを終了する。
fn read_output(
    pipe: Option<impl Read>,
    captured: Arc<Mutex<Option<String>>>,
    allow_invalid_utf8: bool,
    debug_line: impl Fn(&str),
) -> io::Result<()> {
    let Some(pipe) = pipe else {
        return Ok(());
    };
    let mut reader = BufReader::new(pipe);
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        // 標準エラーが非 UTF-8 でも後続の診断を読む。標準出力のデコード失敗は
        // 不完全なコミットメッセージを採用しないため、呼び出し元に伝える。
        let decoded = if allow_invalid_utf8 {
            String::from_utf8_lossy(&line)
        } else {
            Cow::Borrowed(
                std::str::from_utf8(&line)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
            )
        };
        let text = decoded
            .strip_suffix("\r\n")
            .or_else(|| decoded.strip_suffix('\n'))
            .or_else(|| {
                allow_invalid_utf8
                    .then(|| decoded.strip_suffix('\r'))
                    .flatten()
            })
            .unwrap_or(&decoded);
        {
            let mut captured = captured.lock().unwrap();
            let Some(buffer) = captured.as_mut() else {
                break;
            };
            buffer.push_str(text);
            buffer.push('\n');
        }
        debug_line(text);
        line.clear();
    }
    Ok(())
}

fn join_io_thread(handle: JoinHandle<io::Result<()>>) -> io::Result<()> {
    handle
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("I/O worker panicked")))
}

/// 一時ファイルの RAII ガード。Drop 時に自動でクリーンアップする。
///
/// シンボリックリンク攻撃を防ぐため、`create_new(true)` で排他的に作成する。
pub(super) struct TempFile {
    path: std::path::PathBuf,
}

impl TempFile {
    /// 一意な一時ファイルを排他的に作成し、内容を書き込む。
    ///
    /// `create_new(true)` により既存ファイルやシンボリックリンクを追従しない。
    pub(super) fn create_with_content(content: &[u8]) -> Result<Self, AppError> {
        use std::fs::OpenOptions;
        use std::time::{SystemTime, UNIX_EPOCH};

        let temp_dir = std::env::temp_dir();
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();

        for attempt in 0..100 {
            let path = temp_dir.join(format!(
                "git-sc-prompt-{}-{}-{}.txt",
                std::process::id(),
                timestamp,
                attempt
            ));

            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                // プロンプトには差分内容が含まれるため、他ユーザーに読めない権限で作成する。
                options.mode(0o600);
            }

            match options.open(&path) {
                Ok(mut file) => {
                    // 書き込み/sync失敗時はファイルを削除してからエラーを返す
                    if let Err(e) = file.write_all(content).and_then(|_| file.sync_all()) {
                        drop(file);
                        let _ = fs::remove_file(&path);
                        return Err(AppError::AiProviderError(format!(
                            "Failed to write temp file: {}",
                            e
                        )));
                    }
                    drop(file); // 明示的にファイルハンドルを閉じる
                    return Ok(Self { path });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(AppError::AiProviderError(format!(
                        "Failed to create temp file: {}",
                        e
                    )));
                }
            }
        }

        Err(AppError::AiProviderError(
            "Failed to create unique temp file".to_string(),
        ))
    }

    pub(super) fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl AiService {
    /// デバッグ行を出力する
    ///
    /// silent モード(--generate-for)は「stdout には生成メッセージのみ」が契約のため、
    /// デバッグ出力は stderr へ逃がす。通常モードでは従来どおり stdout に出す。
    pub(super) fn emit_debug_line(silent: bool, line: &str) {
        if silent {
            eprintln!("{}", line);
        } else {
            println!("{}", line);
        }
    }

    /// stdout/stderr をスレッドで読み取り、タイムアウト付きでプロセス完了を待機する。
    /// 返り値: (ExitStatus, stdout, stderr)
    ///
    /// `captured` を渡すと、エラーで抜ける経路でもそこまでに読めた出力を書き込む。
    /// `CapturedOutput` が戻り値ではなく出力引数である理由そのもの(タイムアウトした
    /// 呼び出しの生出力は、生成ログで最も見たいデータ)なので、`Err` を返す前に必ず埋める。
    pub(super) fn run_process_with_timeout(
        &self,
        child: &mut Child,
        provider: &AiProvider,
        uses_stdin: bool,
        prompt: &str,
        captured: Option<&mut CapturedOutput>,
    ) -> Result<(ExitStatus, String, String), AppError> {
        let is_debug = self.debug;
        let silent = self.debug_to_stderr;

        if is_debug {
            Self::emit_debug_line(silent, "");
            Self::emit_debug_line(
                silent,
                &"=== DEBUG: AI Provider Output (streaming) ==="
                    .yellow()
                    .bold()
                    .to_string(),
            );
            Self::emit_debug_line(silent, &"─".repeat(50).dimmed().to_string());
        }

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        // stdin 書き込みスレッド (codex, claude 用)。
        // stdout/stderr リーダースレッドと「並行して」書き込むことで、
        // 大きいプロンプト(例: CLAW_HOOKS_AGENT_MESSAGE 由来の長大なコンテキスト)
        // 使用時のパイプ双方向デッドロックを防ぐ。
        // stdin 全量を同期で書き切ってから stdout を読み始める実装では、
        // 子プロセスが stdin を読み切る前に stdout/stderr へ大量出力した場合、
        // 双方のパイプバッファが満杯になって相互にブロックし、さらに write_all の
        // ブロック中はタイムアウト判定にも到達できず無期限ハングに陥る。
        let stdin_pipe = child.stdin.take();
        let stdin_thread = if uses_stdin {
            let prompt_bytes = prompt.as_bytes().to_vec();
            Some(thread::spawn(move || -> io::Result<()> {
                if let Some(mut stdin) = stdin_pipe {
                    // 書き込み結果は join 後に検査する。子が先に終了して EPIPE になった
                    // 場合は Err を返し、不完全なプロンプトを成功扱いしないよう呼び出し側で扱う。
                    stdin.write_all(&prompt_bytes)?;
                }
                // 書き込み後はスコープを抜けて stdin が drop/close され、子へ EOF を伝える。
                Ok(())
            }))
        } else {
            // stdin を使わないプロバイダー(antigravity/opencode)は
            // build_provider_command で Stdio::null 済みのため take() は None。
            drop(stdin_pipe);
            None
        };

        let stdout_buffer = Arc::new(Mutex::new(Some(String::new())));
        let stderr_buffer = Arc::new(Mutex::new(Some(String::new())));
        let stdout_capture = Arc::clone(&stdout_buffer);
        let stderr_capture = Arc::clone(&stderr_buffer);
        let stdout_thread = thread::spawn(move || {
            read_output(stdout_pipe, stdout_capture, false, |line| {
                if is_debug {
                    Self::emit_debug_line(silent, &format!("  {line}"));
                }
            })
        });
        let stderr_thread = thread::spawn(move || {
            read_output(stderr_pipe, stderr_capture, true, |line| {
                if is_debug {
                    Self::emit_debug_line(silent, &format!("  {}", line.red()));
                }
            })
        });

        let wait_result =
            wait_for_process(child, Duration::from_secs(self.timeout_seconds), || {
                stdin_thread.as_ref().is_none_or(JoinHandle::is_finished)
                    && stdout_thread.is_finished()
                    && stderr_thread.is_finished()
            });
        let stdout_str = stdout_buffer.lock().unwrap().take().unwrap_or_default();
        let stderr_str = stderr_buffer.lock().unwrap().take().unwrap_or_default();

        // 以降にはタイムアウト・stdin 書き込み失敗・stdout/stderr 読み取り失敗の
        // エラー経路がある。ここまでに読めた出力は手元にあるので、`Err` で抜ける前に
        // 生成ログ用のバッファへ写す(呼び出し側は `?` で即座に伝播するため、
        // ここで埋めないとタイムアウトした試行の生出力が丸ごと失われる)。
        if let Some(captured) = captured {
            // Claude の JSON にはセッション情報や会話履歴も入る。ログには解析後の応答だけを残す。
            if !matches!(provider, AiProvider::Claude) {
                captured.stdout = stdout_str.clone();
            }
            captured.stderr = stderr_str.clone();
        }

        let exit_status = wait_result
            .map_err(|e| AppError::AiProviderError(format!("Failed to wait for process: {e}")))?
            .ok_or_else(|| {
                AppError::AiProviderError(format!(
                    "{} timed out after {} seconds",
                    provider.name(),
                    self.timeout_seconds
                ))
            })?;
        // 期限内に完了したスレッドだけを join する。期限切れ時は回収済みの出力で返す。
        let stdin_write_result = stdin_thread.map_or(Ok(()), join_io_thread);
        let stdout_read_result = join_io_thread(stdout_thread);
        let stderr_read_result = join_io_thread(stderr_thread);

        // stdin への書き込みが失敗したにもかかわらず子が成功扱い(exit 0)で終了した場合、
        // プロンプトが途中までしか渡っていない可能性が高い。不完全なプロンプトで生成された
        // 結果を正常な応答として誤って採用しないよう、明示的にエラーにする。
        // (子が異常終了している場合は exit_status 側のエラーを process_provider_output に委ねる)
        if exit_status.success()
            && let Err(e) = stdin_write_result
        {
            return Err(AppError::AiProviderError(format!(
                "Failed to write prompt to {} stdin: {}",
                provider.name(),
                e
            )));
        }

        // stdout の読み取りが途中で失敗した場合も同じ理由でエラーにする。
        // 読めた分だけを完全な応答として扱うと、途中で切れたメッセージが
        // そのままコミットされる(exit 0 なので他の検証はすべて通過する)。
        //
        // Codex だけは除外する。Codex の stdout は実行トランスクリプトで、
        // コミットメッセージは `-o` で指定した別ファイルから読む。stdout が壊れても
        // 採用するメッセージ自体は無傷なので、ここで失敗させると正常な応答まで捨てることになる。
        if exit_status.success()
            && !matches!(provider, AiProvider::Codex)
            && let Err(e) = stdout_read_result
        {
            return Err(AppError::AiProviderError(format!(
                "Failed to read {} stdout: {}",
                provider.name(),
                e
            )));
        }

        // stderr の読み取りが途中で失敗した場合、後続のエラー行を見落とすため
        // 応答を採用しない。非 UTF-8 バイト自体は上で置換して読み続ける。
        if exit_status.success()
            && let Err(e) = stderr_read_result
        {
            return Err(AppError::AiProviderError(format!(
                "Failed to read {} stderr: {}",
                provider.name(),
                e
            )));
        }

        if is_debug {
            Self::emit_debug_line(silent, &"─".repeat(50).dimmed().to_string());
            Self::emit_debug_line(
                silent,
                &format!(
                    "  {}: {}",
                    "exit code".dimmed(),
                    exit_status.to_string().cyan()
                ),
            );
            Self::emit_debug_line(silent, "");
        }

        Ok((exit_status, stdout_str, stderr_str))
    }

    /// プロバイダーの出力を検証し、クリーンアップ済みのメッセージを返す(テスト用)
    ///
    /// 本体は `process_provider_output_detailed`。応答を包んでいたタグ名を見ない
    /// 既存テストのために、メッセージだけを返す薄いラッパを残している。
    #[cfg(test)]
    pub(super) fn process_provider_output(
        provider: &AiProvider,
        exit_status: ExitStatus,
        stdout_str: &str,
        stderr_str: &str,
    ) -> Result<String, AppError> {
        let mut output = CapturedOutput {
            stdout: stdout_str.into(),
            stderr: stderr_str.into(),
        };
        Self::process_provider_output_detailed(provider, exit_status, &mut output, "")
            .map(|cleaned| cleaned.message)
    }

    /// Codex が標準エラーに書き戻した入力を、失敗理由として表示・記録しない。
    /// 途中で出力が切れた場合にも備えて、実際に送った指示と行単位で照合する。
    /// 元の標準エラーは full ログとバイト数の集計用に残す。
    fn provider_diagnostic(stderr: &str, provider: &AiProvider, prompt: &str) -> String {
        if !matches!(provider, AiProvider::Codex) || prompt.is_empty() {
            return Self::extract_error(stderr, provider);
        }
        let input: std::collections::HashSet<_> = prompt.lines().map(str::trim).collect();
        let mut diagnostic = String::new();
        for line in stderr.lines() {
            if !input.contains(line.trim()) {
                diagnostic.push_str(line);
                diagnostic.push('\n');
            }
        }
        Self::extract_error(&diagnostic, provider)
    }

    /// `process_provider_output` に、応答を包んでいたタグ名を添えた版
    pub(super) fn process_provider_output_detailed(
        provider: &AiProvider,
        exit_status: ExitStatus,
        output: &mut CapturedOutput,
        prompt: &str,
    ) -> Result<CleanedResponse, AppError> {
        let stderr_str = &output.stderr;
        if matches!(provider, AiProvider::Claude) {
            let json = std::mem::take(&mut output.stdout);
            output.stdout = Self::claude_result_text(exit_status, &json, stderr_str)?;
        } else if !exit_status.success() {
            return Err(Self::classify_cli_error(Self::provider_diagnostic(
                stderr_str, provider, prompt,
            )));
        }

        // exit code が 0 でも stderr にエラーがあれば失敗扱い
        // ただし Codex/Claude は stderr にプロンプトエコーや詳細ログを出力するため、
        // diff 内容に "error:" が含まれると誤検出するのでスキップ
        if !stderr_str.trim().is_empty()
            && !matches!(provider, AiProvider::Codex | AiProvider::Claude)
        {
            let lower = stderr_str.to_lowercase();
            if lower.contains("file not found") || lower.contains("error:") {
                let error_msg = Self::extract_error(stderr_str, provider);
                return Err(Self::classify_cli_error(error_msg));
            }
        }

        let cleaned = Self::clean_message_detailed(output.stdout.trim());
        let message = cleaned.message;

        if message.is_empty() {
            // stderr にヒントがあればそれも含める。ただし生の stderr は貼らない:
            // Codex は "Reading prompt from stdin..." に続けてプロンプト全文
            // (= staged diff)を stderr へエコーするため、全文を埋め込むと
            // 端末と生成ログの `error` に diff が流れ込む。`error` は詳細度
            // (`content = "metadata"`)の振り分け対象外なので、そこでは止まらない。
            if !stderr_str.trim().is_empty() {
                return Err(AppError::AiProviderEmptyResponse(format!(
                    "{} returned an empty response (stderr: {})",
                    provider.name(),
                    Self::provider_diagnostic(stderr_str, provider, prompt)
                )));
            }
            return Err(AppError::AiProviderEmptyResponse(format!(
                "{} returned an empty response",
                provider.name()
            )));
        }

        Ok(CleanedResponse {
            message,
            envelope_tag: cleaned.envelope_tag,
        })
    }

    /// 起動時のエラーは平文で返ることがある。正常終了時は JSON の結果だけを採用する。
    fn claude_result_text(
        status: ExitStatus,
        stdout: &str,
        stderr: &str,
    ) -> Result<String, AppError> {
        let stdout = stdout.trim();
        // --verbose と json を併用した場合はイベント配列の末尾に結果が入る。
        let reply = serde_json::from_str::<serde_json::Value>(stdout)
            .ok()
            .and_then(|json| match json {
                serde_json::Value::Array(mut events) => events.pop(),
                result => Some(result),
            })
            .and_then(|json| serde_json::from_value::<ClaudeResult>(json).ok());
        if let Some(reply) = reply {
            if reply.kind != "result" {
                return Err(AppError::AiProviderError(
                    "Claude returned an unexpected JSON response".into(),
                ));
            }
            if reply.stop_reason.as_deref() == Some("refusal") {
                return Err(AppError::AiProviderInputError(
                    "Claude declined to generate a message".into(),
                ));
            }
            if reply.stop_reason.as_deref() == Some("max_tokens") {
                return Err(AppError::AiProviderInputError(
                    "Claude reached its output token limit".into(),
                ));
            }
            if reply.is_error || reply.subtype != "success" {
                let detail = reply
                    .errors
                    .iter()
                    .find(|s| !s.trim().is_empty())
                    .or(reply.result.as_ref())
                    .map_or(reply.subtype.as_str(), String::as_str);
                return Err(Self::classify_cli_error(Self::extract_error(
                    detail,
                    &AiProvider::Claude,
                )));
            }
            if status.success() {
                return Ok(reply.result.unwrap_or_default());
            }
        } else if status.success() {
            if stdout.is_empty() {
                return Ok(String::new());
            }
            return Err(AppError::AiProviderError(
                "Claude did not return a JSON result".into(),
            ));
        } else if stderr.trim().is_empty() && !stdout.starts_with(['{', '[']) {
            return Err(Self::classify_cli_error(Self::extract_error(
                stdout,
                &AiProvider::Claude,
            )));
        }
        Err(Self::classify_cli_error(Self::extract_error(
            stderr,
            &AiProvider::Claude,
        )))
    }

    /// CLI の診断行だけを判定する。プロンプトや正常なコミット文は検索しない。
    fn classify_cli_error(message: String) -> AppError {
        use std::sync::LazyLock;
        static REJECTED_MODEL: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(concat!(
                r#"\bmodel\s+(?:(?:"[^"]+"|'[^']+'|`[^`]+`|\S+)\s+)?"#,
                r"(?:(?:is|was|has been)\s+)?",
                r"(?:not found|not supported|not available|no longer available|does not exist|retired|decommissioned)\b",
            )).unwrap()
        });
        let lower = message.to_ascii_lowercase();
        let unavailable = [
            "invalid model selection",
            "model unavailable",
            "unknown model",
            "unsupported model",
            "model_not_found",
            "providermodelnotfounderror",
            "not a valid model",
            "unrecognized model",
        ]
        .iter()
        .any(|reason| lower.contains(reason))
            || REJECTED_MODEL.is_match(&lower)
            || (lower.contains("selected model") && lower.contains("may not exist"));
        if unavailable {
            AppError::AiModelUnavailable(message)
        } else {
            AppError::AiProviderError(message)
        }
    }

    fn extract_opencode_error(stderr: &str) -> String {
        use std::sync::LazyLock;

        static ANSI_COLOR: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap());
        static JSON_HEADER: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(?mi)^[ \t]*error:[ \t]*\{").unwrap());

        let stderr = ANSI_COLOR.replace_all(stderr, "");
        // OpenCode は "Error: {" に続けて JSON を出す。ログ全体ではなく診断の項目だけを表示する。
        for header in JSON_HEADER.find_iter(&stderr) {
            let Some(Ok(error)) = serde_json::Deserializer::from_str(&stderr[header.end() - 1..])
                .into_iter::<serde_json::Value>()
                .next()
            else {
                continue;
            };
            let name = error["name"].as_str();
            let message = error["data"]["message"]
                .as_str()
                .or_else(|| error["message"].as_str());
            let detail = [name, message]
                .into_iter()
                .flatten()
                .filter_map(|text| text.lines().map(str::trim).find(|line| !line.is_empty()))
                .collect::<Vec<_>>()
                .join(": ");
            if !detail.is_empty() {
                return match error["data"]["ref"].as_str() {
                    Some(reference)
                        if reference.starts_with("err_")
                            && reference
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || c == '_') =>
                    {
                        format!("{detail} ({reference})")
                    }
                    _ => detail,
                };
            }
        }

        stderr
            .lines()
            .map(str::trim)
            .find(|line| {
                let lower = line.to_ascii_lowercase();
                lower.contains("error") || lower.contains("failed")
            })
            .or_else(|| stderr.lines().map(str::trim).find(|line| !line.is_empty()))
            .unwrap_or("opencode request failed")
            .to_string()
    }

    /// stderrからエラーメッセージを抽出
    pub(super) fn extract_error(stderr: &str, provider: &AiProvider) -> String {
        match provider {
            AiProvider::Antigravity => {
                // 旧 Gemini CLI 由来の `[API Error: ...]` パターンが Antigravity でも残っている可能性に備えて優先的に拾う。
                for line in stderr.lines() {
                    if line.starts_with("[API Error:") {
                        return line.to_string();
                    }
                }
                // "critical error" / "Error:" を含む行
                for line in stderr.lines() {
                    let trimmed = line.trim();
                    if trimmed.contains("critical error")
                        || trimmed.contains("Error:")
                        || trimmed.starts_with("error:")
                    {
                        return trimmed.to_string();
                    }
                }
                // 最後の手段として最初の非空行
                stderr
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("Antigravity CLI request failed")
                    .to_string()
            }
            AiProvider::Codex => {
                // Codex CLI: "ERROR:" で始まる行を優先的に探す
                // 例: "ERROR: Your access token could not be refreshed..."
                //
                // ここも 2 段目・3 段目と同じく末尾から探す。stderr の前半は
                // プロンプトのエコー(下のコメント参照)で、agent context や diff の中に
                // 行頭 "ERROR:" があればそれを実際の失敗理由より先に拾ってしまう。
                for line in stderr.lines().rev() {
                    let trimmed = line.trim();
                    if trimmed.starts_with("ERROR:") {
                        return trimmed.to_string();
                    }
                }
                // "error" を含む行を探す（小文字も含む）。
                //
                // Codex は "Reading prompt from stdin..." に続けてプロンプト全文
                // (= staged diff)を stderr へエコーする。先頭から探すと、diff の中の
                // "error"(`std::io::Error` を含む行など、ごく普通に現れる)を
                // 実際の失敗理由より先に拾ってしまう。実際の失敗はエコーの後ろに出るので、
                // 3 段目のフォールバックと同じく末尾から探し、エコーの目印行は読み飛ばす。
                for line in stderr.lines().rev() {
                    let trimmed = line.trim();
                    if trimmed.starts_with("Reading prompt") {
                        continue;
                    }
                    let lower = trimmed.to_lowercase();
                    if lower.contains("error") && !lower.contains("reconnecting") {
                        return trimmed.to_string();
                    }
                }
                // 最後の非空行を返す（情報メッセージを避ける）
                stderr
                    .lines()
                    .rev()
                    .find(|l| {
                        let t = l.trim();
                        !t.is_empty()
                            && !t.starts_with("Reading prompt")
                            && !t.starts_with("Reconnecting")
                    })
                    .unwrap_or("Codex API request failed")
                    .to_string()
            }
            AiProvider::Claude => {
                // 最初の非空行またはジェネリックメッセージを返す
                stderr
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("API request failed")
                    .to_string()
            }
            AiProvider::Opencode => Self::extract_opencode_error(stderr),
            AiProvider::Grok => {
                // grok CLI: clap 由来のエラーは `error:` プレフィックス、認証系は
                // "You need to login" / "Rate limit" / "unauthorized" などが出やすい。
                // まず error/failed を含む行を優先し、無ければ最初の非空行を返す。
                for line in stderr.lines() {
                    let trimmed = line.trim();
                    let lower = trimmed.to_lowercase();
                    if lower.contains("error") || lower.contains("failed") {
                        return trimmed.to_string();
                    }
                }
                stderr
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("Grok CLI request failed")
                    .to_string()
            }
            AiProvider::AppleIntelligence => {
                // apple-ai: "Error:" で始まる行を探す
                for line in stderr.lines() {
                    let trimmed = line.trim();
                    if trimmed.starts_with("Error:") {
                        return trimmed.to_string();
                    }
                }
                stderr
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("Apple Intelligence request failed")
                    .to_string()
            }
            AiProvider::Api(_) => unreachable!("API providers do not have subprocess output"),
        }
    }
}
