use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use colored::Colorize;

use super::api::ApiProvider;
#[cfg(all(target_os = "macos", feature = "apple-ai"))]
use super::apple::{AppleOutcome, AppleRequest};
use super::process::TempFile;
use super::prompt::{CleanedResponse, CommitPrompt, PromptCache, PromptInput};
use crate::config::{
    ApiKeys, CLAUDE_API_MODEL, Config, ModelsConfig, OPENAI_API_MODEL, ProviderStep,
    canonical_provider_key,
};
#[cfg(all(target_os = "macos", feature = "apple-ai"))]
use crate::devlog::TokenUsageRecord;
use crate::devlog::{AttemptRecord, DevLog, Input};
use crate::error::AppError;
use crate::git::CHANGE_OVERVIEW_HEADER;
use crate::state::State;

/// AIプロバイダーの種類
#[derive(Debug, Clone, Copy)]
pub enum AiProvider {
    /// Antigravity CLI (`agy`). 旧 `gemini` CLI の後継 (2026-05-13 公開、旧 CLI は 2026-06-18 終了)。
    Antigravity,
    Codex,
    Claude,
    Opencode,
    /// Grok Build TUI (`grok`) を叩くエージェント CLI。
    Grok,
    AppleIntelligence,
    Api(ApiProvider),
}

/// 1 回の呼び出しに使う制限時間の上限(1 年)。
///
/// 期限は現在時刻に足して求めるため、`u64` の最大値に近い設定では足し算があふれる。
/// API の通信ライブラリはそこで異常終了し、Apple Intelligence は必ず失敗する。
const MAX_PROVIDER_TIMEOUT_SECONDS: u64 = 365 * 24 * 60 * 60;

impl AiProvider {
    /// `-p` と設定の `providers` に書ける名前。誤った名前を知らせる文面に使う。
    pub const VALID_NAMES: &'static str = "antigravity (alias: agy, gemini), codex, claude, \
         opencode, grok, apple-intelligence, openai-api, claude-api";

    fn model_in(self, models: &ModelsConfig) -> &str {
        match self {
            Self::Antigravity => &models.antigravity,
            Self::Codex => &models.codex,
            Self::Claude => &models.claude,
            Self::Opencode => &models.opencode,
            Self::Grok => &models.grok,
            Self::AppleIntelligence => "",
            Self::Api(ApiProvider::OpenAi) => &models.openai_api,
            Self::Api(ApiProvider::Claude) => &models.claude_api,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            AiProvider::Antigravity => "Antigravity CLI",
            AiProvider::Codex => "Codex CLI",
            AiProvider::Claude => "Claude Code",
            AiProvider::Opencode => "opencode",
            AiProvider::Grok => "Grok CLI",
            AiProvider::AppleIntelligence => "Apple Intelligence",
            AiProvider::Api(provider) => provider.name(),
        }
    }

    pub(super) fn command(&self) -> &'static str {
        match self {
            AiProvider::Antigravity => "agy",
            AiProvider::Codex => "codex",
            AiProvider::Claude => "claude",
            AiProvider::Opencode => "opencode",
            AiProvider::Grok => "grok",
            AiProvider::AppleIntelligence => "apple-ai",
            AiProvider::Api(_) => unreachable!("API providers do not have a CLI command"),
        }
    }

    /// 設定ファイルで使用するキー名（状態管理にも使用）
    pub fn config_key(&self) -> &'static str {
        match self {
            AiProvider::Antigravity => "antigravity",
            AiProvider::Codex => "codex",
            AiProvider::Claude => "claude",
            AiProvider::Opencode => "opencode",
            AiProvider::Grok => "grok",
            AiProvider::AppleIntelligence => "apple-ai",
            AiProvider::Api(provider) => provider.config_key(),
        }
    }

    /// 文字列からプロバイダーを解析
    ///
    /// `"gemini"` は旧 CLI 名の後方互換エイリアスとして `Antigravity` にマップする。
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            // "gemini" は 2026-06-18 に廃止される旧 CLI 名。後方互換のため Antigravity にマップする。
            "antigravity" | "agy" | "gemini" => Some(AiProvider::Antigravity),
            "codex" => Some(AiProvider::Codex),
            "claude" => Some(AiProvider::Claude),
            "opencode" => Some(AiProvider::Opencode),
            "grok" => Some(AiProvider::Grok),
            "apple-intelligence" | "apple_intelligence" => Some(AiProvider::AppleIntelligence),
            "openai-api" => Some(AiProvider::Api(ApiProvider::OpenAi)),
            "claude-api" => Some(AiProvider::Api(ApiProvider::Claude)),
            _ => None,
        }
    }

    /// 入力文字列が旧 `gemini` エイリアスかどうかを返す。debug 警告などに利用する。
    pub fn is_legacy_gemini_alias(s: &str) -> bool {
        s.eq_ignore_ascii_case("gemini")
    }
}

/// プロバイダー呼び出しの生出力(生成ログ用)
///
/// 呼び出しがエラーで終わっても、そこまでに読めた出力は残したいので、
/// 戻り値ではなく出力引数で受け取る。
#[derive(Debug, Default)]
pub(super) struct CapturedOutput {
    pub(super) stdout: String,
    pub(super) stderr: String,
}

/// フォールバック機能付きのAIサービス
pub struct AiService {
    /// フォールバックチェーン。各ステップは provider/model/command/env を持つ。
    steps: Vec<ProviderStep>,
    language: String,
    pub(super) models: ModelsConfig,
    pub(super) codex_reasoning_effort: String,
    openai_api_effort: String,
    claude_api_effort: String,
    api_keys: ApiKeys,
    pub(super) timeout_seconds: u64,
    pub(super) debug: bool,
    /// デバッグ出力を stdout ではなく stderr へ流すか。
    ///
    /// `--generate-for` は「stdout には生成メッセージのみ」が契約なので、そのモードだけ
    /// true にする。進捗表示の抑制(`--quiet`)とは別の軸で、混ぜると
    /// 「AI Prompt は stdout、AI Provider Command は stderr」という食い違いが起きる。
    pub(super) debug_to_stderr: bool,
    provider_override: bool,
    /// 設定ファイル中に旧 `gemini` エイリアス、または `[models] gemini` の指定が
    /// 残っていた場合に立つフラグ。debug 出力時に注意を促す。
    legacy_gemini_alias_detected: bool,
    /// ai-usage 連携時に fallback chain を絞り込んだ判定ログ(debug 出力用)。
    /// snapshot 取得の可否と、各 step の keep/skip 理由を 1 行ずつ保持する。
    /// `set_debug(true)` 呼び出し時に一度だけ出力してクリアする。
    ai_usage_notes: Vec<String>,
    /// ai-usage フィルタが「実行成功」かつ「全 step を OverThreshold で除外」した場合に
    /// 立つフラグ。true のときは default_steps() へのフォールバックを行わず、
    /// `verify_installation` で `AppError::AiUsageError` として上位に伝える。
    /// snapshot 取得失敗(fail-open)や、そもそも入力 step が 0 件のケースは含まない。
    ai_usage_gate_blocked: bool,
    /// 開発者向け生成ログ(`[dev_log] enabled = true` のときだけ Some)。
    /// App と共有し、プロバイダー呼び出しごとに試行を記録する。
    dev_log: Option<Rc<DevLog>>,
}

impl AiService {
    /// デフォルトのフォールバックチェーンを返す(プロバイダー名のみのステップ)。
    fn default_steps() -> Vec<ProviderStep> {
        let mut steps = vec![
            ProviderStep::from_provider("opencode"),
            ProviderStep::from_provider("grok"),
            ProviderStep::from_provider("antigravity"),
            ProviderStep::from_provider("codex"),
            ProviderStep::from_provider("claude"),
        ];
        if cfg!(all(target_os = "macos", feature = "apple-ai")) {
            steps.push(ProviderStep::from_provider("apple-intelligence"));
        }
        steps
    }

    /// 設定からAiServiceを作成
    pub fn from_config(config: &Config) -> Self {
        let steps: Vec<ProviderStep> = config.providers.clone();

        // providers に旧 "gemini" エイリアスが残っているかをチェック。
        // 互換のため受理するが、debug 出力時に「antigravity に正規化される」旨を伝える。
        // ([models] gemini は読み込み時に antigravity へ昇格済みで、ここでは区別できない)
        let legacy_gemini_alias_detected = steps
            .iter()
            .any(|s| AiProvider::is_legacy_gemini_alias(&s.provider));

        // 状態を読み込んで、クールダウン中のステップを末尾へ降格する
        let reordered = if let Ok(state) = State::load() {
            state.reorder_steps(steps, config.provider_cooldown_minutes)
        } else {
            steps
        };

        // provider が解決できるステップだけを残す(不明な provider 名は除外)。
        // 黙って外すと、名前の書き間違いに気付けないまま、設定していない既定のチェーンへ
        // 差分が送られる。hook から --quiet で動かしていても気付けるよう必ず知らせる。
        let (steps, unknown): (Vec<ProviderStep>, Vec<ProviderStep>) = reordered
            .into_iter()
            .partition(|s| AiProvider::from_str(&s.provider).is_some());
        if !unknown.is_empty() {
            let names: Vec<String> = unknown
                .iter()
                .map(|s| format!("'{}'", s.provider))
                .collect();
            let fallback = if steps.is_empty() {
                "使えるプロバイダーが残らないため、-p の指定が無ければ既定のチェーンを使います。"
            } else {
                ""
            };
            eprintln!(
                "{}",
                format!(
                    "警告: providers の {} は使えない名前なので飛ばします。{fallback}有効な名前: {}",
                    names.join("、"),
                    AiProvider::VALID_NAMES
                )
                .yellow()
            );
        }

        // ai-usage 連携: `[ai_usage] enabled = true` のとき、5h/weekly 残量が閾値超過の
        // step を chain から除外する。snapshot 取得失敗や account 不一致は fail-open
        // (chain は元のまま + debug 用のログを残す)なので、連携が壊れても commit は
        // 従来どおり動く。ただし snapshot 取得成功後、全 step が OverThreshold で
        // 除外された場合は `gate_blocked = true` を立て、`default_steps()` に戻さず、
        // `verify_installation` で明示エラーにする(fallback すると閾値超過の step が
        // 結果的に呼ばれ、ai-usage gate の意味が消えるため)。
        let (steps, ai_usage_notes, ai_usage_gate_blocked) =
            Self::apply_ai_usage_filter(steps, config.ai_usage.as_ref());

        // ai-usage が積極的に空にした場合はフォールバックしない。それ以外(config に
        // provider が無い、全て unknown、fail-open で snapshot 取得失敗など)は
        // 従来どおりデフォルト chain へフォールバックする。
        let steps = if steps.is_empty() && !ai_usage_gate_blocked {
            Self::default_steps()
        } else {
            steps
        };

        Self {
            steps,
            language: config.language.clone(),
            models: config.models.clone(),
            codex_reasoning_effort: config.codex_reasoning_effort.clone(),
            openai_api_effort: config.openai_api_effort.clone(),
            claude_api_effort: config.claude_api_effort.clone(),
            api_keys: config.api_keys.clone(),
            timeout_seconds: config
                .provider_timeout_seconds
                .min(MAX_PROVIDER_TIMEOUT_SECONDS),
            debug: false,
            debug_to_stderr: false,
            provider_override: false,
            legacy_gemini_alias_detected,
            ai_usage_notes,
            ai_usage_gate_blocked,
            dev_log: None,
        }
    }

    /// `[ai_usage]` 設定にもとづき step 列をフィルタする。
    ///
    /// 返り値:
    /// - 1: フィルタ後の step 列
    /// - 2: debug 用のメッセージ(空でなければ、デバッグ出力を有効にしたときに表示する)
    /// - 3: `gate_blocked` — 「snapshot 取得成功 & 入力 step は 1 件以上 & 全て
    ///   OverThreshold で除外」のときだけ true。fail-open (snapshot 取得失敗、
    ///   config 未設定、無効) や 入力 step が空のケースは false。
    fn apply_ai_usage_filter(
        steps: Vec<ProviderStep>,
        usage_cfg: Option<&crate::config::AiUsageConfig>,
    ) -> (Vec<ProviderStep>, Vec<String>, bool) {
        let Some(cfg) = usage_cfg else {
            return (steps, Vec::new(), false);
        };
        if !cfg.enabled
            || steps.iter().all(|step| {
                matches!(
                    AiProvider::from_str(&step.provider),
                    Some(AiProvider::Api(_))
                )
            })
        {
            return (steps, Vec::new(), false);
        }

        let mut notes: Vec<String> = Vec::new();
        let snapshot = match crate::ai_usage::fetch_snapshot(cfg) {
            Ok(s) => s,
            Err(e) => {
                notes.push(format!(
                    "ai-usage snapshot unavailable: {e} (fallback chain unchanged)"
                ));
                return (steps, notes, false);
            }
        };
        Self::apply_ai_usage_filter_with_snapshot(steps, cfg, &snapshot, notes)
    }

    /// snapshot 取得後の評価ロジックを外出しした部分(テストから直接呼ぶ用)。
    fn apply_ai_usage_filter_with_snapshot(
        steps: Vec<ProviderStep>,
        cfg: &crate::config::AiUsageConfig,
        snapshot: &crate::ai_usage::AiUsageSnapshot,
        mut notes: Vec<String>,
    ) -> (Vec<ProviderStep>, Vec<String>, bool) {
        notes.push(format!(
            "ai-usage snapshot loaded ({} accounts, window={:?}, threshold={}%)",
            snapshot.accounts().len(),
            cfg.window,
            cfg.threshold_percent
        ));

        let input_len = steps.len();
        let mut kept = Vec::with_capacity(input_len);
        for step in steps {
            if matches!(
                AiProvider::from_str(&step.provider),
                Some(AiProvider::Api(_))
            ) {
                kept.push(step);
                continue;
            }
            let decision = snapshot.evaluate(&step, cfg.window, cfg.threshold_percent);
            let label = Self::step_debug_label(&step);
            let (verb, extra) = match &decision {
                crate::ai_usage::UsageDecision::Usable { .. } => ("keep", ""),
                crate::ai_usage::UsageDecision::NoAccount { .. } => {
                    ("keep", " (no ai-usage match)")
                }
                crate::ai_usage::UsageDecision::OverThreshold { .. } => ("skip", ""),
            };
            notes.push(format!("{verb} {label}{extra}: {}", decision.reason()));
            if decision.is_usable() {
                kept.push(step);
            }
        }

        let gate_blocked = input_len > 0 && kept.is_empty();
        if gate_blocked {
            notes.push(
                "all configured steps filtered out by ai-usage; aborting instead of falling back \
                 to default chain (gate would otherwise be bypassed)"
                    .to_string(),
            );
        }
        (kept, notes, gate_blocked)
    }

    /// ai-usage debug 表示用の 1 行ラベル(provider + profile/group 明示 + account hint)。
    ///
    /// group まで出すのは、同一 profile の複数 step (Antigravity のモデル系統別プール等) を
    /// debug 出力で見分けられるようにするため。
    fn step_debug_label(step: &ProviderStep) -> String {
        let mut label = step.provider.clone();
        let mut parts: Vec<String> = Vec::new();
        if let Some(profile) = step.ai_usage_profile.as_deref() {
            parts.push(format!("profile={profile}"));
        } else if let Some(hint) = step.account_hint() {
            parts.push(format!("env={hint}"));
        }
        if let Some(group) = step.ai_usage_group.as_deref() {
            parts.push(format!("group={group}"));
        }
        if !parts.is_empty() {
            label.push_str(&format!("({})", parts.join(", ")));
        }
        label
    }

    /// デフォルトのフォールバック順序でAiServiceを作成
    pub fn new() -> Self {
        Self {
            steps: Self::default_steps(),
            language: "Japanese".to_string(),
            models: ModelsConfig::default(),
            codex_reasoning_effort: "low".to_string(),
            openai_api_effort: String::new(),
            claude_api_effort: String::new(),
            api_keys: ApiKeys::default(),
            timeout_seconds: 60, // デフォルト60秒（Config::defaultと同値）
            debug: false,
            debug_to_stderr: false,
            provider_override: false,
            legacy_gemini_alias_detected: false,
            ai_usage_notes: Vec::new(),
            ai_usage_gate_blocked: false,
            dev_log: None,
        }
    }

    /// デバッグモードを設定。
    ///
    /// 旧 `gemini` エイリアスや `[models] gemini` が残っている設定を検出していた場合、
    /// または ai-usage 連携で fallback chain の絞り込み結果があれば、この呼び出しの
    /// タイミングで一度だけ表示する。
    ///
    /// これらは `--debug` のときだけ出る情報なので、他のデバッグ出力と同じ宛先に流す。
    /// そのため呼び出し側は `set_debug_to_stderr` を先に済ませておくこと。
    pub fn set_debug(&mut self, debug: bool) {
        self.debug = debug;
        if debug && self.legacy_gemini_alias_detected {
            Self::emit_debug_line(
                self.debug_to_stderr,
                &"[git-sc] notice: 'gemini' is a legacy alias for the Antigravity CLI ('agy') and is \
                 normalized to 'antigravity'. Prefer writing 'antigravity' (and [models] antigravity) instead."
                    .yellow()
                    .to_string(),
            );
            // 通知は一度だけで十分
            self.legacy_gemini_alias_detected = false;
        }
        if debug && !self.ai_usage_notes.is_empty() {
            Self::emit_debug_line(
                self.debug_to_stderr,
                &"[git-sc] ai-usage filter:".dimmed().to_string(),
            );
            for note in &self.ai_usage_notes {
                Self::emit_debug_line(self.debug_to_stderr, &format!("  {}", note.dimmed()));
            }
            self.ai_usage_notes.clear();
        }
    }

    /// デバッグ出力の宛先を stderr に切り替える(`--generate-for` 専用)。
    ///
    /// stdout を生成メッセージ専用に保つためのもので、`--quiet` による進捗抑制とは
    /// 別物。`--quiet` でここを true にすると、デバッグ出力の一部だけが stderr に
    /// 逃げて出力先がブロックごとに食い違う。
    pub fn set_debug_to_stderr(&mut self, to_stderr: bool) {
        self.debug_to_stderr = to_stderr;
    }

    /// 生成ログを紐付ける(App と共有し、プロバイダー呼び出しごとに試行を記録する)
    pub fn set_dev_log(&mut self, dev_log: Rc<DevLog>) {
        self.dev_log = Some(dev_log);
    }

    /// 生成ログの `provider_plan` に載せる step のラベル
    ///
    /// `name` があればそれを、無ければ provider(+ 設定されたモデル)を使う。
    /// `cooldown_key` は env の値まで含む(資格情報が混ざりうる)ので使わない。
    fn step_plan_label(step: &ProviderStep) -> String {
        if let Some(name) = &step.name {
            return name.clone();
        }
        let provider = canonical_provider_key(&step.provider);
        match step
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            Some(model) => format!("{provider}({model})"),
            None => provider.to_string(),
        }
    }

    /// 直前の試行の判定結果と採否を生成ログへ書き戻す(ログ無効なら何もしない)
    fn update_dev_log_attempt(
        &self,
        message: Option<String>,
        findings: Vec<String>,
        decision: &str,
    ) {
        if let Some(dev_log) = &self.dev_log {
            dev_log.update_last_attempt(message, findings, decision);
        }
    }

    /// Apple Intelligence のネイティブ呼び出しを試行として記録する
    ///
    /// サブプロセスを介さないので生の応答は捕捉できない。整形後のメッセージと
    /// 所要時間、そして framework が報告したトークン実測値を、他プロバイダーと
    /// 同じ形で残す。
    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    fn record_native_attempt(
        &self,
        provider: &AiProvider,
        step: &ProviderStep,
        model: &str,
        retry: u32,
        duration_ms: u64,
        result: &Result<AppleOutcome, AppError>,
    ) {
        let Some(dev_log) = &self.dev_log else {
            return;
        };
        dev_log.record_attempt(AttemptRecord {
            index: dev_log.attempt_count(),
            provider: canonical_provider_key(&step.provider).to_string(),
            step_label: Self::step_label(provider, step, model),
            model: model.to_string(),
            env_keys: step.env.keys().cloned().collect(),
            retry,
            duration_ms,
            raw_stdout: None,
            raw_stdout_bytes: 0,
            raw_stdout_truncated_by_logger: false,
            stderr_excerpt: None,
            stderr_bytes: 0,
            envelope_tag: result
                .as_ref()
                .ok()
                .and_then(|outcome| outcome.cleaned.envelope_tag.clone()),
            message: result
                .as_ref()
                .ok()
                .map(|outcome| outcome.cleaned.message.clone()),
            findings: Vec::new(),
            decision: if result.is_ok() { "pending" } else { "error" }.to_string(),
            error: result.as_ref().err().map(|e| e.to_string()),
            token_usage: result.as_ref().ok().map(|outcome| TokenUsageRecord {
                context_tokens: outcome.usage.context_tokens,
                measured_input_tokens: outcome.usage.measured_input_tokens,
                response_limit_tokens: outcome.usage.response_limit_tokens,
                input_tokens: outcome.usage.input_tokens,
                output_tokens: outcome.usage.output_tokens,
                compacted: outcome.usage.compacted,
            }),
        });
    }

    /// Apple Intelligence のステップを 1 回実行する(fm-rs のネイティブ呼び出し)
    ///
    /// 試行の記録と、diff を縮約したときの警告までを行い、整形後の応答を返す。
    /// 再試行・フォールバックの判断は呼び出し側のループが CLI プロバイダーと共通で行う。
    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    fn call_apple_step(
        &self,
        provider: &AiProvider,
        step: &ProviderStep,
        model: &str,
        request: &AppleRequest<'_>,
        retry: u32,
        silent: bool,
    ) -> Result<CleanedResponse, AppError> {
        let started = Instant::now();
        let outcome = Self::call_apple_intelligence_native(request);
        // ネイティブ呼び出しはサブプロセスを介さないため生の応答を捕捉できない。
        // 整形後のメッセージとトークン実測値だけでも試行として残す
        self.record_native_attempt(
            provider,
            step,
            model,
            retry,
            started.elapsed().as_millis() as u64,
            &outcome,
        );
        // 縮約が起きたら黙って進めない。生成されたメッセージが diff の
        // 一部しか見ていないことになるので、ユーザーが確認時に判断できる
        // ようにする
        if !silent
            && let Ok(outcome) = &outcome
            && outcome.usage.compacted
        {
            eprintln!(
                "  {} diff が Apple Intelligence のコンテキスト上限 ({} トークン) を超えたため、ファイル一覧を残して縮約しました",
                "⚠".yellow(),
                outcome.usage.context_tokens
            );
        }
        outcome.map(|outcome| outcome.cleaned)
    }

    /// プロバイダーを手動指定で上書き（フォールバックなし、失敗記録スキップ）
    ///
    /// 単一ステップ・モデル/env 未指定で上書きする。provider 名は from_str が解決できる
    /// 正規名(例: AppleIntelligence は "apple-intelligence")を使う。
    pub fn set_provider_override(&mut self, provider: AiProvider) {
        let provider_name = canonical_provider_key(provider.config_key());
        self.steps = vec![ProviderStep::from_provider(provider_name)];
        self.provider_override = true;
        // ai-usage の判定は「設定に書かれたチェーンの各ステップ」に対して下したもの。
        // 明示指定はそのチェーンを丸ごと差し替えるため、ここで指定されたステップは
        // 一度も評価されていない。フラグを残すと `verify_installation` が
        // 「全 provider が閾値超過」として弾き、`-p` で回避する手段が無くなる。
        // gate は「このチェーンを呼ぶ価値があるか」の判断であって、ユーザーの明示指定を
        // 覆すためのものではない(cooldown を `provider_override` で無視するのと同じ理由)。
        self.ai_usage_gate_blocked = false;
    }

    /// この失敗でステップをクールダウンさせるべきか
    ///
    /// クールダウンは「このプロバイダーは今使えない」を意味するので、プロンプトの
    /// 内容で決まる失敗(コンテキスト上限超過・ガードレール拒否・非対応言語)を
    /// 含めてはいけない。たまたま大きい 1 コミットのせいでプロバイダーが 1 時間
    /// 止まると、そのあとの小さな diff まで巻き添えになる。正常終了した空応答も、
    /// 打ち切り応答と同じく確率的に起きる 1 回の外れなので対象外にする。
    pub(super) fn should_record_failure(error: &AppError) -> bool {
        !matches!(
            error,
            AppError::AiProviderInputError(_) | AppError::AiProviderEmptyResponse(_)
        )
    }

    /// ステップの失敗を記録
    fn record_provider_failure(&self, step: &ProviderStep) {
        // クールダウンの保存が失敗しても、次のプロバイダーへ進む。
        let _ = State::persist_failure(step);
    }

    /// 言語設定を上書き
    pub fn set_language(&mut self, language: String) {
        self.language = language;
    }

    /// 言語設定を取得
    pub fn language(&self) -> &str {
        &self.language
    }

    /// 少なくとも1つのステップが実行可能であることを確認
    pub fn verify_installation(&self) -> Result<(), AppError> {
        // ai-usage フィルタが全 step を除外したときは、default chain へ戻さない代わりに
        // ここで明示エラーを返す(default に戻すと閾値超過の provider が結局呼ばれて
        // gate の意味が消えるため)。config 未設定や snapshot 取得失敗 (fail-open) では
        // このフラグは立たない。
        if self.ai_usage_gate_blocked {
            return Err(AppError::AiUsageError(
                "設定した全 provider が ai-usage の閾値(threshold_percent)を超えているため、\
                 実行できるアカウントがありません。しばらく待ってから再実行するか、\
                 [ai_usage].threshold_percent を見直してください。詳細は --debug で確認できます。"
                    .to_string(),
            ));
        }
        // Apple Intelligence だけは PATH 上のバイナリではなく OS の機能なので、
        // `is_step_installed` は feature の有無(コンパイル時)しか見られない。
        // 他に実行できるステップが 1 つも無いときに限り、実際にこの Mac でモデルが
        // 使えるかをランタイムに問い合わせる。常に問い合わせないのは、CLI プロバイダー
        // だけで完結する実行にモデル初期化のコストを載せないため。
        let mut apple_candidate = false;
        let mut missing_api_keys = Vec::new();
        for step in &self.steps {
            let Some(provider) = AiProvider::from_str(&step.provider) else {
                continue;
            };
            if !self.is_step_installed(step, &provider) {
                if let AiProvider::Api(api) = provider
                    && !missing_api_keys.contains(&api.key_env())
                {
                    missing_api_keys.push(api.key_env());
                }
                continue;
            }
            if matches!(provider, AiProvider::AppleIntelligence) {
                apple_candidate = true;
                continue;
            }
            return Ok(());
        }
        if apple_candidate {
            let result = Self::check_apple_runtime();
            if result.is_ok() || missing_api_keys.is_empty() {
                return result;
            }
        }
        if !missing_api_keys.is_empty() {
            return Err(AppError::AiProviderInputError(format!(
                "API キーをグローバル設定の [api_keys]、api_keys_file、または環境変数 {} で指定してください。",
                missing_api_keys.join(" / ")
            )));
        }
        Err(AppError::NoAiProviderInstalled)
    }

    /// Apple Intelligence がこの環境で実際に使えるか
    ///
    /// feature が無効なビルドではそもそも `is_step_installed` が false を返すので
    /// ここには来ないが、型を揃えるために両方の実装を持つ。
    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    fn check_apple_runtime() -> Result<(), AppError> {
        Self::apple_runtime_available()
    }

    #[cfg(not(all(target_os = "macos", feature = "apple-ai")))]
    fn check_apple_runtime() -> Result<(), AppError> {
        Err(AppError::NoAiProviderInstalled)
    }

    /// ステップの実行バイナリがインストールされているかチェック。
    /// command 指定があればその先頭バイナリを、なければ provider 既定コマンドを調べる。
    fn is_step_installed(&self, step: &ProviderStep, provider: &AiProvider) -> bool {
        if let AiProvider::Api(api) = provider {
            return api.api_key(&self.api_keys).is_some();
        }
        // Apple Intelligence: apple-ai feature 有効時のみ利用可能（ランタイム可否は
        // verify_installation と実呼び出しで確認する）
        if matches!(provider, AiProvider::AppleIntelligence) {
            return cfg!(all(target_os = "macos", feature = "apple-ai"));
        }
        let bin = step
            .command
            .as_ref()
            .and_then(|c| c.first())
            .map(|s| s.as_str())
            .unwrap_or_else(|| provider.command());
        Self::is_binary_available(bin, &step.env)
    }

    /// 実行ファイルが PATH 上に存在するか。絶対/相対パスのラッパーも実在判定できる。
    fn is_binary_available(bin: &str, env: &std::collections::BTreeMap<String, String>) -> bool {
        Self::binary_paths(bin, env).next().is_some()
    }

    pub(super) fn binary_paths<'a>(
        bin: &'a str,
        env: &'a std::collections::BTreeMap<String, String>,
    ) -> impl Iterator<Item = std::path::PathBuf> + 'a {
        let dirs = if Path::new(bin).is_absolute() || Self::has_path_separator(bin) {
            vec![std::path::PathBuf::new()]
        } else {
            Self::search_env(env, "PATH")
                .map(|path| std::env::split_paths(&path).collect())
                .unwrap_or_default()
        };
        dirs.into_iter()
            .flat_map(move |dir| Self::binary_candidates(&dir, bin, env))
            .filter(|path| Self::is_executable_file(path))
    }

    fn search_env(
        env: &std::collections::BTreeMap<String, String>,
        key: &str,
    ) -> Option<std::ffi::OsString> {
        #[cfg(windows)]
        let value = env
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v);
        #[cfg(not(windows))]
        let value = env.get(key);
        value
            .map(std::ffi::OsString::from)
            .or_else(|| std::env::var_os(key))
    }

    fn has_path_separator(bin: &str) -> bool {
        bin.contains(std::path::MAIN_SEPARATOR) || (cfg!(windows) && bin.contains('/'))
    }

    fn is_executable_file(path: &Path) -> bool {
        let Ok(meta) = fs::metadata(path) else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.is_file() && meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            meta.is_file()
        }
    }

    fn binary_candidates(
        dir: &Path,
        bin: &str,
        env: &std::collections::BTreeMap<String, String>,
    ) -> Vec<std::path::PathBuf> {
        #[cfg(not(windows))]
        let _ = env;

        #[cfg(windows)]
        {
            let direct = dir.join(bin);
            if Path::new(bin).extension().is_some() {
                return vec![direct];
            }
            let pathext = Self::search_env(env, "PATHEXT")
                .map(|v| {
                    v.to_string_lossy()
                        .split(';')
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_else(|| {
                    vec![
                        ".COM".to_string(),
                        ".EXE".to_string(),
                        ".BAT".to_string(),
                        ".CMD".to_string(),
                    ]
                });
            std::iter::once(direct)
                .chain(
                    pathext
                        .into_iter()
                        .map(|ext| dir.join(format!("{bin}{ext}"))),
                )
                .collect()
        }
        #[cfg(not(windows))]
        {
            vec![dir.join(bin)]
        }
    }

    /// step に対して実際に使うモデルを解決する。
    /// step.model(非空) > [models].<provider> > 空文字列(=各 CLI 既定に委ねる)。
    pub(super) fn resolve_model<'a>(
        &'a self,
        provider: &AiProvider,
        step: &'a ProviderStep,
    ) -> &'a str {
        let model = step
            .model
            .as_deref()
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| provider.model_in(&self.models));
        match (provider, model) {
            (AiProvider::Api(ApiProvider::OpenAi), "") => OPENAI_API_MODEL,
            (AiProvider::Api(ApiProvider::Claude), "") => CLAUDE_API_MODEL,
            _ => model,
        }
    }

    /// ログ表示用のステップラベル(プロバイダー名 + モデル + アカウント識別)。
    fn step_label(provider: &AiProvider, step: &ProviderStep, model: &str) -> String {
        let mut label = provider.name().to_string();
        let model = (!model.is_empty()).then_some(model);
        let account = match provider {
            AiProvider::Api(_) => step.name.clone(),
            _ => step.account_hint(),
        };
        let detail = match (model, account) {
            (Some(m), Some(a)) => Some(format!("{m}, {a}")),
            (Some(m), None) => Some(m.to_string()),
            (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        if let Some(detail) = detail {
            label.push_str(&format!(" ({detail})"));
        }
        label
    }

    /// フォールバック付きで AI プロバイダーを使用してコミットメッセージを生成
    ///
    /// プレフィックス形式:
    /// - None: 自動判定（過去コミットから推論）
    /// - Some("conventional"): Conventional Commits形式
    /// - Some("none"): プレフィックスなし
    /// - Some(other): カスタム形式
    ///
    /// with_body: true の場合、本文（body）付きのコミットメッセージを生成
    /// silent: true の場合、進捗出力を抑制（サイレントモード）
    /// 返り値: (メッセージ, プロバイダー名)
    pub fn generate_commit_message(
        &self,
        diff: &str,
        recent_commits: &[String],
        prefix_type: Option<&str>,
        with_body: bool,
        silent: bool,
        agent_context: Option<&str>,
    ) -> Result<(String, &'static str), AppError> {
        let input = PromptInput {
            diff,
            recent_commits,
            language: self.language(),
            prefix_type,
            with_body,
            agent_context,
        };
        self.generate_commit_message_internal(input, silent)
    }

    /// diff に含まれる変更ファイル数(= diff ブロック数)を数える
    ///
    /// マージコミットの diff は combined diff になり、ブロック開始行は
    /// `diff --cc <path>` / `diff --combined <path>` で `diff --git` を 1 行も含まない。
    /// `diff --git` だけを数えると、マージコミットでは必ず 0 になり
    /// `diff_bytes` が正の値であることと矛盾した記録が残る。
    /// 行頭一致にしているのは、diff 本文中に現れる `+diff --git ...`
    /// (パッチファイル自体の変更など)を数えないため。
    fn count_diff_blocks(diff: &str) -> usize {
        Self::diff_file_entries(diff).count()
    }

    /// ログ集計と Apple の縮約で共用する、変更ファイルのヘッダー・要約行。
    pub(super) fn diff_file_entries(diff: &str) -> impl Iterator<Item = &str> {
        let has_overview = diff.starts_with(CHANGE_OVERVIEW_HEADER);
        diff.lines().filter(move |line| {
            if has_overview {
                return line.starts_with("[File] ");
            }
            line.starts_with("diff --git ")
                || line.starts_with("diff --cc ")
                || line.starts_with("diff --combined ")
                || line.starts_with("[Lockfile] ")
                || line.starts_with("[Binary] ")
        })
    }

    fn print_debug_prompt(&self, prompt: &str) {
        let separator = "─".repeat(50).dimmed();
        Self::emit_debug_line(
            self.debug_to_stderr,
            &format!(
                "\n{}\n{separator}\n{prompt}\n{separator}\n{}\n",
                "=== DEBUG: AI Prompt ===".yellow().bold(),
                "=== END DEBUG ===".yellow().bold(),
            ),
        );
    }

    /// 生成ログは最初に実際に送信した形式で残す。
    fn record_generation_input(&self, input: PromptInput<'_>, prompt: &str) {
        if let Some(dev_log) = &self.dev_log {
            dev_log.set_generation_input(
                Input {
                    diff_bytes: input.diff.len(),
                    diff_lines: input.diff.lines().count(),
                    files_changed: Self::count_diff_blocks(input.diff),
                    diff_digest: crate::devlog::digest(input.diff),
                    language: input.language.to_owned(),
                    prefix_mode: input.prefix_type.unwrap_or("auto").to_owned(),
                    recent_commits: input.recent_commits.to_vec(),
                    agent_context_bytes: input.agent_context.map_or(0, str::len),
                },
                prompt,
                // 予定していたチェーン。どの step まで到達したかを attempts と
                // 突き合わせられるようにする(env の値は資格情報を含みうるので入れない)
                self.steps.iter().map(Self::step_plan_label).collect(),
            );
        }
    }

    fn generate_commit_message_internal(
        &self,
        input: PromptInput<'_>,
        silent: bool,
    ) -> Result<(String, &'static str), AppError> {
        let mut last_error = None;
        let prompts = PromptCache::new(input);
        // 直前に送った指示。変わったときだけデバッグ表示する。
        let mut previous_prompt = None;
        // 応答を包んでいたタグ名を prefix として復元してよいかは、ステップに依らず決まる
        let expects_conventional =
            Self::expects_conventional_format(input.prefix_type, input.recent_commits);

        let defaults = ModelsConfig::default();
        for step in &self.steps {
            // provider が解決できないステップはスキップ(from_config で除外済みだが念のため)。
            let provider = match AiProvider::from_str(&step.provider) {
                Some(p) => p,
                None => continue,
            };
            if !self.is_step_installed(step, &provider) {
                continue;
            }

            let mut model = self.resolve_model(&provider, step);
            let bundled = provider.model_in(&defaults);

            if !silent {
                println!(
                    "  {} {}...",
                    "Using".dimmed(),
                    Self::step_label(&provider, step, model).cyan()
                );
            }

            // 同じモデルでの件名の再生成は、欠陥の種類が変わっても一度だけ。
            let mut retry_for = None;

            for retry in 0.. {
                let prompt = prompts.for_provider(provider, retry_for);
                if previous_prompt.is_none() {
                    self.record_generation_input(input, prompt.text());
                }
                if self.debug && previous_prompt != Some(prompt.text()) {
                    self.print_debug_prompt(prompt.text());
                }
                previous_prompt = Some(prompt.text());

                // Apple Intelligence: fm-rs feature 有効時はネイティブ呼び出し
                #[cfg(all(target_os = "macos", feature = "apple-ai"))]
                let result = if matches!(provider, AiProvider::AppleIntelligence) {
                    let request = AppleRequest {
                        prompt: prompt.text(),
                        input,
                        retry_for,
                        timeout: Duration::from_secs(self.timeout_seconds),
                    };
                    self.call_apple_step(&provider, step, model, &request, retry, silent)
                } else {
                    self.call_provider(&provider, step, model, prompt, retry)
                };
                #[cfg(not(all(target_os = "macos", feature = "apple-ai")))]
                let result = self.call_provider(&provider, step, model, prompt, retry);

                match result {
                    Ok(CleanedResponse {
                        message,
                        envelope_tag,
                    }) => {
                        if let Some(reason) =
                            Self::message_format_violation(&message, input.with_body)
                        {
                            self.update_dev_log_attempt(
                                Some(message),
                                vec![reason.into()],
                                "fallback",
                            );
                            let error = AppError::AiProviderError(format!(
                                "{} returned an invalid commit message ({reason})",
                                Self::step_label(&provider, step, model)
                            ));
                            if !silent {
                                eprintln!("  {} {error}", "⚠".yellow());
                            }
                            last_error = Some(error);
                            break;
                        }
                        // <test>…</test> などのタグから種別を復元してから、件名を検証する。
                        let message = match envelope_tag.as_deref() {
                            Some(tag) if expects_conventional => {
                                Self::restore_conventional_prefix(&message, tag).unwrap_or(message)
                            }
                            _ => message,
                        };

                        let subject = message.lines().next().unwrap_or_default();
                        if let Some(defect) = Self::subject_defect(subject, input.prefix_type) {
                            if !silent {
                                eprintln!(
                                    "  {} {} returned a {} message ({}){}",
                                    "⚠".yellow(),
                                    Self::step_label(&provider, step, model),
                                    defect,
                                    subject.dimmed(),
                                    if retry_for.is_none() {
                                        "; retrying"
                                    } else {
                                        ""
                                    }
                                );
                            }
                            if retry_for.is_none() {
                                retry_for = Some(defect);
                                self.update_dev_log_attempt(
                                    Some(message),
                                    vec![defect.into()],
                                    "retry",
                                );
                                continue;
                            }
                            last_error = Some(AppError::AiProviderError(format!(
                                "{} returned a {} message: {}",
                                provider.name(),
                                defect,
                                subject
                            )));
                            self.update_dev_log_attempt(
                                Some(message),
                                vec![defect.into()],
                                "fallback",
                            );
                            break;
                        }
                        self.update_dev_log_attempt(Some(message.clone()), Vec::new(), "accepted");
                        return Ok((message, provider.name()));
                    }
                    Err(e) => {
                        if !silent {
                            eprintln!(
                                "  {} {} failed: {}",
                                "⚠".yellow(),
                                Self::step_label(&provider, step, model),
                                e.to_string().red()
                            );
                        }
                        if matches!(e, AppError::AiModelUnavailable(_)) && !model.is_empty() {
                            // 設定モデル → 同梱モデル → CLI 既定。同じ引数では再試行しない。
                            model = if model == bundled { "" } else { bundled };
                            retry_for = None;
                            self.update_dev_log_attempt(
                                None,
                                vec!["model_unavailable".into()],
                                "retry",
                            );
                            if !silent {
                                let label = if model.is_empty() {
                                    "CLI default"
                                } else {
                                    model
                                };
                                eprintln!("  Retrying {} with {label}...", provider.name());
                            }
                            continue;
                        }
                        // 手動指定時と、プロンプト起因の失敗では失敗記録をスキップする
                        if !self.provider_override && Self::should_record_failure(&e) {
                            self.record_provider_failure(step);
                        }
                        last_error = Some(e);
                        break;
                    }
                }
            }
        }

        Err(last_error.unwrap_or(AppError::NoAiProviderInstalled))
    }

    /// 特定のAIプロバイダーを呼び出し、生成ログが有効なら試行を記録する
    ///
    /// 記録は呼び出しの外側で行う。整形後のメッセージだけでは事故を追えない
    /// (`<test>fix: x</test>` と `fix: x` は整形後に同じ文字列になる)ので、
    /// 生の stdout を `CapturedOutput` で受け取ってから残す。
    fn call_provider(
        &self,
        provider: &AiProvider,
        step: &ProviderStep,
        model: &str,
        prompt: &CommitPrompt,
        retry: u32,
    ) -> Result<CleanedResponse, AppError> {
        let Some(dev_log) = self.dev_log.clone() else {
            let mut captured = CapturedOutput::default();
            return self.call_provider_inner(provider, step, model, prompt, &mut captured);
        };

        let mut captured = CapturedOutput::default();
        let started = Instant::now();
        let result = self.call_provider_inner(provider, step, model, prompt, &mut captured);
        let duration_ms = started.elapsed().as_millis() as u64;

        let (raw_stdout, stdout_truncated) = crate::devlog::capture(&captured.stdout);
        // stderr にはプロンプトがそのままエコーされることがある(Codex は
        // "Reading prompt from stdin..." に続けて diff を含む全文を出す)。
        // 差分を残さない詳細度では、ここから漏れないよう本文ごと落とす。
        // 失敗の理由は `error` に 1 行で残るので、原因追跡はそちらで足りる。
        let (stderr_excerpt, _) = match dev_log.content_level() {
            crate::devlog::ContentLevel::Full => crate::devlog::capture(&captured.stderr),
            crate::devlog::ContentLevel::Metadata => (String::new(), false),
        };

        dev_log.record_attempt(AttemptRecord {
            index: dev_log.attempt_count(),
            provider: canonical_provider_key(&step.provider).to_string(),
            step_label: Self::step_label(provider, step, model),
            model: model.to_string(),
            // 値は資格情報を含みうるので名前だけ残す
            env_keys: step.env.keys().cloned().collect(),
            retry,
            duration_ms,
            raw_stdout: Some(raw_stdout),
            raw_stdout_bytes: captured.stdout.len(),
            raw_stdout_truncated_by_logger: stdout_truncated,
            stderr_excerpt: (!stderr_excerpt.trim().is_empty()).then_some(stderr_excerpt),
            stderr_bytes: captured.stderr.len(),
            envelope_tag: result
                .as_ref()
                .ok()
                .and_then(|cleaned| cleaned.envelope_tag.clone()),
            message: result.as_ref().ok().map(|cleaned| cleaned.message.clone()),
            // 品質判定は呼び出し元で走るので、ここでは未確定にしておく
            findings: Vec::new(),
            decision: if result.is_ok() { "pending" } else { "error" }.to_string(),
            error: result.as_ref().err().map(|e| e.to_string()),
            // サブプロセス経由の CLI は自分のトークン消費量を報告しない
            token_usage: None,
        });

        result
    }

    /// CLI を起動できなかった理由を `AppError` に直す
    ///
    /// Antigravity だけは指示を引数で渡すので、大きい差分では OS の引数長の上限を超える。
    /// この差分に限った失敗なので、クールダウンに入れない `AiProviderInputError` にする。
    fn spawn_error(provider: &AiProvider, error: &std::io::Error) -> AppError {
        // Windows の上限超過 (ERROR_FILENAME_EXCED_RANGE) には対応する ErrorKind が無い。
        let too_long = error.kind() == std::io::ErrorKind::ArgumentListTooLong
            || (cfg!(windows) && error.raw_os_error() == Some(206));
        if matches!(provider, AiProvider::Antigravity) && too_long {
            return AppError::AiProviderInputError(format!(
                "{} command line exceeds the OS length limit ({error}). \
                 Reduce the diff or agent context, or use a different provider.",
                provider.name()
            ));
        }
        if error.kind() == std::io::ErrorKind::NotFound {
            AppError::AiProviderError(format!("{} not found", provider.name()))
        } else {
            AppError::AiProviderError(error.to_string())
        }
    }

    /// プロバイダー呼び出しの本体
    ///
    /// デバッグ出力(コマンド表示・ストリーミング)の宛先は `self.debug_to_stderr` が
    /// 決める(`--generate-for` のときだけ stderr)。
    fn call_provider_inner(
        &self,
        provider: &AiProvider,
        step: &ProviderStep,
        model: &str,
        prompt: &CommitPrompt,
        captured: &mut CapturedOutput,
    ) -> Result<CleanedResponse, AppError> {
        if let AiProvider::Api(api) = provider {
            let default_effort = match api {
                ApiProvider::OpenAi => &self.openai_api_effort,
                ApiProvider::Claude => &self.claude_api_effort,
            };
            let effort = step.effort.as_deref().unwrap_or(default_effort).trim();
            if self.debug {
                Self::emit_debug_line(
                    self.debug_to_stderr,
                    &format!(
                        "API request: POST {} (model={model}, effort={})",
                        api.endpoint(),
                        if effort.is_empty() { "default" } else { effort },
                    ),
                );
            }
            captured.stdout = api.generate(
                model,
                effort,
                prompt,
                Duration::from_secs(self.timeout_seconds),
                &self.api_keys,
            )?;
            if let Some(output) = prompt.output() {
                return output.parse(&captured.stdout);
            }
            let cleaned = Self::clean_message_detailed(captured.stdout.trim());
            if cleaned.message.is_empty() {
                return Err(AppError::AiProviderEmptyResponse(format!(
                    "{} returned an empty commit message",
                    api.name(),
                )));
            }
            return Ok(cleaned);
        }

        let prompt = prompt.text();
        // opencode / grok は一時ファイル経由でプロンプトを渡す。
        // opencode は stdin サポートが不明確なため、grok は `--prompt-file` を使うと
        // `-p <PROMPT>` で長大な diff を渡すより堅牢(引数長制限や cmd.exe 経由の
        // メタ文字問題を回避)。TempFile の RAII ガードにより、どのパスで return しても
        // 自動クリーンアップされる。
        let temp_file = match provider {
            AiProvider::Opencode | AiProvider::Grok => {
                Some(TempFile::create_with_content(prompt.as_bytes())?)
            }
            // ラッパー内部の --settings はここから見えない。二重指定でアカウント設定を
            // 上書きしないよう、カスタム command には別の引数 (--safe-mode) を使う。
            AiProvider::Claude if step.command.is_none() => Some(TempFile::create_with_content(
                br#"{"disableAllHooks":true}"#,
            )?),
            _ => None,
        };

        // Codex CLI の標準出力は実行トランスクリプトを含むため、
        // 最終応答だけを専用ファイルに書き出してコミットメッセージとして読む。
        let codex_output_file = if matches!(provider, AiProvider::Codex) {
            Some(TempFile::create_with_content(b"")?)
        } else {
            None
        };

        // プロバイダー固有のコマンドを構築
        let (mut cmd, uses_stdin) = self.build_provider_command(
            provider,
            step,
            model,
            prompt,
            temp_file.as_ref(),
            codex_output_file.as_ref(),
        )?;

        // デバッグモード: 実行するコマンドを表示
        if self.debug {
            let debug_file = if matches!(provider, AiProvider::Codex) {
                codex_output_file.as_ref()
            } else {
                temp_file.as_ref()
            };
            self.print_debug_command(provider, step, model, prompt, debug_file);
        }

        #[cfg(windows)]
        let mut other_launchers = None;
        let (exit_status, stdout_str, stderr_str) = loop {
            let mut child = cmd.spawn().map_err(|e| Self::spawn_error(provider, &e))?;

            // I/O を並行処理して、プロンプトを受け取る CLI のパイプ詰まりを防ぐ。
            let (status, stdout, stderr) = self.run_process_with_timeout(
                &mut child,
                provider,
                uses_stdin,
                prompt,
                self.dev_log.is_some().then_some(&mut *captured),
            )?;

            #[cfg(windows)]
            if matches!(provider, AiProvider::Opencode)
                && !status.success()
                && stdout.trim().is_empty()
                && Self::is_bun_launcher_error(&stderr)
            {
                let paths = other_launchers.get_or_insert_with(|| {
                    Self::opencode_alternatives(step, Path::new(cmd.get_program())).into_iter()
                });
                if let Some(path) = paths.next() {
                    if self.debug {
                        Self::emit_debug_line(
                            self.debug_to_stderr,
                            &format!("OpenCode: retrying with {}", path.display()),
                        );
                    }
                    let mut replacement = step.clone();
                    let mut argv = vec![path.to_string_lossy().into_owned()];
                    if let Some(original) = &step.command {
                        argv.extend(original.iter().skip(1).cloned());
                    }
                    replacement.command = Some(argv);
                    (cmd, _) = self.build_provider_command(
                        provider,
                        &replacement,
                        model,
                        prompt,
                        temp_file.as_ref(),
                        None,
                    )?;
                    continue;
                }
                return Err(AppError::AiProviderError(format!(
                    "OpenCode: {}. Reinstall OpenCode or set command to a working opencode.exe.",
                    Self::extract_error(&stderr, provider)
                )));
            }
            // OpenCode 2 の共有サービスが切断された場合は専用サーバーでやり直す。
            // 接続方法の指定がある場合や、すでに応答を受け取った場合は再送しない。
            if matches!(provider, AiProvider::Opencode)
                && !status.success()
                && stdout.trim().is_empty()
                && stderr.contains("Transport: ECONNREFUSED: Unable to connect.")
                && !cmd.get_args().any(|arg| {
                    matches!(
                        arg.to_str().and_then(|arg| arg.split('=').next()),
                        Some("--server" | "--attach" | "--standalone")
                    )
                })
            {
                if self.debug {
                    Self::emit_debug_line(
                        self.debug_to_stderr,
                        "OpenCode connection refused; retrying with --standalone",
                    );
                }
                cmd.arg("--standalone");
                continue;
            }
            break (status, stdout, stderr);
        };

        let stdout_str = if let Some(output_file) = &codex_output_file {
            fs::read_to_string(output_file.path()).map_err(|e| {
                AppError::AiProviderError(format!("Failed to read Codex output file: {}", e))
            })?
        } else {
            stdout_str
        };

        captured.stdout = stdout_str;
        captured.stderr = stderr_str;
        Self::process_provider_output_detailed(provider, exit_status, captured, prompt)
    }
}

impl Default for AiService {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::process::Stdio;
    use std::process::{Command, ExitStatus};

    use super::*;
    use crate::ai_usage::{AiUsageAccount, AiUsageSnapshot, UsageWindowData};
    use crate::config::AiUsageConfig;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    #[test]
    fn test_ai_provider_name() {
        assert_eq!(AiProvider::Antigravity.name(), "Antigravity CLI");
        assert_eq!(AiProvider::Codex.name(), "Codex CLI");
        assert_eq!(AiProvider::Claude.name(), "Claude Code");
        assert_eq!(AiProvider::Opencode.name(), "opencode");
        assert_eq!(AiProvider::Grok.name(), "Grok CLI");
        assert_eq!(AiProvider::AppleIntelligence.name(), "Apple Intelligence");
    }

    #[test]
    fn test_ai_provider_command() {
        assert_eq!(AiProvider::Antigravity.command(), "agy");
        assert_eq!(AiProvider::Codex.command(), "codex");
        assert_eq!(AiProvider::Claude.command(), "claude");
        assert_eq!(AiProvider::Opencode.command(), "opencode");
        assert_eq!(AiProvider::Grok.command(), "grok");
        assert_eq!(AiProvider::AppleIntelligence.command(), "apple-ai");
    }

    #[test]
    fn test_ai_provider_config_key() {
        // state ファイルや設定ファイル上のキーは command と独立に定義する。
        // 旧 "gemini" キーは load 時にメモリ上で "antigravity" に合流させるため、
        // 公開キーは "antigravity" のみとする。
        assert_eq!(AiProvider::Antigravity.config_key(), "antigravity");
        assert_eq!(AiProvider::Codex.config_key(), "codex");
        assert_eq!(AiProvider::Claude.config_key(), "claude");
        assert_eq!(AiProvider::Opencode.config_key(), "opencode");
        assert_eq!(AiProvider::Grok.config_key(), "grok");
        assert_eq!(AiProvider::AppleIntelligence.config_key(), "apple-ai");
    }

    #[rstest]
    #[case("antigravity", Some(AiProvider::Antigravity))]
    #[case("ANTIGRAVITY", Some(AiProvider::Antigravity))]
    #[case("Antigravity", Some(AiProvider::Antigravity))]
    #[case("agy", Some(AiProvider::Antigravity))]
    #[case("AGY", Some(AiProvider::Antigravity))]
    // 後方互換: 旧 Gemini CLI 名は Antigravity にマップする
    #[case("gemini", Some(AiProvider::Antigravity))]
    #[case("GEMINI", Some(AiProvider::Antigravity))]
    #[case("Gemini", Some(AiProvider::Antigravity))]
    #[case("codex", Some(AiProvider::Codex))]
    #[case("claude", Some(AiProvider::Claude))]
    #[case("opencode", Some(AiProvider::Opencode))]
    #[case("OPENCODE", Some(AiProvider::Opencode))]
    #[case("grok", Some(AiProvider::Grok))]
    #[case("GROK", Some(AiProvider::Grok))]
    #[case("Grok", Some(AiProvider::Grok))]
    #[case("apple-intelligence", Some(AiProvider::AppleIntelligence))]
    #[case("apple_intelligence", Some(AiProvider::AppleIntelligence))]
    #[case("APPLE-INTELLIGENCE", Some(AiProvider::AppleIntelligence))]
    #[case("unknown", None)]
    #[case("", None)]
    fn test_ai_provider_from_str(#[case] input: &str, #[case] expected: Option<AiProvider>) {
        let result = AiProvider::from_str(input);
        match (result, expected) {
            (Some(r), Some(e)) => assert_eq!(r.name(), e.name()),
            (None, None) => {}
            _ => panic!("Mismatch for input: {}", input),
        }
    }

    #[rstest]
    #[case("gemini", true)]
    #[case("GEMINI", true)]
    #[case("Gemini", true)]
    #[case("antigravity", false)]
    #[case("agy", false)]
    #[case("", false)]
    #[case("codex", false)]
    fn test_is_legacy_gemini_alias(#[case] input: &str, #[case] expected: bool) {
        assert_eq!(AiProvider::is_legacy_gemini_alias(input), expected);
    }

    #[test]
    fn test_check_arg_size_limit_accepts_normal_prompt() {
        // 通常運用範囲のプロンプトサイズは受理される
        let prompt = "x".repeat(10_000);
        assert!(AiService::check_arg_size_limit(&prompt).is_ok());
    }

    #[test]
    fn test_check_arg_size_limit_rejects_oversized_prompt() {
        // 512 KiB を超えるプロンプトは明確なエラーで拒否される
        let prompt = "x".repeat(512 * 1024 + 1);
        let error = AiService::check_arg_size_limit(&prompt).unwrap_err();
        let msg = error.to_string();
        assert!(
            msg.contains("Antigravity CLI") && msg.contains("byte limit"),
            "error message should mention Antigravity CLI and byte limit: {}",
            msg
        );
        // 原因はこの差分の大きさなので、次の小さい差分まで後回しにしない
        assert!(!AiService::should_record_failure(&error));
    }

    #[test]
    fn test_ai_service_new() {
        let service = AiService::new();
        assert_eq!(service.language, "Japanese");
        let expected_len = if cfg!(all(target_os = "macos", feature = "apple-ai")) {
            6
        } else {
            5
        };
        assert_eq!(service.steps.len(), expected_len);
    }

    #[test]
    fn test_ai_service_set_language() {
        let mut service = AiService::new();
        service.set_language("English".to_string());
        assert_eq!(service.language, "English");
    }

    #[test]
    fn test_set_provider_override() {
        let mut service = AiService::new();
        service.set_provider_override(AiProvider::Claude);
        assert_eq!(service.steps.len(), 1);
        assert_eq!(service.steps[0].provider, "claude");
        assert!(service.provider_override);
    }

    #[test]
    fn test_set_provider_override_replaces_all() {
        let mut service = AiService::new();
        let original_len = service.steps.len();
        assert!(original_len > 1);
        service.set_provider_override(AiProvider::Antigravity);
        assert_eq!(service.steps.len(), 1);
        assert_eq!(service.steps[0].provider, "antigravity");
    }

    #[rstest]
    #[case(Some("conventional"), "Use Conventional Commits format")]
    #[case(Some("bracket"), "Use bracket prefix format")]
    #[case(Some("colon"), "Use colon prefix format")]
    #[case(Some("emoji"), "Use emoji prefix format")]
    #[case(Some("plain"), "Do NOT use any prefix")]
    #[case(Some("none"), "Do NOT use any prefix")]
    fn test_build_prompt_prefix_types(#[case] prefix_type: Option<&str>, #[case] expected: &str) {
        let diff = "test diff";
        let recent_commits: Vec<String> = vec![];
        let prompt =
            AiService::build_prompt(diff, &recent_commits, "Japanese", prefix_type, false, None);
        assert!(
            prompt.contains(expected),
            "Prompt should contain '{}' for prefix_type {:?}",
            expected,
            prefix_type
        );
    }

    #[rstest]
    #[case(false, "Japanese")]
    #[case(true, "English")]
    fn test_explicit_conventional_prompt_ends_with_type_rule(
        #[case] with_body: bool,
        #[case] language: &str,
    ) {
        let history = ["feat: previous change".to_string()];
        let build =
            |prefix| AiService::build_prompt("diff", &history, language, prefix, with_body, None);
        let prompt = build(Some("conventional"));
        let (_, rule) = prompt.rsplit_once("</changes>").unwrap();
        assert!(rule.contains("Immediately after <commit>"));
        assert!(rule.contains(&crate::ai::prompt::CONVENTIONAL_TYPES.join(", ")));
        assert!(rule.contains(&format!(
            "a colon, one space, and the description in {language}"
        )));
        assert!(!prompt.contains("e.g. <commit>"));
        for prefix in [
            None,
            Some("plain"),
            Some("none"),
            Some("bracket"),
            Some("emoji"),
        ] {
            assert!(build(prefix).ends_with("</changes>"));
        }
    }

    #[test]
    fn test_fallback_reuses_prompts_without_carrying_over_prefix_correction() {
        let input = PromptInput {
            diff: "diff",
            recent_commits: &[],
            language: "Japanese",
            prefix_type: Some("conventional"),
            with_body: false,
            agent_context: None,
        };
        let prompts = PromptCache::new(input);
        let first = prompts.for_provider(AiProvider::Claude, None);
        let missing = AiService::subject_defect("種別なし", input.prefix_type);
        let retry = prompts.for_provider(AiProvider::Claude, missing);
        assert!(retry.text().contains("missing a valid English type"));
        assert!(!first.text().contains("missing a valid English type"));
        assert!(std::ptr::eq(
            first,
            prompts.for_provider(AiProvider::Codex, None)
        ));

        let api = prompts.for_provider(AiProvider::Api(ApiProvider::Claude), missing);
        assert!(api.output().is_some());
        assert!(!api.text().contains("<commit>"));
        assert!(std::ptr::eq(
            api,
            prompts.for_provider(AiProvider::Api(ApiProvider::OpenAi), None)
        ));
    }

    /// プロンプトは応答を `<commit></commit>` で囲むよう指示する(打ち切り対策)。
    /// この 1 行が応答の終端を明示することで、実測の打ち切り率が 32% から 0% に落ちる。
    /// 具体例 (`e.g. <commit>fix: …</commit>`) は付けない — 付けると空応答が 16% 発生し、
    /// Apple Intelligence の on-device モデルは例示をそのまま返す性質がある。
    #[rstest]
    #[case(false)]
    #[case(true)]
    fn test_build_prompt_requests_commit_tags(#[case] with_body: bool) {
        let recent_commits: Vec<String> = vec![];
        let prompt = AiService::build_prompt(
            "test diff",
            &recent_commits,
            "Japanese",
            None,
            with_body,
            None,
        );
        assert!(
            prompt.contains("- Output the commit message wrapped in <commit></commit> tags"),
            "prompt should ask for <commit> tags (with_body={with_body})"
        );
        assert!(
            !prompt.contains("e.g. <commit>"),
            "prompt must not include a concrete tag example (with_body={with_body})"
        );
    }

    /// プロンプトは「1 行に複数のコミットメッセージを並べるな」と明示する。
    /// タグ指示だけだと連結が 3/25 発生し、この 1 行を足すと 0/25 になる(実測)。
    #[rstest]
    #[case(false)]
    #[case(true)]
    fn test_build_prompt_forbids_concatenation(#[case] with_body: bool) {
        let recent_commits: Vec<String> = vec![];
        let prompt = AiService::build_prompt(
            "test diff",
            &recent_commits,
            "Japanese",
            None,
            with_body,
            None,
        );
        assert!(
            prompt.contains("ONE commit message with ONE prefix")
                && prompt.contains("Never combine several messages"),
            "prompt should forbid combining several messages (with_body={with_body})"
        );
    }

    #[test]
    fn test_build_prompt_custom_prefix() {
        let diff = "test diff";
        let recent_commits: Vec<String> = vec![];
        let prompt = AiService::build_prompt(
            diff,
            &recent_commits,
            "Japanese",
            Some("JIRA-123: "),
            false,
            None,
        );
        assert!(prompt.contains("Use the following prefix format: JIRA-123:"));
    }

    #[test]
    fn test_build_prompt_auto_mode_empty_commits() {
        let diff = "test diff";
        let recent_commits: Vec<String> = vec![];
        let prompt = AiService::build_prompt(diff, &recent_commits, "Japanese", None, false, None);
        assert!(prompt.contains("No recent commits found"));
        assert!(prompt.contains("Conventional Commits format"));
    }

    #[test]
    fn test_build_prompt_auto_mode_with_commits() {
        let diff = "test diff";
        let recent_commits = vec![
            "feat: add new feature".to_string(),
            "fix: resolve bug".to_string(),
        ];
        let prompt = AiService::build_prompt(diff, &recent_commits, "Japanese", None, false, None);
        assert!(prompt.contains("Recent commit messages in this repository"));
        assert!(prompt.contains("1. feat: add new feature"));
        assert!(prompt.contains("2. fix: resolve bug"));
        assert!(prompt.contains("match their style/format"));
    }

    #[test]
    fn test_build_prompt_contains_diff() {
        let diff = "--- a/file.rs\n+++ b/file.rs\n+new line";
        let recent_commits: Vec<String> = vec![];
        let prompt = AiService::build_prompt(
            diff,
            &recent_commits,
            "English",
            Some("conventional"),
            false,
            None,
        );
        assert!(prompt.contains(diff));
        assert!(prompt.contains("<changes>"));
    }

    #[test]
    fn test_build_prompt_contains_language() {
        let diff = "test diff";
        let recent_commits: Vec<String> = vec![];

        let prompt_ja = AiService::build_prompt(
            diff,
            &recent_commits,
            "Japanese",
            Some("conventional"),
            false,
            None,
        );
        assert!(prompt_ja.contains("Japanese"));

        let prompt_en = AiService::build_prompt(
            diff,
            &recent_commits,
            "English",
            Some("conventional"),
            false,
            None,
        );
        assert!(prompt_en.contains("English"));
    }

    #[test]
    fn test_build_prompt_with_body_true() {
        let diff = "test diff";
        let recent_commits: Vec<String> = vec![];
        let prompt = AiService::build_prompt(
            diff,
            &recent_commits,
            "Japanese",
            Some("conventional"),
            true,
            None,
        );
        // Body モードでは body 関連の指示が含まれる
        assert!(prompt.contains("Body"));
        assert!(prompt.contains("bullet point"));
        assert!(prompt.contains("Subject line"));
        assert!(!prompt.contains("single line"));
    }

    #[test]
    fn test_build_prompt_with_body_false() {
        let diff = "test diff";
        let recent_commits: Vec<String> = vec![];
        let prompt = AiService::build_prompt(
            diff,
            &recent_commits,
            "Japanese",
            Some("conventional"),
            false,
            None,
        );
        // 通常モードでは single line の指示が含まれる
        assert!(prompt.contains("single line"));
        assert!(!prompt.contains("bullet point"));
    }

    #[test]
    fn test_build_prompt_body_with_auto_mode() {
        let diff = "test diff";
        let recent_commits = vec!["feat: previous commit".to_string()];
        let prompt = AiService::build_prompt(diff, &recent_commits, "English", None, true, None);
        // Auto モードでも body 指示が含まれる
        assert!(prompt.contains("Body"));
        assert!(prompt.contains("bullet point"));
    }

    #[test]
    fn test_build_prompt_with_agent_context() {
        let diff = "test diff";
        let recent_commits: Vec<String> = vec![];
        let prompt = AiService::build_prompt(
            diff,
            &recent_commits,
            "Japanese",
            Some("conventional"),
            false,
            Some("Refactored the authentication module to use JWT tokens"),
        );
        assert!(prompt.contains("<agent-context>"));
        assert!(prompt.contains("</agent-context>"));
        assert!(prompt.contains("Refactored the authentication module to use JWT tokens"));
        assert!(prompt.contains("not evidence that a proposed change was implemented"));
        // エージェントコンテキストは変更内容セクションより前に配置する。
        let ctx_pos = prompt.find("<agent-context>").unwrap();
        let changes_pos = prompt.find("<changes>").unwrap();
        assert!(
            ctx_pos < changes_pos,
            "エージェントコンテキストは変更内容セクションより前に配置されるべき"
        );
    }

    #[rstest]
    #[case(None)]
    #[case(Some(""))]
    #[case(Some("Proposed fix: close the PTY master to prevent a hang. Should I implement it?"))]
    fn test_prompt_uses_only_diff_evidence(#[case] context: Option<&str>) {
        let diff = "diff --git a/main.py b/main.py\n@@ -1 +1 @@\n-print('{}'.format(value))\n+print(f'{value}')";
        let prompt =
            AiService::build_prompt(diff, &[], "English", Some("conventional"), true, context);
        assert!(prompt.contains("source of truth for what changed"));
        assert!(prompt.contains("proposals, plans, questions"));
        assert!(prompt.contains("omitted or truncated content"));
        assert!(prompt.contains("one bullet per supported key change"));
        assert!(!prompt.contains("primary source"));
        assert!(!prompt.contains("Include 2-5 bullet points"));
        if let Some(context) = context.filter(|context| !context.is_empty()) {
            assert!(prompt.contains(context));
        } else {
            assert!(!prompt.contains("<agent-context>"));
        }
    }

    #[rstest]
    #[case("diff --git a/a b/a\n@@ -1 +1 @@\n-old\n+new", true)]
    #[case("diff --git a/a b/a\n@@ -0,0 +1 @@\n+", true)]
    #[case("diff --git a/a b/a\n@@ -1 +0,0 @@\n-", true)]
    #[case("diff --git a/a b/a\n@@ -1 +1 @@\n+++literal", true)]
    #[case("diff --cc a\n@@@ -1 -1 +1 @@@\n +added", true)]
    #[case("diff --combined a\n@@@@ -1 -1 -1 +1 @@@@\n-- removed", true)]
    #[case("diff --git a/a b/a\n@@ -1 +1 @@", false)]
    #[case(
        "diff --git a/a b/a\n@@ -1 +1 @@\n context\ndiff --git a/b b/b\n--- a/b\n+++ b/b",
        false
    )]
    #[case(
        "diff --git a/a b/a\n@@ -1 +1 @@\n context\n\\ No newline at end of file",
        false
    )]
    #[case("diff --git a/a b/a\n[content omitted by .git-sc-ignore]", false)]
    #[case(
        "[Complete change overview]\n[File] a | +10 -2 [body truncated]",
        false
    )]
    #[case("[Lockfile] modified: Cargo.lock\n[Binary] added: image.png", false)]
    #[case(
        "diff --git a/old b/new\nsimilarity index 100%\nrename from old\nrename to new",
        false
    )]
    #[case("diff --git a/a b/a\nold mode 100644\nnew mode 100755", false)]
    #[case("", false)]
    fn test_prompt_reports_when_no_changed_body_rows_are_visible(
        #[case] diff: &str,
        #[case] has_body: bool,
    ) {
        let prompt = AiService::build_prompt(diff, &[], "English", None, false, None);
        assert_eq!(
            prompt.contains("Information limit: no changed hunk body rows are visible"),
            !has_body,
            "{diff}"
        );
        if !has_body {
            assert!(prompt.contains("displayed file paths, line counts, and metadata"));
            assert!(prompt.contains("Do not reconstruct missing code"));
        }
    }

    #[test]
    fn test_build_prompt_without_agent_context() {
        let diff = "test diff";
        let recent_commits: Vec<String> = vec![];
        let prompt = AiService::build_prompt(
            diff,
            &recent_commits,
            "Japanese",
            Some("conventional"),
            false,
            None,
        );
        assert!(!prompt.contains("<agent-context>"));
    }

    #[test]
    fn test_build_prompt_with_empty_agent_context() {
        let diff = "test diff";
        let recent_commits: Vec<String> = vec![];
        let prompt = AiService::build_prompt(
            diff,
            &recent_commits,
            "Japanese",
            Some("conventional"),
            false,
            Some(""),
        );
        // 空のエージェントコンテキストではセクションを追加しない。
        assert!(!prompt.contains("<agent-context>"));
    }

    #[test]
    fn test_clean_message_basic() {
        let message = "feat: add new feature";
        assert_eq!(AiService::clean_message(message), "feat: add new feature");
    }

    #[test]
    fn test_clean_message_trim_whitespace() {
        let message = "  feat: add new feature  \n";
        assert_eq!(AiService::clean_message(message), "feat: add new feature");
    }

    #[test]
    fn test_clean_message_remove_code_block() {
        let message = "```\nfeat: add new feature\n```";
        assert_eq!(AiService::clean_message(message), "feat: add new feature");
    }

    #[test]
    fn test_clean_message_remove_quotes() {
        let message = "\"feat: add new feature\"";
        assert_eq!(AiService::clean_message(message), "feat: add new feature");

        let message = "'feat: add new feature'";
        assert_eq!(AiService::clean_message(message), "feat: add new feature");
    }

    #[test]
    fn test_clean_message_empty() {
        assert_eq!(AiService::clean_message(""), "");
    }

    /// `<commit>` タグの取り出し。指示に従わないモデルもあるため、
    /// 片側だけ・タグ無しでも本文が壊れないことを固定する。
    #[rstest]
    #[case("<commit>feat: 機能を追加</commit>", "feat: 機能を追加")]
    // 閉じタグが欠けている(まさに打ち切られた応答)
    #[case("<commit>feat: 機能を追加", "feat: 機能を追加")]
    // 閉じタグの生成途中で終わった応答。実測で `…追加</` が commit message に混入した
    #[case("<commit>ci: CIワークフローを追加</", "ci: CIワークフローを追加")]
    #[case("<commit>feat: 機能を追加</commit", "feat: 機能を追加")]
    #[case("<commit>feat: 機能を追加</c", "feat: 機能を追加")]
    // 本文が `<` で終わるケースは 1 文字なので削らない(本文の一部でありうる)
    #[case("<commit>fix: a <", "fix: a <")]
    // 開始タグが欠けている
    #[case("feat: 機能を追加</commit>", "feat: 機能を追加")]
    // タグを出さないモデルの応答はそのまま通す
    #[case("feat: 機能を追加", "feat: 機能を追加")]
    // タグの外側に前置きを付けてきた場合も本文だけ取れる
    #[case(
        "Here is the message:\n<commit>feat: 機能を追加</commit>",
        "feat: 機能を追加"
    )]
    // 本文が複数行(--body 指定時)でも維持される
    #[case(
        "<commit>feat: 機能を追加\n\n- 詳細1\n- 詳細2</commit>",
        "feat: 機能を追加\n\n- 詳細1\n- 詳細2"
    )]
    // タグ内外の余分な空白は落とす
    #[case("<commit>\n  feat: 機能を追加\n</commit>", "feat: 機能を追加")]
    // 閉じタグが開始タグより前にある異常な並びは加工しない
    #[case(
        "</commit>feat: 機能を追加<commit>",
        "</commit>feat: 機能を追加<commit>"
    )]
    #[case("", "")]
    fn test_strip_commit_tags(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(
            AiService::strip_commit_tags(input),
            expected,
            "input: {input:?}"
        );
    }

    /// clean_message 経由でもタグが外れること(コードフェンスとの併用を含む)
    #[test]
    fn test_clean_message_strips_commit_tags() {
        assert_eq!(
            AiService::clean_message("<commit>feat: 機能を追加</commit>"),
            "feat: 機能を追加"
        );
        assert_eq!(
            AiService::clean_message("```\n<commit>feat: 機能を追加</commit>\n```"),
            "feat: 機能を追加"
        );
    }

    /// プロンプトの指示文 `<commit></commit>` を前置き・後書きで復唱した応答でも、
    /// 正しく包まれた本文を取り出す(空のタグ対を本文の区切りと取り違えない)。
    /// 本文に `</commit>` という字面を含む正常な応答は、従来どおり最初の開始タグから
    /// 最後の閉じタグまでを採る。
    #[rstest]
    #[case(
        "Here is the commit message wrapped in <commit></commit> tags:\n<commit>feat: add greeting file</commit>",
        "feat: add greeting file"
    )]
    #[case(
        "<commit>feat: add greeting file</commit>\nI wrapped it in <commit></commit>.",
        "feat: add greeting file"
    )]
    // 復唱の後ろで閉じタグが打ち切られた
    #[case(
        "Wrapped in <commit></commit>:\n<commit>feat: add greeting file</",
        "feat: add greeting file"
    )]
    // 本文に `</commit>` という字面を含む正常な応答
    #[case(
        "<commit>fix: 末尾に残る </commit> の断片を除去</commit>",
        "fix: 末尾に残る </commit> の断片を除去"
    )]
    // 空のタグ対しか無い応答は空のまま(空応答として次のプロバイダーへ)
    #[case("<commit></commit>", "")]
    fn test_strip_commit_tags_ignores_echoed_empty_pair(
        #[case] input: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(
            AiService::strip_commit_tags(input),
            expected,
            "input: {input:?}"
        );
    }

    /// 2 組のタグに分けて返された応答は、最初の 1 組だけを採る。
    ///
    /// 最初の開始タグから最後の閉じタグまでを採ると、`feat: a</commit> <commit>docs: b` や、
    /// 本文の途中に 2 件目のメッセージとタグが混ざったものがそのままコミットされる。
    #[rstest]
    #[case(
        "<commit>feat: add login</commit> <commit>docs: update guide</commit>",
        "feat: add login"
    )]
    #[case(
        "<commit>feat: add login</commit><commit>docs: update guide</commit>",
        "feat: add login"
    )]
    #[case(
        "<commit>feat: add login\n\n- form</commit>\n<commit>docs: update guide\n\n- usage</commit>",
        "feat: add login\n\n- form"
    )]
    #[case(
        "<commit>feat: add login\n\n- form</commit>\nor\n  <commit>feat: support login</commit>",
        "feat: add login\n\n- form"
    )]
    #[case(
        "<commit>feat: add login</commit> or <commit>feat: support login</commit>",
        "feat: add login"
    )]
    #[case(
        "1. <commit>feat: add login</commit> (recommended)\n2. <commit>feat: support login</commit>",
        "feat: add login"
    )]
    // タグの字面について説明している 1 件の応答は、途中で切らない
    #[case(
        "<commit>docs: 例を <commit>feat: a</commit> から <commit>fix: b</commit> に変更</commit>",
        "docs: 例を <commit>feat: a</commit> から <commit>fix: b</commit> に変更"
    )]
    #[case(
        "<commit>fix: </commit> の後ろの <commit> を無視</commit>",
        "fix: </commit> の後ろの <commit> を無視"
    )]
    #[case(
        "<commit>fix: タグの扱いを修正\n\n- </commit> の断片を除去\n- <commit> の重複を無視</commit>",
        "fix: タグの扱いを修正\n\n- </commit> の断片を除去\n- <commit> の重複を無視"
    )]
    fn test_clean_message_takes_the_first_of_two_commit_pairs(
        #[case] input: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(
            AiService::clean_message(input),
            expected,
            "input: {input:?}"
        );
    }

    /// 両端が引用符でも、別々の語を囲んでいるなら外さない。
    #[rstest]
    #[case(r#""master" branch renamed to "main""#)]
    #[case("'color' option renamed to 'theme'")]
    fn test_clean_message_keeps_quotes_around_separate_words(#[case] input: &str) {
        assert_eq!(AiService::clean_message(input), input);
    }

    /// 全体を囲む引用符は、内側に引用符やアポストロフィがあっても外す。
    #[rstest]
    #[case(r#""feat: add "dark" theme""#, r#"feat: add "dark" theme"#)]
    #[case(
        r#""feat: 設定"theme"と"color"を追加""#,
        r#"feat: 設定"theme"と"color"を追加"#
    )]
    #[case(r#"""feat: scope"""#, "feat: scope")]
    #[case("'fix: don't crash'", "fix: don't crash")]
    #[case("'fix: can't and won't fail'", "fix: can't and won't fail")]
    fn test_clean_message_unwraps_quotes_around_the_whole_message(
        #[case] input: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(AiService::clean_message(input), expected);
    }

    /// 実際の整形経路(clean_message)でも、復唱された空のタグ対を本文と取り違えない。
    /// 全体が `<commit>` で始まり `</commit>` で終わる応答は「全体を包む 1 組」の判定に
    /// 先に入るので、その経路も通す。
    #[rstest]
    #[case(
        "<commit>feat: add greeting file</commit>\nI wrapped it in <commit></commit>",
        "feat: add greeting file"
    )]
    #[case(
        "Here is the commit message wrapped in <commit></commit> tags:\n<commit>feat: add greeting file</commit>",
        "feat: add greeting file"
    )]
    #[case(
        "<commit>fix: 末尾に残る </commit> の断片を除去</commit>",
        "fix: 末尾に残る </commit> の断片を除去"
    )]
    fn test_clean_message_ignores_echoed_empty_commit_pair(
        #[case] input: &str,
        #[case] expected: &str,
    ) {
        let cleaned = AiService::clean_message_detailed(input);
        assert_eq!(cleaned.message, expected, "input: {input:?}");
        assert_eq!(cleaned.envelope_tag, None, "input: {input:?}");
    }

    /// コードフェンスの行を件名として残さない
    ///
    /// 全体が 1 つのコードブロックで包まれた形しか剥がしていなかったため、閉じフェンスの
    /// 後ろに説明文がある・閉じフェンスが無い・タグの内側にある応答では、件名が
    /// ```` ``` ```` のままコミットされた。
    #[rstest]
    #[case(
        "<commit>\n```\nfeat: add greeting file\n```\n</commit>",
        "feat: add greeting file"
    )]
    #[case(
        "```\nfeat: add greeting file\n```\nThis commit adds a greeting file.",
        "feat: add greeting file"
    )]
    #[case("```text\nfeat: add greeting file", "feat: add greeting file")]
    #[case(
        "```\nfeat: add greeting file\n\n- detail\n```\n説明",
        "feat: add greeting file\n\n- detail"
    )]
    // 全体が包まれた従来の形は、中の入れ子のフェンスごと残す
    #[case(
        "```\nfeat: add example\n\n```bash\ncmd\n```\n```",
        "feat: add example\n\n```bash\ncmd\n```"
    )]
    fn test_clean_message_never_leaves_code_fence_as_subject(
        #[case] input: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(
            AiService::clean_message(input),
            expected,
            "input: {input:?}"
        );
    }

    /// `<commit>` 以外のタグで応答全体が包まれていた場合の扱い。
    ///
    /// 実測(2026-09-02): モデルがタグ名をコミット種別と取り違えて
    /// `<test>OAuthスコープの狭さとdirectory.readonlyを検証</test>` を返し、
    /// 山括弧ごとコミットされた。剥がす条件は全体ラップ・同名・属性なし・1 段だけ。
    #[rstest]
    // 事故そのもの。本文だけを採り、タグ名はヒントとして返す
    #[case(
        "<test>OAuthスコープの狭さとdirectory.readonlyを検証</test>",
        "OAuthスコープの狭さとdirectory.readonlyを検証",
        Some("test")
    )]
    // `<commit>` は指示どおりの形なのでヒントにしない
    #[case("<commit>feat: 機能を追加</commit>", "feat: 機能を追加", None)]
    // 大文字・ハイフン・アンダースコアを含むタグ名も剥がす(復元するかは別判断)
    #[case("<TEST>メッセージ</TEST>", "メッセージ", Some("TEST"))]
    #[case("<foo-bar>メッセージ</foo-bar>", "メッセージ", Some("foo-bar"))]
    #[case("<foo_bar>メッセージ</foo_bar>", "メッセージ", Some("foo_bar"))]
    // 外側の空白は許容する
    #[case("  <test>メッセージ</test>  ", "メッセージ", Some("test"))]
    // 本文が複数行でも中身は保持する(件名と本文の空行は既存処理が保証)
    #[case("<test>件名\n\n本文</test>", "件名\n\n本文", Some("test"))]
    // 剥がすのは 1 段だけ。内側のタグには触らない
    #[case("<test><b>メッセージ</b></test>", "<b>メッセージ</b>", Some("test"))]
    // 本文が既にプレフィックスを持つ場合もタグだけ外す(復元は別途判断)
    #[case("<test>fix: メッセージ</test>", "fix: メッセージ", Some("test"))]
    // --- ここから下は剥がさない ---
    // 開始と終了でタグ名が違う
    #[case("<foo>メッセージ</bar>", "<foo>メッセージ</bar>", None)]
    // 属性付き。全体ラップとしては剥がさないが、`<commit>` 側の片側救済が働いて
    // 閉じタグだけ落ちる。残骸は has_leftover_markup が捕まえて引き直しになる
    #[case(
        "<commit foo=\"bar\">メッセージ</commit>",
        "<commit foo=\"bar\">メッセージ",
        None
    )]
    // 本文が空
    #[case("<foo></foo>", "<foo></foo>", None)]
    // 全体ラップではない(タグの外に文字が残る)
    #[case(
        "<foo>メッセージ</foo> trailing",
        "<foo>メッセージ</foo> trailing",
        None
    )]
    #[case("prefix <foo>メッセージ</foo>", "prefix <foo>メッセージ</foo>", None)]
    // 兄弟タグが並ぶ
    #[case(
        "<test>メッセージ</test><fix>x</fix>",
        "<test>メッセージ</test><fix>x</fix>",
        None
    )]
    // 閉じタグを欠いたまま本文がマルチバイトで終わる。
    // 末尾から数えた位置が文字境界に乗らないケースで、panic せず素通しすること
    #[case("<test>日本語で終わる", "<test>日本語で終わる", None)]
    // タグを出さないモデルの応答はそのまま
    #[case("feat: 機能を追加", "feat: 機能を追加", None)]
    fn test_clean_message_detailed_envelope(
        #[case] input: &str,
        #[case] expected: &str,
        #[case] expected_tag: Option<&str>,
    ) {
        let cleaned = AiService::clean_message_detailed(input);
        assert_eq!(cleaned.message, expected, "input: {input:?}");
        assert_eq!(
            cleaned.envelope_tag.as_deref(),
            expected_tag,
            "input: {input:?}"
        );
    }

    /// タグ名からのプレフィックス復元。標準 type・小文字完全一致・既存プレフィックスなし
    /// の 3 条件を満たすときだけ復元する。
    #[rstest]
    #[case(
        "OAuthスコープの狭さとdirectory.readonlyを検証",
        "test",
        Some("test: OAuthスコープの狭さとdirectory.readonlyを検証")
    )]
    #[case("件名\n\n本文", "feat", Some("feat: 件名\n\n本文"))]
    // 既にプレフィックスがある(二重にしない)
    #[case("fix: メッセージ", "test", None)]
    #[case("test: メッセージ", "test", None)]
    #[case("feat(scope): メッセージ", "test", None)]
    // 標準 type ではないタグ名
    #[case("メッセージ", "wrapper", None)]
    #[case("メッセージ", "commit", None)]
    // 大文字は type を書いた証拠として弱いので復元しない
    #[case("メッセージ", "TEST", None)]
    // 件名が空
    #[case("", "test", None)]
    fn test_restore_conventional_prefix(
        #[case] message: &str,
        #[case] tag: &str,
        #[case] expected: Option<&str>,
    ) {
        assert_eq!(
            AiService::restore_conventional_prefix(message, tag).as_deref(),
            expected,
            "message: {message:?}, tag: {tag:?}"
        );
    }

    /// 剥がせなかったタグの残骸検出。真陽性は剥がす条件から漏れた応答、
    /// 偽陽性の確認には山括弧を含む実在のコミット件名を使う
    /// (ローカル 132 リポジトリ・8315 コミットの走査で見つかった 5 件)。
    #[rstest]
    // 剥がせない形(名前不一致・属性付き・片側だけ)が件名に残った
    #[case("<foo>メッセージ</bar>", true)]
    #[case("<commit foo=\"bar\">メッセージ</commit>", true)]
    // 属性付き応答から閉じタグだけが落ちた形(clean_message_detailed の実際の出力)
    #[case("<commit foo=\"bar\">メッセージ", true)]
    #[case("<test>日本語で終わる", true)]
    #[case("メッセージ</test>", true)]
    // 実在する正常な件名(山括弧は含むが先頭・末尾のタグではない)
    #[case("fix: エスケープされた < のリンク先解釈修正", false)]
    #[case("fix: レビュー結果の<details>内チェックボックス誤検出修正", false)]
    #[case("fix: Poetry裸バージョンとComposer <>除外の更新漏れ修正", false)]
    #[case(
        "fix: Swift レンジ演算子 (..</..) のバージョントークン解析を修正",
        false
    )]
    #[case("fix(seat-tier): BigQuery ARRAY<STRUCT> 型記法修正", false)]
    #[case("feat: 機能を追加", false)]
    #[case("", false)]
    fn test_has_leftover_markup(#[case] subject: &str, #[case] expected: bool) {
        assert_eq!(
            AiService::has_leftover_markup(subject),
            expected,
            "subject: {subject:?}"
        );
    }

    /// タグ名から prefix を戻してよいか(Conventional Commits を期待しているか)の判定。
    /// 明示の prefix_type はそれだけで決まり、Auto は直近のコミットの過半数で決まる。
    #[rstest]
    #[case(Some("conventional"), &[], true)]
    // 設定値の大文字小文字は問わない
    #[case(Some("Conventional"), &[], true)]
    // 他の形式の指定を、モデルの書き癖で上書きしない
    #[case(Some("plain"), &["feat: a", "fix: b"], false)]
    #[case(Some("none"), &[], false)]
    #[case(Some("bracket"), &["feat: a"], false)]
    #[case(Some("emoji"), &[], false)]
    // Auto で履歴が無いときはプロンプト側も Conventional Commits を指示する
    #[case(None, &[], true)]
    // Auto は過半数で決まる
    #[case(None, &["feat: a", "fix: b", "[Add] c"], true)]
    #[case(None, &["feat: a", "[Fix] b", "[Add] c"], false)]
    // ちょうど半数は過半数ではない
    #[case(None, &["feat: a", "[Fix] b"], false)]
    #[case(None, &["件名だけ"], false)]
    fn test_expects_conventional_format(
        #[case] prefix_type: Option<&str>,
        #[case] recent_commits: &[&str],
        #[case] expected: bool,
    ) {
        let recent_commits: Vec<String> = recent_commits.iter().map(|c| c.to_string()).collect();
        assert_eq!(
            AiService::expects_conventional_format(prefix_type, &recent_commits),
            expected,
            "prefix_type: {prefix_type:?}, recent_commits: {recent_commits:?}"
        );
    }

    /// 件名の欠陥の種別。複数の欠陥を同時に持つ件名では、打ち切り → 複数メッセージ →
    /// タグの残骸の順で最初の 1 つを返す(警告文と生成ログの findings がこの値になる)。
    #[rstest]
    #[case("feat: 機能を追加", None)]
    #[case("", None)]
    #[case("ci: GitHub Actions CIワークフローとmise設定を", Some("truncated"))]
    #[case("ci: CI設定追加 docs: README更新", Some("multi-message"))]
    #[case("<foo>メッセージ</bar>", Some("markup"))]
    // 打ち切りと複数メッセージの両方を持つ
    #[case("ci: CI設定追加 docs: READMEを", Some("truncated"))]
    // 複数メッセージとタグの残骸の両方を持つ
    #[case("ci: CI設定追加 docs: README更新</test>", Some("multi-message"))]
    fn test_subject_defect(#[case] subject: &str, #[case] expected: Option<&str>) {
        assert_eq!(
            AiService::subject_defect(subject, None),
            expected,
            "subject: {subject:?}"
        );
    }

    #[rstest]
    #[case("test: 入力を検証", None)]
    #[case("fix(settings page)!: 入力を検証", None)]
    #[case("テスト: 入力を検証", Some("missing-prefix"))]
    #[case("入力を検証", Some("missing-prefix"))]
    #[case("fix(): 入力を検証", Some("missing-prefix"))]
    #[case("fix:入力を検証", Some("missing-prefix"))]
    fn test_explicit_conventional_subject(#[case] subject: &str, #[case] expected: Option<&str>) {
        assert_eq!(
            AiService::subject_defect(subject, Some("conventional")),
            expected
        );
        for mode in [None, Some("plain"), Some("emoji")] {
            assert_eq!(AiService::subject_defect(subject, mode), None);
        }
    }

    #[rstest]
    #[case("fix: handle API Error: request failed", false)]
    #[case("fix: match **/src/**", false)]
    #[case("#123 入力を検証\n\n- 終了コードを確認", true)]
    fn test_valid_message_format(#[case] message: &str, #[case] with_body: bool) {
        assert_eq!(
            AiService::message_format_violation(message, with_body),
            None
        );
    }

    /// 打ち切り検出。真陽性は agy 1.1.21 + GPT-OSS 120B (Medium) が exit 0 で返した応答と、
    /// 実際のコミット履歴に残っていた打ち切りコミットから採取。偽陽性ケースは同じ履歴
    /// (132 リポジトリ / 9136 コミット)で「正常なのに打ち切りと誤判定した」ものを回帰として
    /// 固定する。誤検出は正常な件名を捨ててコミット不能に至らせるため、ここが最も重要。
    #[rstest]
    // 日本語: 格助詞の直後で切れている(agy の実測応答)
    #[case("ci: GitHub Actions CIワークフローとmise設定を", true)]
    #[case("ci: GitHub Actions workflowとmise設定ファイルを", true)]
    #[case("refactor: state.rs のリトライ処理と", true)]
    #[case("docs: READMEの", true)]
    #[case("fix: 設定ファイルの読み込みが", true)]
    // 日本語: 実際のコミット履歴に残っていた打ち切り
    #[case("perf: 行コンテキスト取得を O(1) に最適化し LineIndex を", true)]
    #[case("feat: 異常状態フラグで赤ベル表示を", true)]
    #[case("ci: get-latest-tag-review と review ジョブに自動リトライ設定を", true)]
    #[case(
        "fix: Dockerfile に pnpm-workspace.yaml をコピーして CI ビルド失敗を",
        true
    )]
    // 日本語: 読点で切れている
    #[case("feat: mise 対応を追加、", true)]
    // 日本語: 正常な件名(体言止め・活用語尾)は打ち切り扱いしない
    #[case("ci: GitHub Actions CIワークフローとmise設定を追加", false)]
    #[case("feat: mise でツールバージョンを固定する", false)]
    #[case("fix: 競合状態を修正", false)]
    #[case("chore: 依存を更新", false)]
    // 日本語: 「〜に」「〜へ」で終わる体言止めは正常。実際のコミット履歴からの回帰ケースで、
    // これらを打ち切り扱いすると通常のコミットが弾かれてしまう
    #[case("feat: 再生速度をスライダーで調整可能に", false)]
    #[case("build: cc と biome のバージョンを最新へ", false)]
    #[case("fix: Gitステータス取得失敗でfail-closedに", false)]
    #[case("fix: X プロバイダ名を twitter から x に", false)]
    #[case("style: 日付横バッジ間隔を gap-3 に", false)]
    #[case("docs: READMEにmise手順を追記", false)]
    #[case("fix: 推奨の剣を名前の後ろへ、丸を SVG に", false)]
    // 日本語の件名に含まれる単独の英字を冠詞と読み違えない(実際のコミット履歴からの回帰ケース)
    #[case(
        "fix(lint): 構文ゲートの残り 2 件を「1 件目だけ出す」で塞ぐ (#57 案 A)",
        false
    )]
    // 全角括弧は日本語の注釈で非対称に使われるため打ち切り扱いしない
    #[case("docs: 調査結果（端末3912 の PC 側オーディオデバイス不安定", false)]
    // 日本語: 「こと」「もの」は助詞ではなく名詞
    #[case("docs: 変更前に確認すること", false)]
    #[case("test: 境界値を確かめるもの", false)]
    #[case("docs: 報告で使う言葉の決めごと", false)]
    // 名詞に付く「ごと」は、「ごとに分ける」のように続きがある
    #[case("feat: キャッシュをリポジトリごと", true)]
    // 英語: 前置詞・接続詞の直後で切れている
    #[case("feat: add mise support for", true)]
    #[case("fix: resolve race condition in the", true)]
    #[case("refactor: split provider command and", true)]
    // 英語: 正常な件名
    #[case("feat: add mise support for tool versions", false)]
    #[case("fix: resolve race condition in state file", false)]
    // 前置詞と同じ綴りで終わっていても、語句として完結している
    #[case("fix: keep users logged in", false)]
    #[case("feat: redirect to the dashboard after sign in", false)]
    #[case("feat(query): support GROUP BY", false)]
    #[case("feat(parser): add the keyword 'in'", false)]
    #[case("fix: don't use 'in'", false)]
    #[case("fix(ui): change the label to \"Powered by\"", false)]
    #[case("feat: Add Support For", true)]
    #[case("fix: store the log in the", true)]
    // コロンや、開く側の無い引用符で終わるものは、完結した語句ではない
    #[case("Authentication required. Please visit the URL to log in:", true)]
    #[case("feat: add support for\"", true)]
    // Conventional Commits の scope が閉じずに切れている
    #[case("feat(mise", true)]
    #[case("feat(mise): ツールバージョン固定を追加", false)]
    // 半角括弧の判定は件名全体が ASCII のときだけ。閉じていれば正常、
    // 開き数を超えて閉じているだけの件名も打ち切りではない
    #[case("feat(api): add endpoint", false)]
    #[case("fix: handle the closing paren )", false)]
    #[case("fix(parser): report an unmatched \"(\"", false)]
    #[case("fix(parser): report an unmatched '(' (line 3", true)]
    // 絵文字プレフィックス(prefix_type = "emoji")でも日本語の助詞判定は効く
    #[case("✨ 新機能を追加", false)]
    #[case("✨ 新機能を", true)]
    // 空文字は別のエラーとして扱うため、ここでは打ち切り扱いしない
    #[case("", false)]
    #[case("   ", false)]
    fn test_is_truncated_subject(#[case] subject: &str, #[case] expected: bool) {
        assert_eq!(
            AiService::is_truncated_subject(subject),
            expected,
            "subject: {subject:?}"
        );
    }

    /// 連結検出。真陽性は agy + GPT-OSS が返した実際の応答から、
    /// 偽陽性ケースは実コミット履歴 9139 件のうち「任意の `語:` を数える緩い条件」が
    /// 誤検出した件名から採取する。
    #[rstest]
    // 複数のコミットメッセージを 1 行に詰め込んだ実測応答
    #[case(
        "ci: GitHub Actions CI設定追加 docs: READMEにmise手順追記 config: mise.toml追加",
        true
    )]
    #[case(
        "ci: GitHub Actionsワークフロー追加 docs: READMEにmise設定と手順追記",
        true
    )]
    #[case(
        "ci: GitHub Actions CI導入 docs: README更新 mise: ツール構成追加",
        true
    )]
    #[case("feat: 機能追加 fix: 不具合修正", true)]
    // scope 付き・破壊的変更マーカー付きでも数える
    #[case("feat(api): 追加 fix(db): 修正", true)]
    #[case("feat!: 追加 docs: 更新", true)]
    // 正常な件名(標準 type は 1 つだけ)
    #[case("ci: GitHub Actions CIワークフローとmise設定を追加", false)]
    #[case("feat(mise): ツールバージョン固定を追加", false)]
    #[case("docs: SD質問回答テンプレート・Phase A情報抽出強化", false)]
    // 文中のコロンを type と読み違えない(実コミット履歴からの回帰ケース)
    #[case(
        "docs(memory): Codex 再 review 反映の学び 2 件追記 — CC 範囲制御は AccountRepository が解",
        false
    )]
    #[case(
        "docs(T0.1): 88 ルール台帳を新設し実ファイル突合検証を完了（trust but verify: 修正 77 件）",
        false
    )]
    #[case("fix: URL を http: から https: に変更", false)]
    // type の大文字小文字は無視して数える(モデルが `Feat:` を返すことがある)
    #[case("FEAT: 追加 FIX: 修正", true)]
    #[case("Feat: 追加 Docs: 更新", true)]
    // 同じ type が 2 回現れる連結も検出する
    #[case("revert: 取り消し revert: 再度取り消し", true)]
    // `revert:` の直後に続く種別は、取り消すコミットの件名(Conventional Commits の定型)
    #[case("revert: feat(api): add login endpoint", false)]
    #[case("revert(api)!: feat!: ログインを追加", false)]
    #[case("revert: revert: feat: ログインを追加", false)]
    #[case("revert: feat: ログインを追加 fix: 誤字を修正", true)]
    // 標準 type 以外のプレフィックス様式は数えない(bracket / colon 形式の複数連結は
    // この判定の対象外。Conventional 以外の様式では誤検出を避けることを優先する)
    #[case("[Add] 機能追加 [Fix] 不具合修正", false)]
    #[case("Add: 機能追加 Fix: 不具合修正", false)]
    #[case("", false)]
    fn test_is_concatenated_subject(#[case] subject: &str, #[case] expected: bool) {
        assert_eq!(
            AiService::is_concatenated_subject(subject),
            expected,
            "subject: {subject:?}"
        );
    }

    #[test]
    fn test_clean_message_only_whitespace() {
        assert_eq!(AiService::clean_message("   \n  \n  "), "");
    }

    #[test]
    fn test_clean_message_single_line() {
        assert_eq!(AiService::clean_message("feat: simple"), "feat: simple");
    }

    #[test]
    fn test_clean_message_multiline() {
        let message = "feat: add feature\n\n- detail 1\n- detail 2";
        assert_eq!(AiService::clean_message(message), message);
    }

    #[test]
    fn test_clean_message_nested_quotes() {
        let message = "\"'feat: add feature'\"";
        assert_eq!(AiService::clean_message(message), "feat: add feature");
    }

    #[test]
    fn test_clean_message_partial_fence() {
        // 開始フェンスのみで閉じフェンスがない場合も、フェンスの行を件名に残さない
        let message = "```\nfeat: add feature";
        assert_eq!(AiService::clean_message(message), "feat: add feature");
    }

    #[test]
    fn test_clean_message_code_block_two_lines() {
        // 開始と終了のみの2行コードブロックは中身が無いので空(空応答として扱われる)
        let message = "```\n```";
        assert_eq!(AiService::clean_message(message), "");
    }

    #[test]
    fn test_clean_message_code_block_multiline() {
        let message = "```\nfeat: add feature\n\n- detail 1\n```";
        assert_eq!(
            AiService::clean_message(message),
            "feat: add feature\n\n- detail 1"
        );
    }

    #[test]
    fn test_clean_message_body_with_empty_line() {
        let message = "feat: add feature\n\nBody text here";
        assert_eq!(AiService::clean_message(message), message);
    }

    #[test]
    fn test_clean_message_body_without_empty_line() {
        // 件名と本文の間に空行がない場合、自動挿入される
        let message = "feat: add feature\nBody text here";
        assert_eq!(
            AiService::clean_message(message),
            "feat: add feature\n\nBody text here"
        );
    }

    #[test]
    fn test_clean_message_body_multiple_lines_without_separator() {
        let message = "feat: add feature\n- detail 1\n- detail 2";
        assert_eq!(
            AiService::clean_message(message),
            "feat: add feature\n\n- detail 1\n- detail 2"
        );
    }

    #[test]
    fn test_ensure_body_separator_empty() {
        assert_eq!(AiService::ensure_body_separator(""), "");
    }

    #[test]
    fn test_ensure_body_separator_single_line() {
        assert_eq!(
            AiService::ensure_body_separator("feat: add feature"),
            "feat: add feature"
        );
    }

    #[test]
    fn test_ensure_body_separator_already_has_separator() {
        let message = "feat: add feature\n\nBody";
        assert_eq!(AiService::ensure_body_separator(message), message);
    }

    #[test]
    fn test_ensure_body_separator_missing_separator() {
        let message = "feat: add feature\nBody";
        assert_eq!(
            AiService::ensure_body_separator(message),
            "feat: add feature\n\nBody"
        );
    }

    #[test]
    fn test_ensure_body_separator_three_lines_no_separator() {
        let message = "feat: add feature\n- detail 1\n- detail 2";
        assert_eq!(
            AiService::ensure_body_separator(message),
            "feat: add feature\n\n- detail 1\n- detail 2"
        );
    }

    #[test]
    fn test_ensure_body_separator_whitespace_only_second_line() {
        let message = "feat: add feature\n   \nBody";
        // 空白のみの2行目は空行扱い
        assert_eq!(AiService::ensure_body_separator(message), message);
    }

    #[test]
    fn test_clean_message_code_block_with_language() {
        let message = "```text\nfeat: add new feature\n```";
        assert_eq!(AiService::clean_message(message), "feat: add new feature");
    }

    #[test]
    fn test_extract_error_gemini_api_error() {
        let stderr = "Some warning\n[API Error: Rate limit exceeded]\nMore text";
        let error = AiService::extract_error(stderr, &AiProvider::Antigravity);
        assert_eq!(error, "[API Error: Rate limit exceeded]");
    }

    #[test]
    fn test_extract_error_antigravity_generic() {
        // `[API Error:` でも `critical error` でも `Error:` でもないシンプルなメッセージは
        // 最初の非空行をそのまま返す (旧 Gemini 実装の固定ラベルから方針変更し、具体情報を優先する)。
        let stderr = "Some generic error";
        let error = AiService::extract_error(stderr, &AiProvider::Antigravity);
        assert_eq!(error, "Some generic error");
    }

    #[test]
    fn test_extract_error_antigravity_empty_falls_back() {
        // stderr が完全に空の場合のみ固定の "Antigravity CLI request failed" にフォールバック
        let stderr = "";
        let error = AiService::extract_error(stderr, &AiProvider::Antigravity);
        assert_eq!(error, "Antigravity CLI request failed");
    }

    #[test]
    fn test_extract_error_codex() {
        let stderr = "\nError: Something went wrong\nMore details";
        let error = AiService::extract_error(stderr, &AiProvider::Codex);
        assert_eq!(error, "Error: Something went wrong");
    }

    #[test]
    fn test_extract_error_claude() {
        let stderr = "Claude error message";
        let error = AiService::extract_error(stderr, &AiProvider::Claude);
        assert_eq!(error, "Claude error message");
    }

    #[test]
    fn test_extract_error_whitespace_only() {
        let stderr = "   \n  \n  ";
        let error = AiService::extract_error(stderr, &AiProvider::Claude);
        assert_eq!(error, "API request failed");
    }

    #[test]
    fn test_extract_error_gemini_license_error() {
        let stderr = "Warning: something\nAn unexpected critical error occurred:Error: license check failed\nMore info";
        let error = AiService::extract_error(stderr, &AiProvider::Antigravity);
        assert!(error.contains("critical error") || error.contains("Error:"));
    }

    #[test]
    fn test_extract_error_gemini_critical_error() {
        let stderr = "An unexpected critical error occurred:Error: something bad";
        let error = AiService::extract_error(stderr, &AiProvider::Antigravity);
        assert!(error.contains("critical error"));
    }

    #[test]
    fn test_extract_error_gemini_multiple_api_errors() {
        let stderr = "[API Error: first]\n[API Error: second]";
        let error = AiService::extract_error(stderr, &AiProvider::Antigravity);
        // 最初の API Error を返す
        assert_eq!(error, "[API Error: first]");
    }

    #[test]
    fn test_extract_error_codex_auth_error() {
        let stderr =
            "Reading prompt from stdin...\nERROR: Your access token could not be refreshed";
        let error = AiService::extract_error(stderr, &AiProvider::Codex);
        assert!(error.starts_with("ERROR:"));
    }

    #[test]
    fn test_extract_error_codex_error_prefix_priority() {
        let stderr = "error in something\nERROR: specific error message";
        let error = AiService::extract_error(stderr, &AiProvider::Codex);
        // "ERROR:" で始まる行が優先される
        assert_eq!(error, "ERROR: specific error message");
    }

    #[test]
    fn test_extract_error_codex_reconnecting_skipped() {
        let stderr = "Reconnecting to server...\nReading prompt from stdin...\nActual error here";
        let error = AiService::extract_error(stderr, &AiProvider::Codex);
        assert_eq!(error, "Actual error here");
    }

    /// "reconnecting" と "error" が同じ行に同居する場合は再接続ログとして扱い、
    /// その後ろにある本物のエラー行を採用する。
    /// 例: `Reconnecting after error: connection reset` のような再接続ログを
    /// API エラー本体と誤検出しないための不変条件を固定する。
    #[test]
    fn test_extract_error_codex_skips_reconnecting_line_even_when_it_contains_error_keyword() {
        let stderr = "Reconnecting after error: connection reset\nERROR: rate limit exceeded";
        let error = AiService::extract_error(stderr, &AiProvider::Codex);
        // 先頭行に "error" は含むが "reconnecting" を含むためスキップされ、
        // 後続の "ERROR:" 行が選ばれる。
        assert_eq!(error, "ERROR: rate limit exceeded");
    }

    /// `Reconnecting` のような再接続ログだけが流れて、本物のエラー行が無いケースでも
    /// "Codex API request failed" のジェネリックフォールバックに落ちることを保証する。
    /// `lines().rev().find(...)` で `Reconnecting`/`Reading prompt` が除外されるため、
    /// 全ての行が除外対象だと唯一 unwrap_or 経路に到達する。
    #[test]
    fn test_extract_error_codex_only_reconnecting_lines_falls_back_to_generic() {
        let stderr = "Reconnecting to server...\nReading prompt from stdin...\n";
        let error = AiService::extract_error(stderr, &AiProvider::Codex);
        assert_eq!(error, "Codex API request failed");
    }

    #[test]
    fn test_extract_error_opencode_empty() {
        let stderr = "";
        let error = AiService::extract_error(stderr, &AiProvider::Opencode);
        assert_eq!(error, "opencode request failed");
    }

    #[test]
    fn test_extract_error_opencode_generic() {
        let stderr = "some log message";
        let error = AiService::extract_error(stderr, &AiProvider::Opencode);
        assert_eq!(error, "some log message");
    }

    #[test]
    fn test_extract_error_opencode_with_error() {
        let stderr = "log\nerror: connection failed\nmore log";
        let error = AiService::extract_error(stderr, &AiProvider::Opencode);
        assert_eq!(error, "error: connection failed");
    }

    #[test]
    fn test_extract_error_opencode_reads_colored_json_diagnostic() {
        let stderr = concat!(
            "DEBUG level=error startup log\n",
            "\x1b[91m\x1b[1mError: \x1b[0m{\r\n",
            r#"  "name": "UnknownError", "data": {"message": "Unexpected server error.", "ref": "err_b53777a9", "body": "raw response"}"#,
            "\r\n}\r\nmore logs\n",
        );
        let error = AiService::extract_error(stderr, &AiProvider::Opencode);
        assert_eq!(
            error,
            "UnknownError: Unexpected server error. (err_b53777a9)"
        );
    }

    #[test]
    fn test_extract_error_opencode_strips_color_from_plain_diagnostic() {
        let stderr = "\x1b[91m\x1b[1mError: \x1b[0mTransport: ECONNREFUSED: Unable to connect.\n";
        let error = AiService::extract_error(stderr, &AiProvider::Opencode);
        assert_eq!(error, "Error: Transport: ECONNREFUSED: Unable to connect.");
    }

    #[test]
    fn test_extract_error_opencode_with_failed() {
        let stderr = "some failed operation";
        let error = AiService::extract_error(stderr, &AiProvider::Opencode);
        assert_eq!(error, "some failed operation");
    }

    #[test]
    fn test_extract_error_apple_intelligence_empty() {
        let stderr = "";
        let error = AiService::extract_error(stderr, &AiProvider::AppleIntelligence);
        assert_eq!(error, "Apple Intelligence request failed");
    }

    #[test]
    fn test_extract_error_apple_intelligence_with_error() {
        let stderr = "Info message\nError: model not available\nDetails";
        let error = AiService::extract_error(stderr, &AiProvider::AppleIntelligence);
        assert_eq!(error, "Error: model not available");
    }

    #[test]
    fn test_extract_error_apple_intelligence_generic() {
        let stderr = "some generic info\nno Error: prefix here";
        let error = AiService::extract_error(stderr, &AiProvider::AppleIntelligence);
        assert_eq!(error, "some generic info");
    }

    #[test]
    fn test_extract_error_empty_stderr() {
        let stderr = "";
        // Claude は "API request failed" を返す
        let error = AiService::extract_error(stderr, &AiProvider::Claude);
        assert_eq!(error, "API request failed");
        // Codex は "Codex API request failed" を返す
        let error = AiService::extract_error(stderr, &AiProvider::Codex);
        assert_eq!(error, "Codex API request failed");
    }

    #[rstest]
    #[case(
        "Starting session\n  error: unexpected argument '--foo'\nUsage: grok [OPTIONS]",
        "error: unexpected argument '--foo'"
    )]
    #[case("\nYou need to login\nRun `grok login`", "You need to login")]
    #[case(" \n", "Grok CLI request failed")]
    fn test_extract_error_grok(#[case] stderr: &str, #[case] expected: &str) {
        assert_eq!(
            AiService::extract_error(stderr, &AiProvider::Grok),
            expected
        );
    }

    // ============================================================
    // AiService::from_config のテスト
    // ============================================================

    #[test]
    fn test_ai_service_from_config_default() {
        let config = Config::default();
        let service = AiService::from_config(&config);

        assert_eq!(service.language, "Japanese");
        let expected_len = if cfg!(all(target_os = "macos", feature = "apple-ai")) {
            6
        } else {
            5
        };
        assert_eq!(service.steps.len(), expected_len);
        assert_eq!(
            service.models.antigravity,
            Config::default().models.antigravity
        );
        assert_eq!(service.models.codex, Config::default().models.codex);
        assert_eq!(service.models.claude, "haiku");
        assert_eq!(service.models.opencode, Config::default().models.opencode);
        assert_eq!(service.timeout_seconds, 60);
    }

    #[test]
    fn test_ai_service_from_config_custom_providers() {
        // 設定ファイルに旧 "gemini" 文字列を書いた場合、from_str で Antigravity にマップされる。
        let config = Config {
            providers: vec![
                ProviderStep::from_provider("claude"),
                ProviderStep::from_provider("gemini"),
            ],
            ..Default::default()
        };
        let service = AiService::from_config(&config);

        // reorder_stepsで順序が変わる可能性があるため、含有のみ検証
        assert_eq!(service.steps.len(), 2);
        let providers: Vec<&str> = service.steps.iter().map(|s| s.provider.as_str()).collect();
        assert!(providers.contains(&"claude"));
        // "gemini" は from_str では Antigravity 扱いだが、ProviderStep.provider 文字列は
        // 入力のまま保持される (正規化はキー比較側で行う) ため "gemini" のまま残る。
        assert!(providers.contains(&"gemini"));
    }

    #[test]
    fn test_ai_service_from_config_detects_legacy_gemini_alias_in_providers() {
        // providers に "gemini" を含む場合、legacy エイリアス検出フラグが立つ。
        let config = Config {
            providers: vec![
                ProviderStep::from_provider("gemini"),
                ProviderStep::from_provider("claude"),
            ],
            ..Default::default()
        };
        let service = AiService::from_config(&config);
        assert!(
            service.legacy_gemini_alias_detected,
            "providers に 'gemini' があれば legacy alias 検出フラグが立つべき"
        );
    }

    #[test]
    fn test_ai_service_from_config_no_legacy_alias_for_clean_config() {
        // デフォルト設定 (providers に 'gemini' エイリアスなし) では legacy 検出されない。
        let config = Config::default();
        let service = AiService::from_config(&config);
        assert!(!service.legacy_gemini_alias_detected);
    }

    #[test]
    fn test_ai_service_from_config_invalid_providers_fallback() {
        let config = Config {
            providers: vec![
                ProviderStep::from_provider("invalid"),
                ProviderStep::from_provider("unknown"),
            ],
            ..Default::default()
        };
        let service = AiService::from_config(&config);

        // 無効なプロバイダーのみの場合はデフォルトにフォールバック
        let expected_len = if cfg!(all(target_os = "macos", feature = "apple-ai")) {
            6
        } else {
            5
        };
        assert_eq!(service.steps.len(), expected_len);
    }

    #[test]
    fn test_ai_service_from_config_custom_language() {
        let config = Config {
            language: "English".to_string(),
            ..Default::default()
        };
        let service = AiService::from_config(&config);

        assert_eq!(service.language, "English");
    }

    #[test]
    fn test_ai_service_from_config_custom_models() {
        let mut config = Config::default();
        config.models.antigravity = "pro".to_string();
        config.models.codex = "gpt-4".to_string();
        config.models.claude = "opus".to_string();
        let service = AiService::from_config(&config);

        assert_eq!(service.models.antigravity, "pro");
        assert_eq!(service.models.codex, "gpt-4");
        assert_eq!(service.models.claude, "opus");
    }

    #[test]
    fn test_ai_service_from_config_codex_reasoning_effort() {
        let config = Config {
            codex_reasoning_effort: "high".to_string(),
            ..Config::default()
        };
        let service = AiService::from_config(&config);

        assert_eq!(service.codex_reasoning_effort, "high");
    }

    #[test]
    fn test_ai_service_from_config_default_reasoning_effort_is_low() {
        let config = Config::default();
        let service = AiService::from_config(&config);

        assert_eq!(service.codex_reasoning_effort, "low");
    }

    // ============================================================
    // AiService::default のテスト
    // ============================================================

    #[test]
    fn test_ai_service_default() {
        let service = AiService::default();

        assert_eq!(service.language, "Japanese");
        let expected_len = if cfg!(all(target_os = "macos", feature = "apple-ai")) {
            6
        } else {
            5
        };
        assert_eq!(service.steps.len(), expected_len);
        assert_eq!(service.steps[0].provider, "opencode");
        assert_eq!(service.steps[1].provider, "grok");
        assert_eq!(service.steps[2].provider, "antigravity");
        assert_eq!(service.steps[3].provider, "codex");
        assert_eq!(service.steps[4].provider, "claude");
        if cfg!(all(target_os = "macos", feature = "apple-ai")) {
            assert_eq!(service.steps[5].provider, "apple-intelligence");
        }
    }

    // ============================================================
    // format_command_for_debug テスト
    // ============================================================

    #[test]
    fn test_format_command_for_debug_antigravity() {
        // Antigravity CLI (`agy`) はモデルや debug フラグを持たないので、`agy -p 'PROMPT'` のみ表示される。
        let service = AiService::new();
        let cmd = service.format_command_for_debug(
            &AiProvider::Antigravity,
            &service.models.antigravity.clone(),
            &ProviderStep::from_provider("antigravity"),
            "test prompt",
            None,
        );
        assert!(
            cmd.starts_with("agy "),
            "expected `agy` invocation, got: {}",
            cmd
        );
        assert!(cmd.contains("-p 'test prompt'"));
        // AiService::new() のデフォルトモデルが --model として付与される
        assert!(cmd.contains("--model 'gemini-4-hydrogen-low'"));
        assert!(!cmd.contains("--debug"));
    }

    #[test]
    fn test_format_command_for_debug_codex() {
        let service = AiService::new();
        let cmd = service.format_command_for_debug(
            &AiProvider::Codex,
            &service.models.codex.clone(),
            &ProviderStep::from_provider("codex"),
            "test prompt",
            None,
        );
        assert!(cmd.contains("codex --disable hooks -c model_reasoning_effort='low' exec"));
        assert!(cmd.contains("-o '<output_file>'"));
        assert!(cmd.contains("echo 'test prompt'"));
    }

    #[test]
    fn test_format_command_for_debug_claude() {
        let service = AiService::new();
        let cmd = service.format_command_for_debug(
            &AiProvider::Claude,
            &service.models.claude.clone(),
            &ProviderStep::from_provider("claude"),
            "test prompt",
            None,
        );
        assert!(cmd.contains("claude --model"));
        assert!(cmd.contains("-p"));
        assert!(cmd.contains("echo 'test prompt'"));
    }

    #[test]
    fn test_format_command_for_debug_opencode() {
        let service = AiService::new();
        let temp_path = std::path::Path::new("/tmp/git-sc-prompt-12345.txt");
        let cmd = service.format_command_for_debug(
            &AiProvider::Opencode,
            &service.models.opencode.clone(),
            &ProviderStep::from_provider("opencode"),
            "test prompt",
            Some(temp_path),
        );
        assert!(cmd.contains("opencode run"));
        assert!(cmd.contains(&format!("-m '{}'", service.models.opencode)));
        assert!(cmd.contains("-f '/tmp/git-sc-prompt-12345.txt'"));
    }

    #[test]
    fn test_format_command_for_debug_opencode_with_model() {
        let mut service = AiService::new();
        service.models.opencode = "opencode/some-model".to_string();
        let temp_path = std::path::Path::new("/tmp/git-sc-prompt-12345.txt");
        let cmd = service.format_command_for_debug(
            &AiProvider::Opencode,
            "opencode/some-model",
            &ProviderStep::from_provider("opencode"),
            "test prompt",
            Some(temp_path),
        );
        assert!(cmd.contains("opencode run"));
        assert!(cmd.contains("-m 'opencode/some-model'"));
        assert!(cmd.contains("-f '/tmp/git-sc-prompt-12345.txt'"));
    }

    #[test]
    fn test_format_command_for_debug_opencode_no_path() {
        let service = AiService::new();
        let cmd = service.format_command_for_debug(
            &AiProvider::Opencode,
            &service.models.opencode.clone(),
            &ProviderStep::from_provider("opencode"),
            "test prompt",
            None,
        );
        assert!(cmd.contains("opencode run"));
        assert!(cmd.contains("-f '<temp_file>'"));
    }

    #[test]
    fn test_format_command_for_debug_grok() {
        let service = AiService::new();
        let temp_path = std::path::Path::new("/tmp/git-sc-prompt-grok.txt");
        let cmd = service.format_command_for_debug(
            &AiProvider::Grok,
            &service.models.grok.clone(),
            &ProviderStep::from_provider("grok"),
            "test prompt",
            Some(temp_path),
        );
        assert!(cmd.starts_with("grok "), "grok から始まるべき: {}", cmd);
        assert!(cmd.contains("--output-format plain"));
        assert!(cmd.contains("--sandbox read-only"));
        assert!(cmd.contains("--no-plan"));
        assert!(cmd.contains("--no-memory"));
        assert!(cmd.contains("--disable-web-search"));
        assert!(cmd.contains("--max-turns 1"));
        assert!(cmd.contains("--verbatim"));
        assert!(cmd.contains("--prompt-file '/tmp/git-sc-prompt-grok.txt'"));
        assert!(!cmd.contains(" -m "));
    }

    #[test]
    fn test_format_command_for_debug_grok_with_model() {
        let mut service = AiService::new();
        service.models.grok = "custom-model".to_string();
        let temp_path = std::path::Path::new("/tmp/git-sc-prompt-grok.txt");
        let cmd = service.format_command_for_debug(
            &AiProvider::Grok,
            "custom-model",
            &ProviderStep::from_provider("grok"),
            "test prompt",
            Some(temp_path),
        );
        assert!(cmd.contains("-m 'custom-model'"));
        assert!(cmd.contains("--prompt-file '/tmp/git-sc-prompt-grok.txt'"));
    }

    #[test]
    fn test_format_command_for_debug_grok_no_path() {
        let service = AiService::new();
        let cmd = service.format_command_for_debug(
            &AiProvider::Grok,
            &service.models.grok.clone(),
            &ProviderStep::from_provider("grok"),
            "test prompt",
            None,
        );
        assert!(cmd.contains("--prompt-file '<temp_file>'"));
    }

    #[test]
    fn test_format_command_for_debug_apple_intelligence() {
        let service = AiService::new();
        let cmd = service.format_command_for_debug(
            &AiProvider::AppleIntelligence,
            "",
            &ProviderStep::from_provider("apple-intelligence"),
            "test prompt",
            None,
        );
        assert!(cmd.contains("apple-ai"));
        assert!(cmd.contains("echo 'test prompt'"));
    }

    #[test]
    fn test_format_command_for_debug_prompt_with_single_quotes() {
        let service = AiService::new();
        let cmd = service.format_command_for_debug(
            &AiProvider::Antigravity,
            &service.models.antigravity.clone(),
            &ProviderStep::from_provider("antigravity"),
            "it's a test",
            None,
        );
        assert!(cmd.contains("it'\\''s a test"));
    }

    #[test]
    fn test_format_command_for_debug_antigravity_with_model() {
        // antigravity モデルを指定すると、デバッグ表示に `--model` が現れる。
        let mut service = AiService::new();
        service.models.antigravity = "GPT-OSS 120B (Medium)".to_string();
        let cmd = service.format_command_for_debug(
            &AiProvider::Antigravity,
            "GPT-OSS 120B (Medium)",
            &ProviderStep::from_provider("antigravity"),
            "test",
            None,
        );
        assert!(cmd.contains("agy --model 'GPT-OSS 120B (Medium)' -p 'test'"));
    }

    #[test]
    fn test_format_command_for_debug_codex_empty_model() {
        let mut service = AiService::new();
        service.models.codex = String::new();
        let cmd = service.format_command_for_debug(
            &AiProvider::Codex,
            "",
            &ProviderStep::from_provider("codex"),
            "test",
            None,
        );
        assert!(cmd.contains("codex --disable hooks -c model_reasoning_effort='low' exec"));
        assert!(!cmd.contains("--model"));
    }

    #[test]
    fn test_format_command_for_debug_codex_always_disables_hooks() {
        let service = AiService::new();
        let cmd = service.format_command_for_debug(
            &AiProvider::Codex,
            &service.models.codex.clone(),
            &ProviderStep::from_provider("codex"),
            "test",
            None,
        );
        assert!(
            cmd.contains("--disable hooks"),
            "Codex 呼び出しでは常に --disable hooks が付くべき: {}",
            cmd
        );
    }

    #[test]
    fn test_format_command_for_debug_codex_custom_reasoning_effort() {
        let mut service = AiService::new();
        service.codex_reasoning_effort = "high".to_string();
        let cmd = service.format_command_for_debug(
            &AiProvider::Codex,
            &service.models.codex.clone(),
            &ProviderStep::from_provider("codex"),
            "test",
            None,
        );
        assert!(cmd.contains("-c model_reasoning_effort='high'"));
        assert!(!cmd.contains("model_reasoning_effort='low'"));
    }

    #[test]
    fn test_format_command_for_debug_codex_empty_reasoning_effort_omits_flag() {
        let mut service = AiService::new();
        service.codex_reasoning_effort = String::new();
        let cmd = service.format_command_for_debug(
            &AiProvider::Codex,
            &service.models.codex.clone(),
            &ProviderStep::from_provider("codex"),
            "test",
            None,
        );
        assert!(cmd.contains("codex --disable hooks exec"));
        assert!(!cmd.contains("model_reasoning_effort"));
    }

    /// Grok: 一時ファイルとフラグ群が正しく組み立てられ、stdin を使わないこと
    #[test]
    fn test_build_provider_command_grok_uses_prompt_file() {
        let service = AiService::new();
        let prompt_file = TempFile::create_with_content(b"test").unwrap();

        let (cmd, uses_stdin) = service
            .build_provider_command(
                &AiProvider::Grok,
                &ProviderStep::from_provider("grok"),
                &service.models.grok,
                "test",
                Some(&prompt_file),
                None,
            )
            .unwrap();
        assert!(!cmd.get_args().any(|arg| arg == "-m"));
        let debug = format!("{:?}", cmd);

        assert!(!uses_stdin, "grok は stdin を使わない (--prompt-file 経由)");
        // 副作用抑制フラグが全て含まれる
        assert!(debug.contains("\"--output-format\""));
        assert!(debug.contains("\"plain\""));
        assert!(debug.contains("\"--sandbox\""));
        assert!(debug.contains("\"read-only\""));
        assert!(debug.contains("\"--no-plan\""));
        assert!(debug.contains("\"--no-memory\""));
        assert!(debug.contains("\"--disable-web-search\""));
        assert!(debug.contains("\"--max-turns\""));
        assert!(debug.contains("\"--verbatim\""));
        assert!(debug.contains("\"--prompt-file\""));
        // grok にはパスの `\` を `/` に正規化して渡す (provider_command.rs)。Debug 表記は
        // Windows でパスの `\` をエスケープするので、正規化したパスと引数そのものを比べる
        let expected = prompt_file.path().to_string_lossy().replace('\\', "/");
        assert!(
            cmd.get_args().any(|arg| arg.to_string_lossy() == expected),
            "--prompt-file に {expected} が渡っていない: {debug}"
        );
    }

    /// Grok: モデル指定があれば `-m <model>` を付与すること
    #[test]
    fn test_build_provider_command_grok_passes_model() {
        let mut service = AiService::new();
        service.models.grok = "custom-model".to_string();
        let prompt_file = TempFile::create_with_content(b"test").unwrap();

        let (cmd, _) = service
            .build_provider_command(
                &AiProvider::Grok,
                &ProviderStep::from_provider("grok"),
                "custom-model",
                "test",
                Some(&prompt_file),
                None,
            )
            .unwrap();
        let debug = format!("{:?}", cmd);

        assert!(debug.contains("\"-m\""));
        assert!(debug.contains("\"custom-model\""));
    }

    /// Grok: モデル未指定(空)なら `-m` を付けないこと
    #[test]
    fn test_build_provider_command_grok_no_model_when_empty() {
        let mut service = AiService::new();
        service.models.grok = String::new();
        let prompt_file = TempFile::create_with_content(b"test").unwrap();

        let (cmd, _) = service
            .build_provider_command(
                &AiProvider::Grok,
                &ProviderStep::from_provider("grok"),
                "",
                "test",
                Some(&prompt_file),
                None,
            )
            .unwrap();
        let debug = format!("{:?}", cmd);

        assert!(!debug.contains("\"-m\""));
    }

    #[test]
    fn test_build_provider_command_codex_uses_output_file() {
        let service = AiService::new();
        let output_file = TempFile::create_with_content(b"").unwrap();

        let (cmd, uses_stdin) = service
            .build_provider_command(
                &AiProvider::Codex,
                &ProviderStep::from_provider("codex"),
                "",
                "test",
                None,
                Some(&output_file),
            )
            .unwrap();
        let debug = format!("{:?}", cmd);

        assert!(uses_stdin);
        assert!(debug.contains("\"-o\""));
        // Debug 表記は Windows でパスの `\` を `\\` にエスケープするので、引数そのものと比べる
        assert!(
            cmd.get_args()
                .any(|arg| arg == output_file.path().as_os_str())
        );
    }

    #[cfg(windows)]
    #[test]
    fn test_windows_agy_passes_prompt_literally_and_refuses_batch_files() {
        let service = AiService::new();
        let dir = tempfile::tempdir().unwrap();
        let mut step = ProviderStep::from_provider("agy");
        step.env
            .insert("Path".into(), dir.path().to_str().unwrap().into());
        let model = "Gemini 3.5 Flash (Low)";
        let prompt = "差分\n\"apples & pears\"\n%PATH%";
        for extension in ["exe", "cmd", "bat"] {
            let bin = format!("agy.{extension}");
            fs::write(dir.path().join(&bin), []).unwrap();
            step.command = Some(vec![bin.clone()]);
            let result = service.build_provider_command(
                &AiProvider::Antigravity,
                &step,
                model,
                prompt,
                None,
                None,
            );
            if extension == "exe" {
                let (cmd, stdin) = result.unwrap();
                assert_eq!(Path::new(cmd.get_program()), dir.path().join(bin));
                assert_eq!(
                    cmd.get_args().collect::<Vec<_>>(),
                    ["--model", model, "-p", prompt]
                );
                assert!(!stdin);
            } else {
                assert!(result.unwrap_err().to_string().contains("agy.exe"));
            }
        }
    }

    #[rstest]
    #[case("retired", "invalid model selection", &["retired", "bundled"])]
    #[case("retired", "both retired", &["retired", "bundled", "CLI"])]
    #[case("bundled", "both retired", &["bundled", "CLI"])]
    #[case("retired", "Unauthorized", &["retired"])]
    fn test_model_fallback_order(
        #[case] initial: &str,
        #[case] diagnostic: &str,
        #[case] expected: &[&str],
    ) {
        let dir = tempfile::tempdir().unwrap();
        let trace = dir.path().join("models.txt");
        let mut service = AiService::new();
        service.set_provider_override(AiProvider::Antigravity);
        let bundled = ModelsConfig::default().antigravity;
        service.models.antigravity = if initial == "bundled" {
            bundled.clone()
        } else {
            initial.into()
        };
        let step = &mut service.steps[0];
        // git alias を疑似 CLI として使い、Windows でも実際のネイティブ argv を通す。
        let alias = r#"alias.generate=!f() {
            model=CLI
            if test "$1" = --model; then model=$2; fi
            printf '%s\n' "$model" >> "$TRACE"
            if test "$model" = retired || { test "$DIAG" = 'both retired' && test "$model" != CLI; }; then
                if test "$DIAG" = Unauthorized; then echo Unauthorized >&2; else echo 'error: invalid model selection' >&2; fi
                exit 1
            fi
            echo 'fix: handle missing model'
        }; f"#;
        step.command = Some(vec![
            "git".into(),
            "-c".into(),
            alias.into(),
            "generate".into(),
        ]);
        step.env
            .insert("TRACE".into(), trace.to_str().unwrap().replace('\\', "/"));
        step.env.insert("DIAG".into(), diagnostic.into());
        let result =
            service.generate_commit_message("diff", &[], Some("conventional"), false, true, None);
        assert_eq!(result.is_ok(), diagnostic != "Unauthorized", "{result:?}");
        let attempts = fs::read_to_string(trace).unwrap();
        let expected: Vec<_> = expected
            .iter()
            .map(|m| if *m == "bundled" { &bundled } else { *m })
            .collect();
        assert_eq!(attempts.lines().collect::<Vec<_>>(), expected);
    }

    #[cfg(windows)]
    #[test]
    fn test_opencode_recovers_from_missing_bun_metadata_on_path() {
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("broken bin");
        let working = dir.path().join("working bin");
        fs::create_dir(&broken).unwrap();
        fs::create_dir(&working).unwrap();
        fs::write(
            broken.join("opencode.cmd"),
            "@echo off\r\necho error: could not find bin metadata file 1>&2\r\nexit /b 1\r\n",
        )
        .unwrap();
        fs::write(working.join("opencode.cmd"), "@echo off\r\nif not \"%1\"==\"fixed\" exit /b 2\r\nif not exist \"%~7\" exit /b 3\r\necho fix: use working OpenCode\r\n").unwrap();
        // npm の拡張子なしの POSIX ランチャーが .cmd を隠さないことも確認する。
        fs::write(working.join("opencode"), "#!/bin/sh\n").unwrap();
        let mut step = ProviderStep::from_provider("opencode");
        step.command = Some(vec!["opencode".into(), "fixed".into()]);
        step.env.insert(
            "PATH".into(),
            std::env::join_paths([&broken, &working])
                .unwrap()
                .into_string()
                .unwrap(),
        );
        let service = AiService::new();
        let mut captured = CapturedOutput::default();
        let message = service
            .call_provider_inner(
                &AiProvider::Opencode,
                &step,
                "mock/model",
                &CommitPrompt::Tagged("prompt".into()),
                &mut captured,
            )
            .unwrap();
        assert_eq!(message.message, "fix: use working OpenCode");
        step.command = Some(vec![broken.join("opencode.cmd").to_str().unwrap().into()]);
        let error = service
            .call_provider_inner(
                &AiProvider::Opencode,
                &step,
                "mock/model",
                &CommitPrompt::Tagged("prompt".into()),
                &mut captured,
            )
            .unwrap_err();
        assert!(error.to_string().contains("bin metadata"));
    }

    /// Antigravity (Unix系) はプロンプトを `-p` 引数で渡し、stdin を使わないこと
    #[cfg(not(windows))]
    #[test]
    fn test_build_provider_command_antigravity_passes_prompt_as_arg() {
        let service = AiService::new();

        let (cmd, uses_stdin) = service
            .build_provider_command(
                &AiProvider::Antigravity,
                &ProviderStep::from_provider("antigravity"),
                "",
                "feat: test",
                None,
                None,
            )
            .unwrap();
        let debug = format!("{:?}", cmd);

        assert!(!uses_stdin);
        assert!(debug.contains("\"-p\""));
        assert!(debug.contains("feat: test"));
    }

    /// Antigravity: モデル指定があれば `--model` を付与すること
    #[cfg(not(windows))]
    #[test]
    fn test_build_provider_command_antigravity_passes_model() {
        let mut service = AiService::new();
        service.models.antigravity = "GPT-OSS 120B (Medium)".to_string();

        let (cmd, _) = service
            .build_provider_command(
                &AiProvider::Antigravity,
                &ProviderStep::from_provider("antigravity"),
                "GPT-OSS 120B (Medium)",
                "feat: test",
                None,
                None,
            )
            .unwrap();
        let debug = format!("{:?}", cmd);

        assert!(debug.contains("\"--model\""));
        assert!(debug.contains("GPT-OSS 120B (Medium)"));
    }

    /// Antigravity: モデル未指定(空)なら `--model` を付けないこと
    #[cfg(not(windows))]
    #[test]
    fn test_build_provider_command_antigravity_no_model_when_empty() {
        let mut service = AiService::new();
        service.models.antigravity = String::new();

        let (cmd, _) = service
            .build_provider_command(
                &AiProvider::Antigravity,
                &ProviderStep::from_provider("antigravity"),
                "",
                "feat: test",
                None,
                None,
            )
            .unwrap();
        let debug = format!("{:?}", cmd);

        assert!(!debug.contains("--model"));
    }

    /// Apple Intelligence の system instructions が prefix_type に連動すること。
    /// 旧実装は Conventional Commits を固定強制しており、prefix_type 設定
    /// (none/bracket/emoji等)や過去コミット様式への自動追従と矛盾していた。
    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[test]
    fn test_apple_instructions_follow_prefix_type() {
        // conventional: 従来どおり type prefix を強制する。ただし `feat:` のような
        // 「type + コロン」の形は instructions 内に一切現れてはいけない。~3B の
        // on-device モデルはそれを説明ではなく出力例として写し取り、
        // `fix: docs: README を更新` のような二重プレフィックスを書く
        // (実測 2026-09-17: 縮約が要る大きい diff 4 件すべてで発生し、
        // コロンを外した表記に変えたところ 0 件になった)
        let conventional =
            AiService::build_apple_instructions("Japanese", Some("conventional"), false);
        assert!(conventional.contains("Japanese"));
        assert!(conventional.contains("MUST start with exactly ONE type prefix"));
        assert!(conventional.contains("feat = "));
        for prefix_type in crate::ai::prompt::CONVENTIONAL_TYPES {
            assert!(
                !conventional.contains(&format!("{}: ", prefix_type)),
                "instructions に `{}: ` が現れるとモデルがそれをオウム返しする",
                prefix_type
            );
        }

        // none/plain: prefix の禁止を明示(固定強制の矛盾が解消されていること)
        let none = AiService::build_apple_instructions("Japanese", Some("none"), false);
        assert!(none.contains("MUST NOT start with any type prefix"));
        let plain = AiService::build_apple_instructions("Japanese", Some("plain"), false);
        assert!(plain.contains("MUST NOT start with any type prefix"));

        // bracket: 角括弧形式を強制
        let bracket = AiService::build_apple_instructions("Japanese", Some("bracket"), false);
        assert!(bracket.contains("[Add]"));
        assert!(!bracket.contains("MUST start with exactly ONE type prefix"));

        // カスタム prefix はそのまま指示に含める
        let custom = AiService::build_apple_instructions("Japanese", Some("MYPROJ-"), false);
        assert!(custom.contains("MYPROJ-"));

        // 自動判定(直近コミットあり): 模倣を強制しつつ、具体的な prefix 例を
        // 含めない(小型モデルが例をオウム返しするのを防ぐ)
        let auto = AiService::build_apple_instructions("Japanese", None, true);
        assert!(auto.contains("MUST imitate their format"));
        assert!(!auto.contains("feat:"));
        assert!(!auto.contains("[Add]"));

        // 自動判定(直近コミットなし): プロンプト側のフォールバックと同じく
        // conventional ルールで揃える
        let auto_empty = AiService::build_apple_instructions("Japanese", None, false);
        assert!(auto_empty.contains("MUST start with exactly ONE type prefix"));
    }

    #[test]
    fn test_format_command_for_debug_claude_empty_model() {
        let mut service = AiService::new();
        service.models.claude = String::new();
        let cmd = service.format_command_for_debug(
            &AiProvider::Claude,
            "",
            &ProviderStep::from_provider("claude"),
            "test",
            None,
        );
        assert!(cmd.contains("claude"));
        assert!(cmd.contains("-p"));
        assert!(!cmd.contains("--model"));
    }

    #[test]
    fn test_format_command_for_debug_opencode_empty_model() {
        let mut service = AiService::new();
        service.models.opencode = String::new();
        let temp_path = std::path::Path::new("/tmp/test.txt");
        let cmd = service.format_command_for_debug(
            &AiProvider::Opencode,
            "",
            &ProviderStep::from_provider("opencode"),
            "test",
            Some(temp_path),
        );
        assert!(cmd.contains("opencode run"));
        assert!(!cmd.contains("-m"));
        assert!(cmd.contains("-f '/tmp/test.txt'"));
    }

    // ============================================================
    // (AiProvider config_key のテストは Antigravity への移行に伴い
    //  ファイル冒頭の test_ai_provider_config_key で再定義済み)
    // ============================================================

    // AiService set_debug のテスト
    // ============================================================

    #[test]
    fn test_ai_service_set_debug() {
        let mut service = AiService::new();
        assert!(!service.debug);
        service.set_debug(true);
        assert!(service.debug);
        service.set_debug(false);
        assert!(!service.debug);
    }

    // ============================================================
    // AiService language のテスト
    // ============================================================

    #[test]
    fn test_ai_service_language_getter() {
        let service = AiService::new();
        assert_eq!(service.language(), "Japanese");
    }

    #[test]
    fn test_ai_service_language_after_set() {
        let mut service = AiService::new();
        service.set_language("French".to_string());
        assert_eq!(service.language(), "French");
    }

    // ============================================================
    // AiService from_config with cooldown のテスト
    // ============================================================

    // ============================================================
    // Apple Intelligence 統合テスト (cargo test --features apple-ai -- --ignored)
    // ============================================================

    /// Conventional Commits の有効なプレフィックス一覧
    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    const CONVENTIONAL_PREFIXES: &[&str] = &[
        "feat", "fix", "docs", "style", "refactor", "perf", "test", "build", "ci", "chore",
        "revert",
    ];

    /// 生成メッセージが Conventional Commits 形式かチェック
    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    fn is_conventional_commit(message: &str) -> bool {
        let first_line = message.lines().next().unwrap_or("");
        CONVENTIONAL_PREFIXES.iter().any(|p| {
            first_line.starts_with(&format!("{}:", p)) || first_line.starts_with(&format!("{}(", p))
        })
    }

    /// Apple Intelligence が利用可能ならプロンプトを送って結果を返す。
    /// 利用不可ならNoneを返す（テストスキップ用）。
    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    fn try_apple_intelligence(
        diff: &str,
        prefix_type: Option<&str>,
        with_body: bool,
    ) -> Option<Result<String, AppError>> {
        try_apple_with_language(diff, prefix_type, with_body, "English")
    }

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    fn try_apple_with_language(
        diff: &str,
        prefix_type: Option<&str>,
        with_body: bool,
        language: &str,
    ) -> Option<Result<String, AppError>> {
        let model = fm_rs::SystemLanguageModel::new().ok()?;
        if model.ensure_available().is_err() {
            return None;
        }
        let input = PromptInput {
            diff,
            recent_commits: &[],
            language,
            prefix_type,
            with_body,
            agent_context: None,
        };
        Some(
            AiService::call_apple_intelligence_native(&AppleRequest {
                prompt: &input.tagged(None),
                input,
                retry_for: None,
                timeout: Duration::from_secs(60),
            })
            .map(|outcome| outcome.cleaned.message),
        )
    }

    /// Apple Intelligence テスト結果を検証して出力するヘルパー。
    /// Conventional Commits 形式でなくても WARN を出すだけでテストは落とさない。
    /// (オンデバイス ~3B モデルの精度限界を許容する)
    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    fn assert_apple_intelligence_result(
        label: &str,
        result: Option<Result<String, AppError>>,
        check_body_format: bool,
    ) {
        match result {
            None => {
                println!("[SKIP] {} - Apple Intelligence not available", label);
            }
            Some(Ok(msg)) => {
                assert!(!msg.is_empty(), "[{}] Message should not be empty", label);
                if check_body_format {
                    println!("[{}] Generated:\n{}", label, msg);
                    let lines: Vec<&str> = msg.lines().collect();
                    if lines.len() > 1 && !lines[1].trim().is_empty() {
                        println!(
                            "[WARN] [{}] Second line should be empty separator, got: {:?}",
                            label, lines[1]
                        );
                    }
                } else {
                    println!("[{}] Generated: {}", label, msg);
                }
                if is_conventional_commit(&msg) {
                    println!("[OK]   [{}] Conventional Commits format detected", label);
                } else {
                    println!(
                        "[WARN] [{}] Not Conventional Commits format (on-device ~3B model limitation)",
                        label
                    );
                }
            }
            Some(Err(e)) => {
                println!("[FAIL] [{}] Generation failed (acceptable): {}", label, e);
            }
        }
    }

    // ----------------------------------------
    // feat パターン (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "feat-1-new-function",
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -0,0 +1,5 @@\n+pub fn new_feature() {\n+    println!(\"new feature\");\n+}\n"
    )]
    #[case(
        "feat-2-new-struct-and-impl",
        "--- a/src/models/user.rs\n+++ b/src/models/user.rs\n@@ -0,0 +1,18 @@\n+pub struct User {\n+    pub id: u64,\n+    pub name: String,\n+    pub email: String,\n+}\n+\n+impl User {\n+    pub fn new(name: &str, email: &str) -> Self {\n+        Self {\n+            id: 0,\n+            name: name.to_string(),\n+            email: email.to_string(),\n+        }\n+    }\n+\n+    pub fn display_name(&self) -> &str {\n+        &self.name\n+    }\n+}\n"
    )]
    #[case(
        "feat-3-new-cli-flag",
        "--- a/src/cli.rs\n+++ b/src/cli.rs\n@@ -25,6 +25,10 @@\n     #[arg(short, long)]\n     pub verbose: bool,\n \n+    /// Export output as JSON format\n+    #[arg(long)]\n+    pub json: bool,\n+\n     #[arg(short, long)]\n     pub output: Option<String>,\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_feat(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence(diff, Some("conventional"), false),
            false,
        );
    }

    // ----------------------------------------
    // fix パターン (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "fix-1-comparison-operator",
        "--- a/src/app.rs\n+++ b/src/app.rs\n@@ -10,3 +10,3 @@\n-    if count = 0 {\n+    if count == 0 {\n"
    )]
    #[case(
        "fix-2-null-pointer",
        "--- a/src/service.rs\n+++ b/src/service.rs\n@@ -42,4 +42,7 @@\n     pub fn get_user(&self, id: u64) -> Option<&User> {\n-        self.users.get(&id).unwrap()\n+        self.users.get(&id)\n     }\n"
    )]
    #[case(
        "fix-3-off-by-one",
        "--- a/src/pagination.rs\n+++ b/src/pagination.rs\n@@ -15,3 +15,3 @@\n     pub fn total_pages(&self, total_items: usize) -> usize {\n-        total_items / self.page_size\n+        (total_items + self.page_size - 1) / self.page_size\n     }\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_fix(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence(diff, Some("conventional"), false),
            false,
        );
    }

    // ----------------------------------------
    // docs パターン (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "docs-1-readme-install",
        "--- a/README.md\n+++ b/README.md\n@@ -1,2 +1,6 @@\n # Project\n+\n+## Installation\n+\n+```bash\n+cargo install my-tool\n+```\n"
    )]
    #[case(
        "docs-2-rustdoc-comment",
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -5,2 +5,8 @@\n+/// Calculates the factorial of a number.\n+///\n+/// # Examples\n+///\n+/// ```\n+/// assert_eq!(factorial(5), 120);\n+/// ```\n pub fn factorial(n: u64) -> u64 {\n"
    )]
    #[case(
        "docs-3-changelog",
        "--- a/CHANGELOG.md\n+++ b/CHANGELOG.md\n@@ -1,3 +1,9 @@\n # Changelog\n \n+## [1.2.0] - 2025-01-15\n+\n+### Added\n+- New export command for JSON output\n+- Support for custom configuration files\n+\n ## [1.1.0] - 2024-12-01\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_docs(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence(diff, Some("conventional"), false),
            false,
        );
    }

    // ----------------------------------------
    // style パターン (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "style-1-formatting",
        "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -5,4 +5,4 @@\n-fn main(){\n-let x=1;\n-let y=2;\n+fn main() {\n+    let x = 1;\n+    let y = 2;\n"
    )]
    #[case(
        "style-2-trailing-whitespace",
        "--- a/src/utils.rs\n+++ b/src/utils.rs\n@@ -1,6 +1,6 @@\n-pub fn trim(s: &str) -> &str {  \n-    s.trim()  \n-}  \n+pub fn trim(s: &str) -> &str {\n+    s.trim()\n+}\n"
    )]
    #[case(
        "style-3-import-sorting",
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,5 +1,5 @@\n-use std::io;\n-use std::collections::HashMap;\n-use std::fs;\n+use std::collections::HashMap;\n+use std::fs;\n+use std::io;\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_style(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence(diff, Some("conventional"), false),
            false,
        );
    }

    // ----------------------------------------
    // refactor パターン (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "refactor-1-extract-params",
        "--- a/src/handler.rs\n+++ b/src/handler.rs\n@@ -1,8 +1,6 @@\n-fn process(a: i32, b: i32, c: i32) -> i32 {\n-    let tmp = a + b;\n-    tmp * c\n-}\n+fn process(params: &Params) -> i32 {\n+    (params.a + params.b) * params.c\n+}\n"
    )]
    #[case(
        "refactor-2-extract-method",
        "--- a/src/app.rs\n+++ b/src/app.rs\n@@ -20,12 +20,8 @@\n     pub fn run(&self) {\n-        let config = Config::load();\n-        let validated = config.validate();\n-        if !validated {\n-            eprintln!(\"Invalid config\");\n-            return;\n-        }\n-        self.execute(config);\n+        match self.load_and_validate_config() {\n+            Ok(config) => self.execute(config),\n+            Err(e) => eprintln!(\"Config error: {}\", e),\n+        }\n     }\n"
    )]
    #[case(
        "refactor-3-enum-replace-strings",
        "--- a/src/status.rs\n+++ b/src/status.rs\n@@ -1,10 +1,16 @@\n-pub fn get_status(code: &str) -> &str {\n-    match code {\n-        \"ok\" => \"Success\",\n-        \"err\" => \"Error\",\n-        \"pending\" => \"Pending\",\n-        _ => \"Unknown\",\n-    }\n+pub enum Status {\n+    Ok,\n+    Error,\n+    Pending,\n+}\n+\n+impl Status {\n+    pub fn label(&self) -> &str {\n+        match self {\n+            Status::Ok => \"Success\",\n+            Status::Error => \"Error\",\n+            Status::Pending => \"Pending\",\n+        }\n+    }\n }\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_refactor(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence(diff, Some("conventional"), false),
            false,
        );
    }

    // ----------------------------------------
    // perf パターン (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "perf-1-parallel-iter",
        "--- a/src/search.rs\n+++ b/src/search.rs\n@@ -3,4 +3,5 @@\n-fn search(items: &[Item], query: &str) -> Vec<&Item> {\n-    items.iter().filter(|i| i.name.contains(query)).collect()\n+fn search(items: &[Item], query: &str) -> Vec<&Item> {\n+    let query_lower = query.to_lowercase();\n+    items.par_iter().filter(|i| i.name_lower.contains(&query_lower)).collect()\n"
    )]
    #[case(
        "perf-2-add-caching",
        "--- a/src/db.rs\n+++ b/src/db.rs\n@@ -8,6 +8,12 @@\n pub struct UserRepo {\n     db: Database,\n+    cache: HashMap<u64, User>,\n }\n \n impl UserRepo {\n-    pub fn find(&self, id: u64) -> Option<User> {\n-        self.db.query(\"SELECT * FROM users WHERE id = ?\", &[id])\n+    pub fn find(&mut self, id: u64) -> Option<&User> {\n+        if self.cache.contains_key(&id) {\n+            return self.cache.get(&id);\n+        }\n+        if let Some(user) = self.db.query(\"SELECT * FROM users WHERE id = ?\", &[id]) {\n+            self.cache.insert(id, user);\n+            return self.cache.get(&id);\n+        }\n+        None\n     }\n"
    )]
    #[case(
        "perf-3-reduce-allocations",
        "--- a/src/formatter.rs\n+++ b/src/formatter.rs\n@@ -3,8 +3,8 @@\n pub fn format_items(items: &[Item]) -> String {\n-    let mut parts = Vec::new();\n-    for item in items {\n-        parts.push(format!(\"{}: {}\", item.name, item.value));\n-    }\n-    parts.join(\", \")\n+    let mut buf = String::with_capacity(items.len() * 32);\n+    for (i, item) in items.iter().enumerate() {\n+        if i > 0 { buf.push_str(\", \"); }\n+        buf.push_str(&item.name);\n+        buf.push_str(\": \");\n+        buf.push_str(&item.value.to_string());\n+    }\n+    buf\n }\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_perf(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence(diff, Some("conventional"), false),
            false,
        );
    }

    // ----------------------------------------
    // test パターン (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "test-1-unit-test",
        "--- a/tests/unit_test.rs\n+++ b/tests/unit_test.rs\n@@ -0,0 +1,8 @@\n+#[test]\n+fn test_user_creation() {\n+    let user = User::new(\"test\");\n+    assert_eq!(user.name(), \"test\");\n+}\n"
    )]
    #[case(
        "test-2-add-edge-case",
        "--- a/src/parser.rs\n+++ b/src/parser.rs\n@@ -50,0 +51,18 @@\n+#[cfg(test)]\n+mod tests {\n+    use super::*;\n+\n+    #[test]\n+    fn test_parse_empty_input() {\n+        assert!(parse(\"\").is_err());\n+    }\n+\n+    #[test]\n+    fn test_parse_whitespace_only() {\n+        assert!(parse(\"   \").is_err());\n+    }\n+\n+    #[test]\n+    fn test_parse_unicode() {\n+        assert!(parse(\"こんにちは\").is_ok());\n+    }\n+}\n"
    )]
    #[case(
        "test-3-integration-test",
        "--- a/tests/integration/api_test.rs\n+++ b/tests/integration/api_test.rs\n@@ -0,0 +1,22 @@\n+use assert_cmd::Command;\n+use predicates::prelude::*;\n+\n+#[test]\n+fn test_cli_version_flag() {\n+    Command::cargo_bin(\"my-app\")\n+        .unwrap()\n+        .arg(\"--version\")\n+        .assert()\n+        .success()\n+        .stdout(predicate::str::contains(env!(\"CARGO_PKG_VERSION\")));\n+}\n+\n+#[test]\n+fn test_cli_help_flag() {\n+    Command::cargo_bin(\"my-app\")\n+        .unwrap()\n+        .arg(\"--help\")\n+        .assert()\n+        .success()\n+        .stdout(predicate::str::contains(\"Usage\"));\n+}\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_test(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence(diff, Some("conventional"), false),
            false,
        );
    }

    // ----------------------------------------
    // build パターン (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "build-1-add-dependency",
        "--- a/Cargo.toml\n+++ b/Cargo.toml\n@@ -10,2 +10,3 @@\n serde = \"1.0\"\n+tokio = { version = \"1.0\", features = [\"full\"] }\n"
    )]
    #[case(
        "build-2-update-version",
        "--- a/Cargo.toml\n+++ b/Cargo.toml\n@@ -1,5 +1,5 @@\n [package]\n name = \"my-app\"\n-version = \"1.2.0\"\n+version = \"1.3.0\"\n edition = \"2021\"\n"
    )]
    #[case(
        "build-3-makefile-target",
        "--- a/Makefile\n+++ b/Makefile\n@@ -15,0 +16,6 @@\n+.PHONY: docker\n+docker:\n+\tdocker build -t my-app:latest .\n+\tdocker tag my-app:latest registry.example.com/my-app:latest\n+\tdocker push registry.example.com/my-app:latest\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_build(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence(diff, Some("conventional"), false),
            false,
        );
    }

    // ----------------------------------------
    // ci パターン (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "ci-1-add-cache",
        "--- a/.github/workflows/ci.yml\n+++ b/.github/workflows/ci.yml\n@@ -15,2 +15,6 @@\n     - uses: actions/checkout@v4\n+    - uses: actions/cache@v4\n+      with:\n+        path: |\n+          ~/.cargo/registry\n+          target\n+        key: ${{ runner.os }}-cargo-${{ hashFiles('**/Cargo.lock') }}\n"
    )]
    #[case(
        "ci-2-add-lint-job",
        "--- a/.github/workflows/ci.yml\n+++ b/.github/workflows/ci.yml\n@@ -20,0 +21,12 @@\n+  lint:\n+    runs-on: ubuntu-latest\n+    steps:\n+      - uses: actions/checkout@v4\n+      - uses: dtolnay/rust-toolchain@stable\n+        with:\n+          components: clippy, rustfmt\n+      - run: cargo fmt --all -- --check\n+      - run: cargo clippy -- -D warnings\n"
    )]
    #[case(
        "ci-3-add-release-workflow",
        "--- /dev/null\n+++ b/.github/workflows/release.yml\n@@ -0,0 +1,20 @@\n+name: Release\n+on:\n+  push:\n+    tags:\n+      - 'v*'\n+jobs:\n+  release:\n+    runs-on: ubuntu-latest\n+    steps:\n+      - uses: actions/checkout@v4\n+      - uses: dtolnay/rust-toolchain@stable\n+      - run: cargo build --release\n+      - uses: softprops/action-gh-release@v2\n+        with:\n+          files: target/release/my-app\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_ci(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence(diff, Some("conventional"), false),
            false,
        );
    }

    // ----------------------------------------
    // chore パターン (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "chore-1-gitignore",
        "--- a/.gitignore\n+++ b/.gitignore\n@@ -1,2 +1,5 @@\n /target\n+*.log\n+.env\n+.DS_Store\n+*.swp\n"
    )]
    #[case(
        "chore-2-editorconfig",
        "--- /dev/null\n+++ b/.editorconfig\n@@ -0,0 +1,10 @@\n+root = true\n+\n+[*]\n+indent_style = space\n+indent_size = 4\n+end_of_line = lf\n+charset = utf-8\n+trim_trailing_whitespace = true\n+insert_final_newline = true\n"
    )]
    #[case(
        "chore-3-license-update",
        "--- a/LICENSE\n+++ b/LICENSE\n@@ -1,3 +1,3 @@\n MIT License\n \n-Copyright (c) 2024 Example\n+Copyright (c) 2024-2025 Example\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_chore(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence(diff, Some("conventional"), false),
            false,
        );
    }

    // ----------------------------------------
    // revert パターン (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "revert-1-remove-feature",
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -10,8 +10,0 @@\n-pub fn experimental_feature() {\n-    println!(\"This feature caused issues\");\n-}\n-\n-pub fn experimental_helper() {\n-    println!(\"Helper for experimental feature\");\n-}\n"
    )]
    #[case(
        "revert-2-restore-old-logic",
        "--- a/src/auth.rs\n+++ b/src/auth.rs\n@@ -5,6 +5,4 @@\n pub fn verify_token(token: &str) -> bool {\n-    // New JWT verification (broken)\n-    jwt::decode(token)\n-        .map(|claims| claims.exp > now())\n-        .unwrap_or(false)\n+    // Revert to simple token check until JWT is fixed\n+    token.len() == 64 && token.chars().all(|c| c.is_ascii_hexdigit())\n }\n"
    )]
    #[case(
        "revert-3-rollback-dependency",
        "--- a/Cargo.toml\n+++ b/Cargo.toml\n@@ -12,3 +12,3 @@\n [dependencies]\n-serde = \"2.0.0-beta\"\n+serde = \"1.0.228\"\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_revert(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence(diff, Some("conventional"), false),
            false,
        );
    }

    // ----------------------------------------
    // body 付きメッセージ生成テスト (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "body-1-new-struct",
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -0,0 +1,15 @@\n+pub struct Config {\n+    pub timeout: u64,\n+    pub retries: u32,\n+}\n+\n+impl Config {\n+    pub fn new() -> Self {\n+        Self { timeout: 30, retries: 3 }\n+    }\n+\n+    pub fn with_timeout(mut self, timeout: u64) -> Self {\n+        self.timeout = timeout;\n+        self\n+    }\n+}\n"
    )]
    #[case(
        "body-2-multiple-fixes",
        "--- a/src/validator.rs\n+++ b/src/validator.rs\n@@ -10,6 +10,8 @@\n pub fn validate_email(email: &str) -> bool {\n-    email.contains(\"@\")\n+    let parts: Vec<&str> = email.split('@').collect();\n+    parts.len() == 2 && !parts[0].is_empty() && parts[1].contains('.')\n }\n \n pub fn validate_age(age: i32) -> bool {\n-    age > 0\n+    age > 0 && age < 150\n }\n"
    )]
    #[case(
        "body-3-large-feature",
        "--- a/src/export.rs\n+++ b/src/export.rs\n@@ -0,0 +1,30 @@\n+use std::fs::File;\n+use std::io::Write;\n+use serde_json;\n+\n+pub enum ExportFormat {\n+    Json,\n+    Csv,\n+    Yaml,\n+}\n+\n+pub fn export(data: &[Record], format: ExportFormat, path: &str) -> Result<(), Box<dyn std::error::Error>> {\n+    let content = match format {\n+        ExportFormat::Json => serde_json::to_string_pretty(data)?,\n+        ExportFormat::Csv => records_to_csv(data),\n+        ExportFormat::Yaml => serde_yaml::to_string(data)?,\n+    };\n+    let mut file = File::create(path)?;\n+    file.write_all(content.as_bytes())?;\n+    Ok(())\n+}\n+\n+fn records_to_csv(data: &[Record]) -> String {\n+    let mut buf = String::from(\"id,name,value\\n\");\n+    for r in data {\n+        buf.push_str(&format!(\"{},{},{}\\n\", r.id, r.name, r.value));\n+    }\n+    buf\n+}\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_with_body(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence(diff, Some("conventional"), true),
            true,
        );
    }

    // ----------------------------------------
    // 日本語出力テスト (3 cases)
    // ----------------------------------------

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    fn try_apple_intelligence_ja(
        diff: &str,
        prefix_type: Option<&str>,
    ) -> Option<Result<String, AppError>> {
        try_apple_with_language(diff, prefix_type, false, "Japanese")
    }

    #[cfg(all(target_os = "macos", feature = "apple-ai"))]
    #[rstest]
    #[case(
        "ja-1-new-function",
        "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -5,0 +6,4 @@\n+fn greet(name: &str) -> String {\n+    format!(\"Hello, {}!\", name)\n+}\n"
    )]
    #[case(
        "ja-2-bugfix",
        "--- a/src/calc.rs\n+++ b/src/calc.rs\n@@ -8,3 +8,3 @@\n pub fn divide(a: f64, b: f64) -> Result<f64, String> {\n-    Ok(a / b)\n+    if b == 0.0 { Err(\"division by zero\".to_string()) } else { Ok(a / b) }\n }\n"
    )]
    #[case(
        "ja-3-add-error-handling",
        "--- a/src/io.rs\n+++ b/src/io.rs\n@@ -3,4 +3,8 @@\n pub fn read_config(path: &str) -> Config {\n-    let content = std::fs::read_to_string(path).unwrap();\n-    toml::from_str(&content).unwrap()\n+    let content = std::fs::read_to_string(path)\n+        .unwrap_or_else(|e| {\n+            eprintln!(\"Failed to read {}: {}\", path, e);\n+            std::process::exit(1);\n+        });\n+    toml::from_str(&content).unwrap_or_else(|e| {\n+        eprintln!(\"Failed to parse {}: {}\", path, e);\n+        std::process::exit(1);\n+    })\n }\n"
    )]
    #[test]
    #[ignore]
    fn test_apple_intelligence_japanese_output(#[case] label: &str, #[case] diff: &str) {
        assert_apple_intelligence_result(
            label,
            try_apple_intelligence_ja(diff, Some("conventional")),
            false,
        );
    }

    // ============================================================
    // extract_error: Codex reconnecting エッジケース
    // ============================================================

    #[test]
    fn test_extract_error_codex_reconnecting_only() {
        let stderr = "Reconnecting to server...\nReconnecting to server...\n";
        let error = AiService::extract_error(stderr, &AiProvider::Codex);
        // "reconnecting" 行はスキップされ、デフォルトメッセージが返る
        assert_eq!(error, "Codex API request failed");
    }

    // ============================================================
    // clean_message: 追加エッジケース
    // ============================================================

    #[test]
    fn test_clean_message_code_block_with_only_whitespace_content() {
        let message = "```\n   \n```";
        let result = AiService::clean_message(message);
        // コードブロック内が空白のみの場合、空文字列になる
        assert!(result.is_empty());
    }

    #[test]
    fn test_clean_message_double_quoted_with_spaces() {
        let message = "  \"feat: add feature\"  ";
        assert_eq!(AiService::clean_message(message), "feat: add feature");
    }

    // ============================================================
    // clean_message: 言語タグ付きコードブロックの複数行
    // ============================================================

    #[test]
    fn test_clean_message_code_block_with_language_multiline() {
        let message = "```commit\nfeat: add auth\n\n- OAuth2 support\n- JWT tokens\n```";
        assert_eq!(
            AiService::clean_message(message),
            "feat: add auth\n\n- OAuth2 support\n- JWT tokens"
        );
    }

    #[test]
    fn test_clean_message_code_block_opening_only_no_content() {
        // 開始フェンスのみ、内容なし。フェンスの行を件名に残さず空にする
        let message = "```";
        assert_eq!(AiService::clean_message(message), "");
    }

    // ============================================================
    // process_provider_output: ExitStatus を生成して検証
    // ============================================================

    /// テスト用にコマンド実行で ExitStatus を取得するヘルパー
    fn exit_status(success: bool) -> ExitStatus {
        if success {
            Command::new("true").status().unwrap()
        } else {
            Command::new("false").status().unwrap()
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_run_process_with_timeout_captures_stdout_and_stderr() {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("printf 'stdout-line\\n'; printf 'stderr-line\\n' >&2")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut service = AiService::new();
        service.timeout_seconds = 5;

        let (status, stdout, stderr) = service
            .run_process_with_timeout(&mut child, &AiProvider::Codex, false, "", None)
            .unwrap();

        assert!(status.success());
        assert_eq!(stdout, "stdout-line\n");
        assert_eq!(stderr, "stderr-line\n");
    }

    #[cfg(unix)]
    #[test]
    fn test_run_process_with_timeout_kills_timed_out_process() {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exec sleep 2")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut service = AiService::new();
        service.timeout_seconds = 0;

        let result =
            service.run_process_with_timeout(&mut child, &AiProvider::Codex, false, "", None);

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("timed out"));
        // タイムアウト経路でも wait 済みで、子プロセスが残らないことを確認する。
        assert!(child.try_wait().unwrap().is_some());
    }

    /// 大きいプロンプトを stdin に書き込みつつ、子プロセスが stdin を読み切る前に
    /// 大量の stdout を出力するケースでもデッドロックしないことを検証する。
    /// stdin 書き込みと stdout 読み取りが並行していない実装(旧実装)では、双方の
    /// パイプバッファが満杯になって相互にブロックし、タイムアウトしてしまう。
    #[cfg(unix)]
    #[test]
    fn test_run_process_with_timeout_large_stdin_no_deadlock() {
        // 子プロセス: 先に約 1MiB を stdout へ出力してから stdin を読み捨てる。
        // 先に大量出力することで「子が stdin 消費前に stdout でブロックする」状況を作る。
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("yes ABCDEFGHIJ | head -n 100000; cat >/dev/null")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut service = AiService::new();
        service.timeout_seconds = 30;

        // パイプバッファ(macOS/Linux で概ね 16〜64KiB)を確実に超えるプロンプト
        let large_prompt = "x".repeat(1_000_000);

        let (status, stdout, _stderr) = service
            .run_process_with_timeout(&mut child, &AiProvider::Codex, true, &large_prompt, None)
            .unwrap();

        // デッドロックせず子は正常終了し、stdout も全量読み取れている
        assert!(status.success());
        assert_eq!(stdout.len(), 100_000 * 11); // "ABCDEFGHIJ\n" = 11 バイト/行
    }

    /// uses_stdin=true で子プロセスが stdin を読まないまま動き続ける場合でも、
    /// (stdin 書き込みスレッドがブロックしても)メインループのタイムアウトで kill され、
    /// デッドロックせずタイムアウトエラーになることを検証する。
    #[cfg(unix)]
    #[test]
    fn test_run_process_with_timeout_blocked_stdin_still_times_out() {
        // 子: stdin を読まず、出力もせず、長時間 sleep する
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exec sleep 30")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut service = AiService::new();
        service.timeout_seconds = 1;

        // パイプバッファを超える大きさ。子が読まないため write_all はブロックするが、
        // メインの try_wait ループがタイムアウトを検出して kill するためデッドロックしない。
        let large_prompt = "x".repeat(1_000_000);

        let result = service.run_process_with_timeout(
            &mut child,
            &AiProvider::Codex,
            true,
            &large_prompt,
            None,
        );

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("timed out"));
        // タイムアウト経路でも wait 済みで、子プロセスが残らないことを確認する。
        assert!(child.try_wait().unwrap().is_some());
    }

    /// uses_stdin=true で子プロセスが stdin を読まずに正常終了(exit 0)した場合、
    /// プロンプトの書き込みが BrokenPipe で失敗するため、不完全なプロンプトでの結果を
    /// 成功扱いせず provider エラーになることを検証する。
    #[cfg(unix)]
    #[test]
    fn test_run_process_with_timeout_stdin_write_failure_errors_on_success_exit() {
        // 子: stdin を一切読まず即座に exit 0
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exit 0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut service = AiService::new();
        service.timeout_seconds = 5;

        // パイプバッファを超える大きさ。子が読まずに終了するため write_all は BrokenPipe になる。
        let large_prompt = "x".repeat(1_000_000);

        let result = service.run_process_with_timeout(
            &mut child,
            &AiProvider::Codex,
            true,
            &large_prompt,
            None,
        );

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Failed to write prompt"),
            "stdin 書き込み失敗かつ exit 0 のときは provider エラーになるべき"
        );
    }

    /// タイムアウトで Err を返す経路でも、そこまでに読めた出力を `CapturedOutput` に残す。
    ///
    /// `CapturedOutput` が戻り値ではなく出力引数である理由そのもの。生成ログで最も
    /// 見たいのは「応答が返らなかった試行が何を出していたか」なので、`?` で伝播する
    /// 前に埋めておかないとそのデータが丸ごと失われる。
    #[cfg(unix)]
    #[test]
    fn test_run_process_with_timeout_fills_captured_output_on_timeout() {
        // 子: 先に 1 行出力してから、タイムアウトより長く生き続ける
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("printf 'partial answer\\n'; printf 'warming up\\n' >&2; exec sleep 30")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut service = AiService::new();
        service.timeout_seconds = 1;

        let mut captured = CapturedOutput::default();
        let result = service.run_process_with_timeout(
            &mut child,
            &AiProvider::Codex,
            false,
            "",
            Some(&mut captured),
        );

        assert!(result.is_err(), "タイムアウトで Err になるはず");
        assert!(result.unwrap_err().to_string().contains("timed out"));
        assert_eq!(
            captured.stdout, "partial answer\n",
            "タイムアウト経路で stdout が記録されていない"
        );
        assert_eq!(
            captured.stderr, "warming up\n",
            "タイムアウト経路で stderr が記録されていない"
        );
    }

    /// 子が正常終了しても、そのバックグラウンド処理がパイプを保持すれば期限切れになる。
    #[cfg(unix)]
    #[test]
    fn test_run_process_with_timeout_when_another_process_holds_output_open() {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("printf 'partial answer\\n'; printf 'warming up\\n' >&2; sleep 8 & exit 0")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut service = AiService::new();
        service.timeout_seconds = 1;
        let mut captured = CapturedOutput::default();
        let start = std::time::Instant::now();

        let error = service
            .run_process_with_timeout(
                &mut child,
                &AiProvider::Codex,
                false,
                "",
                Some(&mut captured),
            )
            .unwrap_err();

        assert!(error.to_string().contains("timed out"));
        assert!(start.elapsed() < std::time::Duration::from_secs(6));
        assert_eq!(captured.stdout, "partial answer\n");
        assert_eq!(captured.stderr, "warming up\n");
        assert!(child.try_wait().unwrap().unwrap().success());
    }

    /// stdin 書き込み失敗で Err を返す経路でも、読めた出力を `CapturedOutput` に残す。
    #[cfg(unix)]
    #[test]
    fn test_run_process_with_timeout_fills_captured_output_on_stdin_failure() {
        // 子: stdin を読まず、1 行出力して exit 0 → write_all は BrokenPipe になる
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("printf 'partial answer\\n'; exit 0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut service = AiService::new();
        service.timeout_seconds = 5;

        let large_prompt = "x".repeat(1_000_000);
        let mut captured = CapturedOutput::default();
        let result = service.run_process_with_timeout(
            &mut child,
            &AiProvider::Codex,
            true,
            &large_prompt,
            Some(&mut captured),
        );

        assert!(result.is_err());
        assert_eq!(
            captured.stdout, "partial answer\n",
            "stdin 書き込み失敗の経路で stdout が記録されていない"
        );
    }

    /// `files_changed` はマージコミットの combined diff (`diff --cc` / `diff --combined`)
    /// も数える。`diff --git` だけを数えると、マージコミットで必ず 0 になり
    /// `diff_bytes` が正であることと矛盾した生成ログが残る。
    #[test]
    fn test_count_diff_blocks_counts_combined_diff_headers() {
        let combined = "diff --cc secrets/key.txt\n\
             index 1111111,2222222..3333333\n\
             --- a/secrets/key.txt\n\
             +++ b/secrets/key.txt\n\
             @@@ -1,1 -1,1 +1,1 @@@\n\
             +RESOLVED\n\
             diff --combined public.txt\n\
             @@@ -1,1 -1,1 +1,1 @@@\n\
             +RESOLVED\n";
        assert_eq!(AiService::count_diff_blocks(combined), 2);

        let normal = "diff --git a/a.txt b/a.txt\n\
             @@ -1 +1 @@\n\
             -a\n\
             +b\n\
             diff --git a/b.txt b/b.txt\n\
             @@ -1 +1 @@\n\
             -a\n\
             +b\n";
        assert_eq!(AiService::count_diff_blocks(normal), 2);
    }

    /// diff 本文に現れる `diff --git` 行(パッチファイル自体の変更など)は数えない。
    /// 部分文字列一致だと二重計上になる。
    #[test]
    fn test_count_diff_blocks_ignores_diff_headers_inside_diff_body() {
        let diff = "diff --git a/sample.patch b/sample.patch\n\
             @@ -1,2 +1,2 @@\n\
             -diff --git a/old.txt b/old.txt\n\
             +diff --git a/new.txt b/new.txt\n";
        assert_eq!(
            AiService::count_diff_blocks(diff),
            1,
            "diff 本文中の diff --git 行まで変更ファイルとして数えている"
        );
    }

    #[test]
    fn test_count_diff_blocks_includes_summaries() {
        let diff = "diff --git a/example.txt b/example.txt\n\
                    +[Lockfile] modified: fake.lock\n\
                    +[Binary] added: fake.png\n\
                    [Lockfile] modified: Cargo.lock\n\
                    [Binary] added: logo.png";
        assert_eq!(AiService::count_diff_blocks(diff), 3);
        assert_eq!(AiService::count_diff_blocks("[Lockfile] added: go.sum"), 1);
    }

    /// 空の diff は 0 件。
    #[test]
    fn test_count_diff_blocks_on_empty_diff() {
        assert_eq!(AiService::count_diff_blocks(""), 0);
    }

    #[test]
    fn test_count_diff_blocks_prefers_complete_overview_to_partial_bodies() {
        let diff = "[Complete change overview]\n[File] first.txt | +20 -10\n\
                    [File] last.txt | +1 -0\n\ndiff --git a/first.txt b/first.txt\n\
                    @@ -1 +1 @@\n-old\n+new\n+[File] fake.txt | +1 -0";
        assert_eq!(AiService::count_diff_blocks(diff), 2);
        assert_eq!(
            AiService::diff_file_entries(diff).collect::<Vec<_>>().len(),
            2
        );
    }

    /// `-p` によるプロバイダー明示指定は ai-usage ゲートの判定を引き継がない。
    ///
    /// ゲートは「設定に書かれたチェーンの各ステップ」に対する判定であり、
    /// 明示指定はそのチェーンを丸ごと差し替えるため、指定されたステップは未評価。
    /// フラグが残ると `verify_installation` が「全 provider が閾値超過」で弾き、
    /// `-p` で回避する手段が無くなる。
    #[test]
    fn test_set_provider_override_clears_ai_usage_gate_blocked() {
        let mut service = AiService::new();
        service.ai_usage_gate_blocked = true;

        service.set_provider_override(AiProvider::Claude);

        assert!(
            !service.ai_usage_gate_blocked,
            "明示指定後も ai-usage ゲートの判定が残っている"
        );
        let err = service.verify_installation().err();
        assert!(
            !matches!(err, Some(AppError::AiUsageError(_))),
            "-p 指定なのに ai-usage の閾値超過エラーで弾かれている: {err:?}"
        );
    }

    #[test]
    fn test_process_provider_output_success_with_message() {
        let status = exit_status(true);
        let result =
            AiService::process_provider_output(&AiProvider::Antigravity, status, "feat: add X", "");
        assert_eq!(result.unwrap(), "feat: add X");
    }

    #[test]
    fn test_process_provider_output_success_empty_stdout() {
        let status = exit_status(true);
        let result = AiService::process_provider_output(&AiProvider::Antigravity, status, "", "");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("empty response"));
    }

    #[test]
    fn test_process_provider_output_success_empty_stdout_with_stderr() {
        let status = exit_status(true);
        let result =
            AiService::process_provider_output(&AiProvider::Antigravity, status, "", "some hint");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("stderr"));
    }

    #[test]
    fn test_process_provider_output_failure() {
        let status = exit_status(false);
        let result = AiService::process_provider_output(
            &AiProvider::Antigravity,
            status,
            "",
            "something went wrong",
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_process_provider_output_stderr_error_for_gemini() {
        // Gemini は stderr に "error:" があればエラー扱い
        let status = exit_status(true);
        let result = AiService::process_provider_output(
            &AiProvider::Antigravity,
            status,
            "feat: ok",
            "error: rate limit",
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_process_provider_output_stderr_error_ignored_for_codex() {
        // Codex は stderr に "error:" があっても無視
        let status = exit_status(true);
        let result = AiService::process_provider_output(
            &AiProvider::Codex,
            status,
            "feat: add feature",
            "error: this is just a log",
        );
        assert_eq!(result.unwrap(), "feat: add feature");
    }

    #[test]
    fn test_process_provider_output_stderr_error_ignored_for_claude() {
        // Claude は stderr に "error:" があっても無視
        let status = exit_status(true);
        let result = AiService::process_provider_output(
            &AiProvider::Claude,
            status,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"fix: resolve bug"}"#,
            "error: debug log",
        );
        assert_eq!(result.unwrap(), "fix: resolve bug");
    }

    #[test]
    fn test_process_provider_output_stderr_file_not_found() {
        // Gemini で stderr に "file not found" があればエラー
        let status = exit_status(true);
        let result = AiService::process_provider_output(
            &AiProvider::Antigravity,
            status,
            "feat: ok",
            "File not found: /path/to/bin",
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_process_provider_output_claude_error_in_stdout() {
        // Claude Code はエラーメッセージを stdout に出力するため、
        // exit code 非0 + stderr 空 + stdout にエラーがある場合は stdout からエラーを取得
        let status = exit_status(false);
        let result = AiService::process_provider_output(
            &AiProvider::Claude,
            status,
            "There's an issue with the selected model (haiku). It may not exist or you may not have access to it.",
            "",
        );
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("issue with the selected model"),
            "Claude の stdout エラーが取得されるべき: {err}"
        );
    }

    #[test]
    fn test_process_provider_output_claude_error_prefers_stderr() {
        // stderr にもエラーがある場合は stderr を優先
        let status = exit_status(false);
        let result = AiService::process_provider_output(
            &AiProvider::Claude,
            status,
            "stdout error message",
            "stderr error message",
        );
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("stderr error message"),
            "stderr が空でない場合は stderr を優先: {err}"
        );
    }

    #[test]
    fn test_process_provider_output_claude_error_empty_both() {
        // stdout も stderr も空の場合はフォールバック
        let status = exit_status(false);
        let result = AiService::process_provider_output(&AiProvider::Claude, status, "", "");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("API request failed"),
            "両方空の場合はフォールバック: {err}"
        );
    }

    #[test]
    fn test_process_provider_output_cleans_message() {
        // 出力メッセージがクリーンアップされることを確認
        let status = exit_status(true);
        let result = AiService::process_provider_output(
            &AiProvider::Antigravity,
            status,
            "```\nfeat: clean this\n```",
            "",
        );
        assert_eq!(result.unwrap(), "feat: clean this");
    }

    // ============================================================
    // process_provider_output 追加テスト
    // ============================================================

    #[test]
    fn test_process_provider_output_exit0_empty_stdout_empty_stderr() {
        // exit code 0 + 空stdout + 空stderr → 空レスポンスエラー
        let status = exit_status(true);
        let result = AiService::process_provider_output(&AiProvider::Claude, status, "", "");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("empty response"),
            "空stdout+空stderrでは 'empty response' エラーになるべき: {}",
            err
        );
        // stderrヒントが含まれないことも確認
        assert!(
            !err.contains("stderr"),
            "stderrが空の場合はstderrヒントが含まれないべき: {}",
            err
        );
    }

    #[test]
    fn test_process_provider_output_exit0_empty_stdout_with_stderr_hint() {
        // exit code 0 + 空stdout + stderr あり → stderrヒント付きエラー
        let status = exit_status(true);
        let result = AiService::process_provider_output(
            &AiProvider::Codex,
            status,
            "",
            "warning: model is overloaded",
        );
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("empty response"),
            "空stdoutでは 'empty response' エラーになるべき: {}",
            err
        );
        assert!(
            err.contains("stderr"),
            "stderrがある場合はヒントが含まれるべき: {}",
            err
        );
        assert!(
            err.contains("model is overloaded"),
            "stderrの内容がヒントに含まれるべき: {}",
            err
        );
    }

    #[test]
    fn test_process_provider_output_empty_response_does_not_leak_prompt_echo() {
        // Codex は "Reading prompt from stdin..." に続けてプロンプト全文
        // (= staged diff)を stderr へエコーする。空応答エラーに生の stderr を
        // 貼ると、その diff が端末と生成ログの `error` に流れ込む。`error` は
        // 詳細度(`content = "metadata"`)の振り分け対象外なので、
        // 「metadata では diff を残さない」という設計がこの経路だけで破れる。
        let status = exit_status(true);
        let stderr = concat!(
            "Reading prompt from stdin...\n",
            "<changes>\n",
            "diff --git a/src/error.rs b/src/error.rs\n",
            "+const API_TOKEN: &str = \"super-secret-value\";\n",
            "+    let read_error = std::io::Error::last_os_error();\n",
            "</changes>\n",
            "stream error: unexpected EOF\n"
        );
        let result = AiService::process_provider_output(&AiProvider::Codex, status, "", stderr);
        let err = result.unwrap_err().to_string();

        assert!(
            err.contains("empty response"),
            "空stdoutでは 'empty response' エラーになるべき: {}",
            err
        );
        assert!(
            !err.contains("diff --git"),
            "プロンプトのエコー(diff)がエラー文字列へ漏れている: {}",
            err
        );
        assert!(
            !err.contains("super-secret-value"),
            "diff の中身がエラー文字列へ漏れている: {}",
            err
        );
        assert!(
            err.contains("unexpected EOF"),
            "本当の失敗理由は残すべき: {}",
            err
        );
    }

    #[test]
    fn test_process_provider_output_codex_stderr_error_keyword_skipped() {
        // Codex: exit code 0 + stdout あり + stderr に "error:" → stderrは無視されて正常
        let status = exit_status(true);
        let result = AiService::process_provider_output(
            &AiProvider::Codex,
            status,
            "feat: implement auth",
            "error: some debug info from codex",
        );
        assert!(
            result.is_ok(),
            "Codex では stderr の 'error:' は無視されるべき"
        );
        assert_eq!(result.unwrap(), "feat: implement auth");
    }

    #[test]
    fn test_process_provider_output_claude_stderr_error_keyword_skipped() {
        // Claude: exit code 0 + stdout あり + stderr に "error:" → stderrは無視されて正常
        let status = exit_status(true);
        let result = AiService::process_provider_output(
            &AiProvider::Claude,
            status,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"fix: correct null check"}"#,
            "error: prompt echo from claude",
        );
        assert!(
            result.is_ok(),
            "Claude では stderr の 'error:' は無視されるべき"
        );
        assert_eq!(result.unwrap(), "fix: correct null check");
    }

    #[test]
    fn test_process_provider_output_opencode_stderr_file_not_found_error() {
        // 非Codex/Claude (opencode): exit code 0 + stdout あり + stderr に "file not found" → エラー
        let status = exit_status(true);
        let result = AiService::process_provider_output(
            &AiProvider::Opencode,
            status,
            "feat: ok",
            "file not found: /usr/local/bin/opencode",
        );
        assert!(
            result.is_err(),
            "非Codex/Claude では stderr の 'file not found' はエラーになるべき"
        );
    }

    #[test]
    fn test_process_provider_output_apple_intelligence_stderr_error_keyword() {
        // 非Codex/Claude (AppleIntelligence): exit code 0 + stdout あり + stderr に "error:" → エラー
        let status = exit_status(true);
        let result = AiService::process_provider_output(
            &AiProvider::AppleIntelligence,
            status,
            "feat: add feature",
            "error: model initialization failed",
        );
        assert!(
            result.is_err(),
            "非Codex/Claude では stderr の 'error:' はエラーになるべき"
        );
    }

    // ============================================================
    // clean_message エッジケース追加テスト
    // ============================================================

    #[test]
    fn test_clean_message_nested_code_block() {
        // ネストされたコードブロック: 外側の ``` のみが除去される
        let message = "```\n```inner```\n```";
        let result = AiService::clean_message(message);
        assert_eq!(result, "```inner```");
    }

    #[test]
    fn test_clean_message_multiple_consecutive_code_blocks() {
        // 複数の連続するコードブロック: 外側だけが ``` で囲まれていないため、そのまま
        let message = "```\nfirst block\n```\n```\nsecond block\n```";
        // 先頭が ``` で末尾も ``` だが、中間にも ``` があるので外側として処理される
        let result = AiService::clean_message(message);
        // starts_with("```") && ends_with("```") なので外側が除去され、
        // 中間の内容が残る。ensure_body_separatorで件名と本文の間に空行挿入。
        assert_eq!(result, "first block\n\n```\n```\nsecond block");
    }

    #[test]
    fn test_clean_message_inline_backtick_code() {
        // バッククォートのインラインコード: コードブロックではないのでそのまま維持
        let message = "`feat: add`";
        let result = AiService::clean_message(message);
        // starts_with("```") ではないのでコードブロック除去は行われない
        // 引用符の trim_matches も ` はマッチしない
        assert_eq!(result, "`feat: add`");
    }

    // ============================================================
    // ensure_body_separator: 追加エッジケース
    // ============================================================

    #[test]
    fn test_ensure_body_separator_tab_only_second_line() {
        // 2行目がタブのみの場合は空行として扱われる
        let message = "feat: add feature\n\t\nBody text";
        let result = AiService::ensure_body_separator(message);
        // タブのみの行は trim() で空になるため、空行として扱われる
        assert_eq!(result, "feat: add feature\n\t\nBody text");
    }

    #[test]
    fn test_ensure_body_separator_multiple_body_lines() {
        // 複数行の本文で2行目が非空の場合、空行が挿入される
        let message = "feat: add feature\nline 2\nline 3\nline 4";
        let result = AiService::ensure_body_separator(message);
        assert_eq!(result, "feat: add feature\n\nline 2\nline 3\nline 4");
    }

    // ============================================================
    // clean_message: 追加エッジケース
    // ============================================================

    #[test]
    fn test_clean_message_single_quotes_wrapping() {
        // シングルクォートで囲まれたメッセージ
        let message = "'feat: add new feature'";
        let result = AiService::clean_message(message);
        assert_eq!(result, "feat: add new feature");
    }

    #[test]
    fn test_clean_message_double_quotes_wrapping() {
        // ダブルクォートで囲まれたメッセージ
        let message = "\"fix: resolve crash\"";
        let result = AiService::clean_message(message);
        assert_eq!(result, "fix: resolve crash");
    }

    #[test]
    fn test_clean_message_code_block_with_trailing_whitespace() {
        // コードブロック前後に空白がある場合
        let message = "  ```\nfeat: add feature\n```  ";
        let result = AiService::clean_message(message);
        assert_eq!(result, "feat: add feature");
    }

    #[test]
    fn test_clean_message_preserves_body_separator() {
        // 件名と本文の間の空行が保持される
        let message = "feat: add feature\n\nDetailed description here";
        let result = AiService::clean_message(message);
        assert_eq!(result, "feat: add feature\n\nDetailed description here");
    }

    // ============================================================
    // build_prompt: squash + body の組み合わせテスト
    // ============================================================

    #[test]
    fn test_build_prompt_squash_with_body() {
        // squash用のプロンプトはprefix_type="conventional"、commitsなし
        let diff = "diff content";
        let prompt =
            AiService::build_prompt(diff, &[], "Japanese", Some("conventional"), true, None);
        assert!(prompt.contains("diff content"));
        assert!(prompt.contains("Japanese"));
        // Conventional Commits ガイドが含まれる
        assert!(prompt.contains("feat:"));
        assert!(prompt.contains("fix:"));
    }

    #[test]
    fn test_build_prompt_with_agent_context_and_body() {
        // agent_contextとbodyの両方が有効な場合
        let diff = "diff content";
        let agent_context = "Implementing user authentication feature";
        let prompt = AiService::build_prompt(
            diff,
            &["feat: previous commit".to_string()],
            "English",
            None,
            true,
            Some(agent_context),
        );
        assert!(prompt.contains(agent_context));
        assert!(prompt.contains("diff content"));
    }

    // ============================================================
    // format_command_for_debug: 特殊文字を含むプロンプト
    // ============================================================

    #[test]
    fn test_format_command_for_debug_prompt_with_newlines() {
        // 改行を含むプロンプトがエスケープされる
        let service = AiService::new();
        let prompt = "line 1\nline 2\nline 3";
        let result = service.format_command_for_debug(
            &AiProvider::Antigravity,
            &service.models.antigravity.clone(),
            &ProviderStep::from_provider("antigravity"),
            prompt,
            None,
        );
        assert!(result.contains("line 1\nline 2"));
    }

    #[test]
    fn test_format_command_for_debug_apple_intelligence_special_chars() {
        // Apple Intelligenceプロバイダーでの特殊文字処理
        let service = AiService::new();
        let prompt = "feat: add 'quotes' and \"doubles\"";
        let result = service.format_command_for_debug(
            &AiProvider::AppleIntelligence,
            "",
            &ProviderStep::from_provider("apple-intelligence"),
            prompt,
            None,
        );
        assert!(result.starts_with("echo '"));
        assert!(result.contains("apple-ai"));
    }

    // ============================================================
    // clean_message: コードブロック内に引用符がある場合
    // ============================================================

    #[test]
    fn test_clean_message_code_block_with_inner_quotes() {
        // コードブロック除去後にさらに引用符が残る場合
        let msg = "```\n\"feat: add feature\"\n```";
        assert_eq!(AiService::clean_message(msg), "feat: add feature");
    }

    #[test]
    fn test_clean_message_backtick_only_opening() {
        // 開始バッククォートのみで閉じがない場合はそのまま
        let msg = "```\nfeat: add feature";
        // starts_with("```") は true だが ends_with("```") は false
        let result = AiService::clean_message(msg);
        assert!(result.contains("feat: add feature"));
    }

    // ============================================================
    // clean_message: 連続コードブロック・複合エッジケース
    // ============================================================

    #[test]
    fn test_clean_message_consecutive_code_blocks() {
        // 複数のコードブロックがある場合、最外層のみ除去される
        let msg = "```\nfeat: inner\n```\nextra text\n```\nfix: another\n```";
        let result = AiService::clean_message(msg);
        // 最初の ``` と最後の ``` が除去され、中間が残る
        assert!(result.contains("feat: inner"));
    }

    #[test]
    fn test_clean_message_code_block_two_lines_only() {
        // コードブロックが2行のみ（開始 + 終了）の場合は中身が無いので空になる
        let msg = "```\n```";
        let result = AiService::clean_message(msg);
        assert_eq!(result, "");
    }

    #[test]
    fn test_clean_message_nested_quotes_in_code_block() {
        // コードブロック内にクォートがネストされている場合
        let msg = "```\n\"feat: 'quoted' message\"\n```";
        let result = AiService::clean_message(msg);
        assert_eq!(result, "feat: 'quoted' message");
    }

    // ============================================================
    // ensure_body_separator: エッジケース
    // ============================================================

    #[test]
    fn test_ensure_body_separator_already_has_blank_line() {
        // 空行が既にある場合はそのまま
        let msg = "feat: title\n\n- body";
        let result = AiService::ensure_body_separator(msg);
        assert_eq!(result, msg);
    }

    #[test]
    fn test_ensure_body_separator_no_blank_line() {
        // 空行がない場合は挿入される
        let msg = "feat: title\n- body";
        let result = AiService::ensure_body_separator(msg);
        assert_eq!(result, "feat: title\n\n- body");
    }

    #[test]
    fn test_ensure_body_separator_one_line_unchanged() {
        // 1行の場合はそのまま
        let msg = "feat: title";
        let result = AiService::ensure_body_separator(msg);
        assert_eq!(result, msg);
    }

    #[test]
    fn test_ensure_body_separator_spaces_only_second_line_treated_as_blank() {
        // 2行目が空白のみの場合は空行とみなされそのまま
        let msg = "feat: title\n   \n- body";
        let result = AiService::ensure_body_separator(msg);
        assert_eq!(result, msg);
    }

    // ============================================================
    // process_provider_output: 空白stderrとGemini以外のstderrチェック
    // ============================================================

    #[test]
    fn test_process_provider_output_gemini_stderr_whitespace_only() {
        // Geminiでstderrが空白のみの場合、エラー扱いにならない
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        let status = ExitStatus::from_raw(0);
        let result = AiService::process_provider_output(
            &AiProvider::Antigravity,
            status,
            "feat: add feature\n",
            "   \n  ",
        );
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "feat: add feature");
    }

    #[test]
    fn test_process_provider_output_gemini_stderr_with_error_keyword() {
        // Gemini（Codex/Claude以外）でstderrに "error:" が含まれる場合はエラー
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        let status = ExitStatus::from_raw(0);
        let result = AiService::process_provider_output(
            &AiProvider::Antigravity,
            status,
            "feat: add feature\n",
            "error: something went wrong",
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_process_provider_output_codex_stderr_with_error_ignored() {
        // Codexではstderrのerror検出をスキップ（誤検出防止）
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        let status = ExitStatus::from_raw(0);
        let result = AiService::process_provider_output(
            &AiProvider::Codex,
            status,
            "feat: add feature\n",
            "error: this is just a log line",
        );
        assert!(result.is_ok());
    }

    #[test]
    fn test_process_provider_output_stdout_becomes_empty_after_clean() {
        // clean_message後に空になるケース
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        let status = ExitStatus::from_raw(0);
        let result =
            AiService::process_provider_output(&AiProvider::Antigravity, status, "  \"\"  \n", "");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("empty response"));
    }

    // ============================================================
    // extract_error: プロバイダー別の複合エラーパターン
    // ============================================================

    #[test]
    fn test_extract_error_gemini_first_of_multiple_api_errors() {
        // 複数のAPIエラーがある場合、最初のものが返される
        let stderr = "[API Error: rate limit]\n[API Error: quota exceeded]";
        let result = AiService::extract_error(stderr, &AiProvider::Antigravity);
        assert_eq!(result, "[API Error: rate limit]");
    }

    #[test]
    fn test_extract_error_codex_uppercase_error_over_lowercase() {
        // "ERROR:" が "error" より優先される
        let stderr =
            "Reading prompt from stdin...\nerror: minor issue\nERROR: Your access token expired";
        let result = AiService::extract_error(stderr, &AiProvider::Codex);
        assert_eq!(result, "ERROR: Your access token expired");
    }

    #[test]
    fn test_extract_error_opencode_failed_keyword() {
        // opencode: "failed" キーワードの検出
        let stderr = "Starting...\nConnection failed to server\nDone";
        let result = AiService::extract_error(stderr, &AiProvider::Opencode);
        assert_eq!(result, "Connection failed to server");
    }

    #[test]
    fn test_extract_error_apple_intelligence_error_prefix() {
        // Apple Intelligence: "Error:" プレフィックスの検出
        let stderr = "Initializing model...\nError: Model not available\nCleanup done";
        let result = AiService::extract_error(stderr, &AiProvider::AppleIntelligence);
        assert_eq!(result, "Error: Model not available");
    }

    #[test]
    fn test_extract_error_apple_intelligence_no_error_prefix() {
        // Apple Intelligence: "Error:" がない場合は最初の非空行
        let stderr = "\n  \nSome generic message\nAnother line";
        let result = AiService::extract_error(stderr, &AiProvider::AppleIntelligence);
        assert_eq!(result, "Some generic message");
    }

    // ============================================================
    // build_prompt: 特殊文字・大量コミットのテスト
    // ============================================================

    #[test]
    fn test_build_prompt_with_special_chars_in_diff() {
        // diff内に特殊文字が含まれる場合でもプロンプトが壊れない
        let diff = "diff --git a/file.rs b/file.rs\n+let s = \"hello\\nworld\";";
        let prompt =
            AiService::build_prompt(diff, &[], "Japanese", Some("conventional"), false, None);
        assert!(prompt.contains(diff));
        assert!(prompt.contains("<changes>"));
        assert!(prompt.contains("</changes>"));
    }

    #[test]
    fn test_build_prompt_with_many_recent_commits() {
        // 大量のコミットが渡された場合の番号付け
        let commits: Vec<String> = (1..=20).map(|i| format!("commit {}", i)).collect();
        let prompt = AiService::build_prompt("diff", &commits, "Japanese", None, false, None);
        assert!(prompt.contains("1. commit 1"));
        assert!(prompt.contains("20. commit 20"));
    }

    #[test]
    fn test_build_prompt_agent_context_empty_string() {
        // agent_contextが空文字列の場合、agent-contextセクションは含まれない
        let prompt = AiService::build_prompt("diff", &[], "Japanese", None, false, Some(""));
        assert!(!prompt.contains("<agent-context>"));
    }

    #[test]
    fn test_build_prompt_custom_prefix_type() {
        // カスタムprefix_typeが正しく反映される
        let prompt = AiService::build_prompt(
            "diff",
            &[],
            "Japanese",
            Some("my-custom-format"),
            false,
            None,
        );
        assert!(prompt.contains("Use the following prefix format: my-custom-format"));
    }

    // ============================================================
    // clean_message のテスト
    // ============================================================

    #[test]
    fn test_clean_message_plain_text() {
        // 通常のメッセージはそのまま返る
        assert_eq!(
            AiService::clean_message("feat: add feature"),
            "feat: add feature"
        );
    }

    #[test]
    fn test_clean_message_markdown_code_block() {
        // マークダウンのコードブロックが除去される
        let msg = "```\nfeat: add feature\n```";
        assert_eq!(AiService::clean_message(msg), "feat: add feature");
    }

    #[test]
    fn test_clean_message_markdown_code_block_with_lang() {
        // 言語指定付きコードブロック
        let msg = "```text\nfix: resolve bug\n```";
        assert_eq!(AiService::clean_message(msg), "fix: resolve bug");
    }

    #[test]
    fn test_clean_message_surrounding_quotes() {
        // 前後の引用符が除去される
        assert_eq!(AiService::clean_message("\"feat: add\""), "feat: add");
        assert_eq!(AiService::clean_message("'fix: bug'"), "fix: bug");
    }

    #[test]
    fn test_clean_message_whitespace_trim() {
        // 前後の空白がトリムされる
        assert_eq!(AiService::clean_message("  feat: add  "), "feat: add");
    }

    #[test]
    fn test_clean_message_empty_and_whitespace() {
        assert_eq!(AiService::clean_message(""), "");
        assert_eq!(AiService::clean_message("   "), "");
    }

    #[test]
    fn test_clean_message_code_block_only_backticks() {
        // バッククォートだけの場合（2行）→ 中身が無いので空(``` を件名にしない)
        let msg = "```\n```";
        let result = AiService::clean_message(msg);
        assert_eq!(result, "");
    }

    #[test]
    fn test_clean_message_multiline_with_body() {
        // 複数行メッセージ（件名 + 本文）
        let msg = "feat: add feature\ndetail line";
        let result = AiService::clean_message(msg);
        // 2行目が空行でないので空行が挿入される
        assert_eq!(result, "feat: add feature\n\ndetail line");
    }

    #[test]
    fn test_clean_message_multiline_with_separator() {
        // 既に空行セパレータがある場合はそのまま
        let msg = "feat: add feature\n\n- detail 1\n- detail 2";
        assert_eq!(AiService::clean_message(msg), msg);
    }

    // ============================================================
    // ensure_body_separator のテスト
    // ============================================================

    #[test]
    fn test_ensure_body_separator_single_line_short() {
        assert_eq!(AiService::ensure_body_separator("feat: add"), "feat: add");
    }

    #[test]
    fn test_ensure_body_separator_already_separated() {
        let msg = "title\n\nbody";
        assert_eq!(AiService::ensure_body_separator(msg), msg);
    }

    #[test]
    fn test_ensure_body_separator_no_separator() {
        let msg = "title\nbody";
        assert_eq!(AiService::ensure_body_separator(msg), "title\n\nbody");
    }

    #[test]
    fn test_ensure_body_separator_multiple_body_lines_simple() {
        let msg = "title\nline1\nline2\nline3";
        assert_eq!(
            AiService::ensure_body_separator(msg),
            "title\n\nline1\nline2\nline3"
        );
    }

    // ============================================================
    // extract_error のテスト
    // ============================================================

    #[test]
    fn test_extract_error_gemini_api_error_lowercase() {
        let stderr = "Some info\n[API Error: rate limit exceeded]\nMore info";
        assert_eq!(
            AiService::extract_error(stderr, &AiProvider::Antigravity),
            "[API Error: rate limit exceeded]"
        );
    }

    #[test]
    fn test_extract_error_gemini_critical_error_broke() {
        let stderr = "An unexpected critical error occurred:Error: something broke";
        let result = AiService::extract_error(stderr, &AiProvider::Antigravity);
        assert!(result.contains("critical error"));
    }

    #[test]
    fn test_extract_error_antigravity_no_match_returns_first_line() {
        // 既知パターンに合致しない場合は最初の非空行を返す
        let stderr = "some random output";
        assert_eq!(
            AiService::extract_error(stderr, &AiProvider::Antigravity),
            "some random output"
        );
    }

    #[test]
    fn test_extract_error_codex_error_line() {
        let stderr = "Reading prompt...\nERROR: Your access token expired\nReconnecting...";
        assert_eq!(
            AiService::extract_error(stderr, &AiProvider::Codex),
            "ERROR: Your access token expired"
        );
    }

    #[test]
    fn test_extract_error_codex_lowercase_error() {
        let stderr = "Reading prompt...\nSomething error happened\n";
        assert_eq!(
            AiService::extract_error(stderr, &AiProvider::Codex),
            "Something error happened"
        );
    }

    /// Codex は stderr にプロンプト全文(= staged diff)をエコーする。
    /// diff の中の "error" を実際の失敗理由より先に拾ってはいけない。
    #[test]
    fn test_extract_error_codex_prefers_real_error_over_prompt_echo() {
        let stderr = concat!(
            "Reading prompt from stdin...\n",
            "diff --git a/src/lib.rs b/src/lib.rs\n",
            "+    let mut read_error: Option<std::io::Error> = None;\n",
            "stream error: connection reset by peer\n",
        );
        assert_eq!(
            AiService::extract_error(stderr, &AiProvider::Codex),
            "stream error: connection reset by peer"
        );
    }

    /// "ERROR:" で始まる行を探す段でも、エコーされたプロンプト側を先に拾わない
    #[test]
    fn test_extract_error_codex_prefers_real_error_prefix_over_echoed_one() {
        // agent context や diff の中に行頭 "ERROR:" が現れることはありうる
        let stderr = concat!(
            "Reading prompt from stdin...\n",
            "ERROR: failed to open config file\n",
            "ERROR: rate limit exceeded\n",
        );
        assert_eq!(
            AiService::extract_error(stderr, &AiProvider::Codex),
            "ERROR: rate limit exceeded"
        );
    }

    #[test]
    fn test_extract_error_codex_fallback_last_line() {
        let stderr = "Reading prompt...\nReconnecting...\nUnknown issue";
        assert_eq!(
            AiService::extract_error(stderr, &AiProvider::Codex),
            "Unknown issue"
        );
    }

    #[test]
    fn test_extract_error_claude_first_line() {
        let stderr = "Connection refused\nRetrying...";
        assert_eq!(
            AiService::extract_error(stderr, &AiProvider::Claude),
            "Connection refused"
        );
    }

    #[test]
    fn test_extract_error_claude_empty() {
        assert_eq!(
            AiService::extract_error("", &AiProvider::Claude),
            "API request failed"
        );
    }

    #[test]
    fn test_extract_error_opencode_error_keyword() {
        let stderr = "info: starting\nerror: model not found\n";
        assert_eq!(
            AiService::extract_error(stderr, &AiProvider::Opencode),
            "error: model not found"
        );
    }

    #[test]
    fn test_extract_error_opencode_failed_keyword_timeout() {
        let stderr = "Request failed due to timeout\n";
        assert_eq!(
            AiService::extract_error(stderr, &AiProvider::Opencode),
            "Request failed due to timeout"
        );
    }

    #[test]
    fn test_extract_error_apple_intelligence() {
        let stderr = "Info: loading model\nError: model unavailable\n";
        assert_eq!(
            AiService::extract_error(stderr, &AiProvider::AppleIntelligence),
            "Error: model unavailable"
        );
    }

    // ============================================================
    // process_provider_output のテスト
    // ============================================================

    #[test]
    fn test_process_provider_output_success() {
        use std::process::Command;
        // 正常終了のExitStatusを取得
        let status = Command::new("true").status().unwrap();
        let result =
            AiService::process_provider_output(&AiProvider::Antigravity, status, "feat: add\n", "");
        assert_eq!(result.unwrap(), "feat: add");
    }

    #[test]
    fn test_process_provider_output_empty_stdout() {
        use std::process::Command;
        let status = Command::new("true").status().unwrap();
        let result = AiService::process_provider_output(&AiProvider::Antigravity, status, "", "");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("empty response"));
    }

    #[test]
    fn test_process_provider_output_failed_exit() {
        use std::process::Command;
        let status = Command::new("false").status().unwrap();
        let result = AiService::process_provider_output(
            &AiProvider::Antigravity,
            status,
            "",
            "some error output",
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_process_provider_output_stderr_error_for_gemini_via_command() {
        use std::process::Command;
        let status = Command::new("true").status().unwrap();
        // Gemini はstderrに "error:" があるとエラー扱い
        let result = AiService::process_provider_output(
            &AiProvider::Antigravity,
            status,
            "feat: add",
            "error: something",
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_process_provider_output_stderr_ignored_for_codex() {
        use std::process::Command;
        let status = Command::new("true").status().unwrap();
        // Codex はstderrに "error:" があっても無視
        let result = AiService::process_provider_output(
            &AiProvider::Codex,
            status,
            "feat: add\n",
            "error: some debug info",
        );
        assert_eq!(result.unwrap(), "feat: add");
    }

    #[test]
    fn test_process_provider_output_stderr_ignored_for_claude() {
        use std::process::Command;
        let status = Command::new("true").status().unwrap();
        // Claude もstderrのエラーチェックをスキップ
        let result = AiService::process_provider_output(
            &AiProvider::Claude,
            status,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"fix: resolve bug\n"}"#,
            "error: debug output",
        );
        assert_eq!(result.unwrap(), "fix: resolve bug");
    }

    // ============================================================
    // format_command_for_debug のテスト
    // ============================================================

    #[test]
    fn test_format_command_antigravity_basic() {
        // antigravity モデルが空なら、デバッグ表示には `-p PROMPT` だけが現れる
        // (`--model`/`--debug` は付かない)。
        let service = AiService {
            steps: vec![ProviderStep::from_provider("antigravity")],
            language: "Japanese".to_string(),
            models: ModelsConfig {
                // モデル未指定(空)なら agy 既定に委ねるため `--model` を付けない
                antigravity: String::new(),
                ..Default::default()
            },
            ..Default::default()
        };
        let cmd = service.format_command_for_debug(
            &AiProvider::Antigravity,
            "",
            &ProviderStep::from_provider("antigravity"),
            "test prompt",
            None,
        );
        assert!(
            cmd.starts_with("agy "),
            "expected `agy` invocation, got: {}",
            cmd
        );
        assert!(cmd.contains("-p 'test prompt'"));
        // モデル未指定なので --model は付かない
        assert!(!cmd.contains("--model"));
        // agy には --debug フラグがない
        assert!(!cmd.contains("--debug"));
    }

    #[test]
    fn test_format_command_antigravity_with_model() {
        // antigravity モデルを指定すると、デバッグ表示に `--model` が現れる。
        let service = AiService {
            steps: vec![ProviderStep::from_provider("antigravity")],
            language: "Japanese".to_string(),
            models: ModelsConfig {
                antigravity: "GPT-OSS 120B (Medium)".to_string(),
                ..Default::default()
            },
            debug: true,
            ..Default::default()
        };
        let cmd = service.format_command_for_debug(
            &AiProvider::Antigravity,
            "GPT-OSS 120B (Medium)",
            &ProviderStep::from_provider("antigravity"),
            "prompt",
            None,
        );
        assert!(cmd.contains("--model 'GPT-OSS 120B (Medium)'"));
        assert!(cmd.contains("-p 'prompt'"));
        // agy には --debug フラグがない
        assert!(!cmd.contains("--debug"));
    }

    #[test]
    fn test_format_command_codex_always_disables_hooks() {
        // stop_hook_active = false でも常に --disable hooks が付く
        let service = AiService {
            steps: vec![ProviderStep::from_provider("codex")],
            language: "Japanese".to_string(),
            models: ModelsConfig::default(),
            ..Default::default()
        };
        let cmd = service.format_command_for_debug(
            &AiProvider::Codex,
            &service.models.codex.clone(),
            &ProviderStep::from_provider("codex"),
            "prompt",
            None,
        );
        assert!(cmd.contains("--disable hooks"));
    }

    #[test]
    fn test_format_command_claude() {
        let service = AiService {
            steps: vec![ProviderStep::from_provider("claude")],
            language: "Japanese".to_string(),
            models: ModelsConfig {
                claude: "haiku".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };
        let cmd = service.format_command_for_debug(
            &AiProvider::Claude,
            "haiku",
            &ProviderStep::from_provider("claude"),
            "prompt",
            None,
        );
        assert!(cmd.contains("claude"));
        assert!(cmd.contains("--model 'haiku'"));
        assert!(cmd.contains("-p"));
    }

    #[test]
    fn test_format_command_prompt_with_single_quotes() {
        // シングルクォートを含むプロンプトのエスケープ
        let service = AiService::new();
        let cmd = service.format_command_for_debug(
            &AiProvider::Antigravity,
            &service.models.antigravity.clone(),
            &ProviderStep::from_provider("antigravity"),
            "it's a test",
            None,
        );
        assert!(cmd.contains("it'\\''s a test"));
    }

    // ============================================================
    // AiService::from_config のテスト
    // ============================================================

    #[test]
    fn test_from_config_default() {
        let config = Config::default();
        let service = AiService::from_config(&config);
        assert_eq!(service.language, "Japanese");
        assert!(!service.steps.is_empty());
    }

    #[test]
    fn test_from_config_custom_language() {
        let config = Config {
            language: "English".to_string(),
            ..Default::default()
        };
        let service = AiService::from_config(&config);
        assert_eq!(service.language, "English");
    }

    #[test]
    fn test_from_config_empty_providers_fallback() {
        // 空のプロバイダーリストではデフォルトにフォールバック
        let config = Config {
            providers: vec![],
            ..Default::default()
        };
        let service = AiService::from_config(&config);
        assert!(!service.steps.is_empty());
    }

    #[test]
    fn test_from_config_invalid_providers_fallback() {
        // 無効なプロバイダー名のみの場合もデフォルトにフォールバック
        let config = Config {
            providers: vec![
                ProviderStep::from_provider("invalid1"),
                ProviderStep::from_provider("invalid2"),
            ],
            ..Default::default()
        };
        let service = AiService::from_config(&config);
        assert!(!service.steps.is_empty());
    }

    #[test]
    fn test_from_config_custom_timeout() {
        let config = Config {
            provider_timeout_seconds: 120,
            ..Default::default()
        };
        let service = AiService::from_config(&config);
        assert_eq!(service.timeout_seconds, 120);
    }

    // ============================================================
    // TempFile: 基本動作テスト
    // ============================================================

    #[test]
    fn test_temp_file_content_written() {
        // 書き込んだ内容が正しく保存される
        let content = b"test prompt content";
        let tmp = TempFile::create_with_content(content).unwrap();
        let read_back = std::fs::read(tmp.path()).unwrap();
        assert_eq!(read_back, content);
    }

    #[test]
    fn test_temp_file_unique_paths() {
        // 複数のファイルが異なるパスを持つ
        let tmp1 = TempFile::create_with_content(b"a").unwrap();
        let tmp2 = TempFile::create_with_content(b"b").unwrap();
        assert_ne!(tmp1.path(), tmp2.path());
    }

    #[test]
    fn test_temp_file_drop_cleanup() {
        // Drop後にファイルが削除される
        let path = {
            let tmp = TempFile::create_with_content(b"temp").unwrap();
            let p = tmp.path().to_path_buf();
            assert!(p.exists());
            p
        };
        assert!(!path.exists());
    }

    #[test]
    fn test_temp_file_multibyte_content() {
        // マルチバイト文字を含むコンテンツが正しく保存される
        let content = "日本語プロンプト 🚀".as_bytes();
        let tmp = TempFile::create_with_content(content).unwrap();
        let read_back = std::fs::read_to_string(tmp.path()).unwrap();
        assert_eq!(read_back, "日本語プロンプト 🚀");
    }

    #[test]
    fn test_temp_file_empty_content() {
        // 空コンテンツでもファイルは正常に作成される
        let tmp = TempFile::create_with_content(b"").unwrap();
        let read_back = std::fs::read(tmp.path()).unwrap();
        assert!(read_back.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn test_temp_file_is_not_readable_by_group_or_others() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempFile::create_with_content(b"secret diff").unwrap();
        let mode = std::fs::metadata(tmp.path()).unwrap().permissions().mode();

        assert_eq!(mode & 0o077, 0);
    }

    // ============================================================
    // extract_error: 追加エッジケーステスト
    // ============================================================

    #[test]
    fn test_extract_error_codex_reading_prompt_skipped() {
        // "Reading prompt" で始まる行はスキップされる
        let stderr = "Reading prompt from stdin\n";
        let result = AiService::extract_error(stderr, &AiProvider::Codex);
        assert_eq!(result, "Codex API request failed");
    }

    #[test]
    fn test_extract_error_claude_whitespace_only() {
        let result = AiService::extract_error("   \n   \n   ", &AiProvider::Claude);
        assert_eq!(result, "API request failed");
    }

    #[test]
    fn test_extract_error_opencode_empty_stderr() {
        let result = AiService::extract_error("", &AiProvider::Opencode);
        assert_eq!(result, "opencode request failed");
    }

    #[test]
    fn test_extract_error_apple_intelligence_non_error_line() {
        let stderr = "just some info output";
        let result = AiService::extract_error(stderr, &AiProvider::AppleIntelligence);
        assert_eq!(result, "just some info output");
    }

    // ============================================================
    // clean_message: クォート組み合わせの挙動を文書化するテスト
    // ============================================================

    #[test]
    fn test_clean_message_outer_single_inner_double_quotes() {
        // 外側 single 内側 double のクォートは外側だけが除去される。
        // 引用符の種類ごとに順に処理するため、まず `"` では両端が揃わず変化せず、
        // 続く `'` の処理で外側だけが外れて内側の `"text"` がそのまま残る。
        let message = "'\"feat: add feature\"'";
        assert_eq!(AiService::clean_message(message), "\"feat: add feature\"");
    }

    #[test]
    fn test_clean_message_double_outer_quotes_removed_once() {
        // 連続する複数の同種クォートは、対になっている限り繰り返し除去される。
        let message = "\"\"feat: scope\"\"";
        assert_eq!(AiService::clean_message(message), "feat: scope");
    }

    #[test]
    fn test_clean_message_keeps_unpaired_quotes() {
        // 片側にしかない引用符は本文の一部であって囲みではない。以前は
        // `trim_matches` が両端を独立に削っていたため、末尾の閉じ引用符だけが
        // 落ちて「引用符が閉じていない件名」がそのままコミットされていた。
        // 下流の欠陥検出(打ち切り / 複数メッセージ / タグ残り)はどれも
        // これを捕まえないため、ここで壊さないことが唯一の防波堤になる。

        // revert の慣用形式(git revert の既定メッセージと同じ形)
        assert_eq!(
            AiService::clean_message("revert: \"feat: 認証追加\""),
            "revert: \"feat: 認証追加\""
        );
        // 先頭だけが引用符のケースも同じ理由で保持する
        assert_eq!(
            AiService::clean_message("\"foo\" のバグを修正"),
            "\"foo\" のバグを修正"
        );
        // 引用が本文中に複数あっても、囲みでない限り触らない
        assert_eq!(
            AiService::clean_message("chore: rename \"foo\" to \"bar\""),
            "chore: rename \"foo\" to \"bar\""
        );
        // シングルクォートでも同様
        assert_eq!(
            AiService::clean_message("fix: 'foo' の不具合"),
            "fix: 'foo' の不具合"
        );
    }

    #[test]
    fn test_clean_message_treats_quote_only_response_as_empty() {
        // 対になっていない引用符を保持するようにした副作用で、`"` だけの応答が
        // 「1 文字の有効なメッセージ」として通る余地ができた(以前は両端を独立に
        // 削るので空になり、空応答として次のプロバイダーへ落ちていた)。
        // 中身が無い点は空応答と同じなので、その扱いに戻す。
        assert_eq!(AiService::clean_message("\""), "");
        assert_eq!(AiService::clean_message("\"\"\""), "");
        assert_eq!(AiService::clean_message("'"), "");
        assert_eq!(AiService::clean_message("  \"  '  "), "");
        // 中身があるものは当然そのまま
        assert_eq!(AiService::clean_message("\"a\""), "a");
    }

    // ============================================================
    // extract_error: 追加エッジケース
    // ============================================================

    #[test]
    fn test_extract_error_opencode_failed_in_unrelated_text() {
        // Opencode は "failed" を含む最初の行をエラーとみなすため、
        // 通常情報のテキストでも "failed" を含むと拾われる挙動を文書化する。
        let stderr = "info: previous run failed retry succeeded";
        let result = AiService::extract_error(stderr, &AiProvider::Opencode);
        assert_eq!(result, "info: previous run failed retry succeeded");
    }

    #[test]
    fn test_extract_error_codex_uppercase_priority_over_lowercase() {
        // ERROR: で始まる行が先に抽出され、後続の "error" を含む行は無視される。
        let stderr = "informational line\nERROR: top priority error\nlowercase error info";
        let result = AiService::extract_error(stderr, &AiProvider::Codex);
        assert_eq!(result, "ERROR: top priority error");
    }

    // ============================================================
    // env 明示上書き / command バイナリ差し替え
    // (token-burn の env 継承バグ対策の中核: step.env が Command に明示適用される)
    // ============================================================

    #[cfg(not(windows))]
    #[test]
    fn test_build_provider_command_applies_env_override() {
        // step.env は Command::env() で明示設定され、spawn 時に親環境を上書きする。
        let service = AiService::new();
        let mut step = ProviderStep::from_provider("codex");
        step.env
            .insert("CODEX_HOME".to_string(), "/custom/codex".to_string());
        let output_file = TempFile::create_with_content(b"").unwrap();
        let (cmd, _) = service
            .build_provider_command(
                &AiProvider::Codex,
                &step,
                "",
                "prompt",
                None,
                Some(&output_file),
            )
            .unwrap();
        let has_env = cmd.get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("CODEX_HOME")
                && v == Some(std::ffi::OsStr::new("/custom/codex"))
        });
        assert!(
            has_env,
            "CODEX_HOME が Command に明示設定されているべき(親環境への暗黙依存を避ける)"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn test_build_provider_command_uses_custom_binary() {
        // command 指定時は provider 既定バイナリではなく指定バイナリを起動する。
        let service = AiService::new();
        let mut step = ProviderStep::from_provider("codex");
        step.command = Some(vec!["/my/wrapper.sh".to_string()]);
        let output_file = TempFile::create_with_content(b"").unwrap();
        let (cmd, _) = service
            .build_provider_command(
                &AiProvider::Codex,
                &step,
                "",
                "prompt",
                None,
                Some(&output_file),
            )
            .unwrap();
        assert_eq!(cmd.get_program().to_string_lossy(), "/my/wrapper.sh");
    }

    #[cfg(not(windows))]
    #[test]
    fn test_build_provider_command_default_binary_when_no_command() {
        // command 未指定なら provider 既定バイナリ(codex)。
        let service = AiService::new();
        let step = ProviderStep::from_provider("codex");
        let output_file = TempFile::create_with_content(b"").unwrap();
        let (cmd, _) = service
            .build_provider_command(
                &AiProvider::Codex,
                &step,
                "",
                "prompt",
                None,
                Some(&output_file),
            )
            .unwrap();
        assert_eq!(cmd.get_program().to_string_lossy(), "codex");
    }

    #[cfg(not(windows))]
    #[test]
    fn test_is_step_installed_respects_path_env_override() {
        // 実行時と同じ env override で探索しないと、PATH で指定したラッパーを見落とす。
        let service = AiService::new();
        let dir = tempfile::tempdir().unwrap();
        let bin_path = dir.path().join("git-sc-test-provider");
        std::fs::write(&bin_path, "#!/bin/sh\nexit 0\n").unwrap();

        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&bin_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin_path, perms).unwrap();

        let mut step = ProviderStep::from_provider("codex");
        step.command = Some(vec!["git-sc-test-provider".to_string()]);
        step.env.insert(
            "PATH".to_string(),
            dir.path().to_string_lossy().into_owned(),
        );

        assert!(service.is_step_installed(&step, &AiProvider::Codex));
    }

    #[cfg(not(windows))]
    #[test]
    fn test_is_binary_available_absolute_path() {
        use std::collections::BTreeMap;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let bin_path = dir.path().join("wrapper.sh");
        std::fs::write(&bin_path, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&bin_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin_path, perms).unwrap();

        let env = BTreeMap::new();
        // 絶対パスの実行可能ファイルは PATH に依存せず検出できる
        let bin = bin_path.to_string_lossy();
        assert!(AiService::is_binary_available(&bin, &env));

        // 存在しない絶対パスは検出されない
        let missing = dir.path().join("does-not-exist");
        let missing = missing.to_string_lossy();
        assert!(!AiService::is_binary_available(&missing, &env));
    }

    #[cfg(not(windows))]
    #[test]
    fn test_is_binary_available_rejects_non_executable_file() {
        use std::collections::BTreeMap;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let bin_path = dir.path().join("not-exec");
        std::fs::write(&bin_path, "data").unwrap();
        // 実行ビットの無い(0o644)ファイルはバイナリとして扱わない
        let mut perms = std::fs::metadata(&bin_path).unwrap().permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&bin_path, perms).unwrap();

        let env = BTreeMap::new();
        let bin = bin_path.to_string_lossy();
        assert!(!AiService::is_binary_available(&bin, &env));
    }

    #[cfg(not(windows))]
    #[test]
    fn test_is_binary_available_missing_from_path() {
        use std::collections::BTreeMap;

        // PATH を空ディレクトリのみへ制限すれば、存在しないバイナリ名は見つからない
        let dir = tempfile::tempdir().unwrap();
        let mut env = BTreeMap::new();
        env.insert(
            "PATH".to_string(),
            dir.path().to_string_lossy().into_owned(),
        );
        assert!(!AiService::is_binary_available(
            "git-sc-definitely-missing-binary",
            &env
        ));
    }

    #[test]
    fn test_windows_cmd_arg_has_metachar_flags_dangerous_tokens() {
        // cmd.exe メタ文字を含むトークンは危険と判定する(Windows の cmd /C 注入対策)
        for bad in [
            "x&calc", "a|b", "a>f", "a<f", "a^b", "%PATH%", "!x!", "a\"b", "a\rb", "a\nb",
        ] {
            assert!(
                AiService::windows_cmd_arg_has_metachar(bad),
                "メタ文字を含む {bad:?} は危険と判定すべき"
            );
        }
    }

    #[test]
    fn test_windows_cmd_arg_has_metachar_allows_legitimate_tokens() {
        // 通常のモデル名・パス(空白・括弧・ハイフン・コロン・バックスラッシュ)は安全と判定する
        for ok in [
            "gpt-5.6-luna",
            "GPT-OSS 120B (Medium)",
            "Gemini 3.8 Flash (Low)",
            "claude",
            r"C:\tools\codex.cmd",
            "provider:model-name",
            "",
        ] {
            assert!(
                !AiService::windows_cmd_arg_has_metachar(ok),
                "正規トークン {ok:?} は安全と判定すべき"
            );
        }
    }

    #[test]
    fn test_resolve_model_prefers_step_then_config() {
        // step.model(非空) > [models].<provider> の優先順位
        let service = AiService::new();
        let mut step = ProviderStep::from_provider("codex");
        step.model = Some("step-model".to_string());
        assert_eq!(
            service.resolve_model(&AiProvider::Codex, &step),
            "step-model"
        );

        // step.model 未指定なら [models].codex(=デフォルト)を使う
        let empty = ProviderStep::from_provider("codex");
        assert_eq!(
            service.resolve_model(&AiProvider::Codex, &empty),
            service.models.codex
        );
    }

    #[test]
    fn test_step_label_includes_model_and_account() {
        // ログラベルに model とアカウント(env 由来)が出る
        let mut step = ProviderStep::from_provider("codex");
        step.model = Some("gpt-5.6-luna".to_string());
        step.env
            .insert("CODEX_HOME".to_string(), "/home/u/.codex-work".to_string());
        let label = AiService::step_label(&AiProvider::Codex, &step, "gpt-5.6-luna");
        assert!(label.contains("gpt-5.6-luna"), "label: {label}");
        assert!(label.contains(".codex-work"), "label: {label}");
    }

    #[test]
    fn test_step_debug_label_distinguishes_ai_usage_group() {
        // 同一 profile の 2 step (Antigravity のモデル系統別プール) を debug 出力で
        // 見分けられること。group が出ないと 2 行が同一ラベルになり判定を追えない。
        let mut gemini = ProviderStep::from_provider("antigravity");
        gemini.ai_usage_profile = Some("Antigravity".to_string());
        gemini.ai_usage_group = Some("Gemini".to_string());
        let label = AiService::step_debug_label(&gemini);
        assert!(label.contains("profile=Antigravity"), "label: {label}");
        assert!(label.contains("group=Gemini"), "label: {label}");

        // group 未指定なら従来どおり profile / env のみ
        let mut plain = ProviderStep::from_provider("codex");
        plain
            .env
            .insert("CODEX_HOME".to_string(), "/home/u/.codex-work".to_string());
        let label = AiService::step_debug_label(&plain);
        assert_eq!(label, "codex(env=.codex-work)");
    }

    // ============================================================
    // ai-usage 全 step 除外時の gate 挙動テスト
    // ============================================================

    /// used_percent を weekly に載せた擬似アカウントを作る。
    fn make_over_threshold_account(profile: &str, provider: &str, used: f64) -> AiUsageAccount {
        AiUsageAccount {
            profile: profile.to_string(),
            provider: provider.to_string(),
            group_label: None,
            ok: true,
            weekly: Some(UsageWindowData {
                used_percent: Some(used),
            }),
            five_hour: Some(UsageWindowData {
                used_percent: Some(used),
            }),
            error: None,
        }
    }

    #[test]
    fn test_filter_all_over_threshold_sets_gate_blocked() {
        // snapshot 上、全 provider が閾値超過。gate_blocked = true が立つ。
        let steps = vec![
            ProviderStep::from_provider("codex"),
            ProviderStep::from_provider("claude"),
        ];
        let snapshot = AiUsageSnapshot::from_accounts(vec![
            make_over_threshold_account("Work", "codex", 99.0),
            make_over_threshold_account("Work", "claude", 99.0),
        ]);
        let cfg = AiUsageConfig {
            enabled: true,
            threshold_percent: 95.0,
            ..AiUsageConfig::default()
        };
        let (kept, notes, gate_blocked) =
            AiService::apply_ai_usage_filter_with_snapshot(steps, &cfg, &snapshot, Vec::new());
        assert!(kept.is_empty(), "全 step が除外されるはず");
        assert!(gate_blocked, "gate_blocked が立つはず");
        assert!(
            notes.iter().any(|n| n.contains("aborting")),
            "abort 通知が notes に含まれるはず: {notes:?}"
        );
    }

    #[test]
    fn test_filter_partial_over_threshold_keeps_survivors() {
        // 一部だけ閾値超過。残った step があれば gate_blocked は立たない。
        let steps = vec![
            ProviderStep::from_provider("codex"),
            ProviderStep::from_provider("claude"),
        ];
        let snapshot = AiUsageSnapshot::from_accounts(vec![
            make_over_threshold_account("Work", "codex", 99.0),
            make_over_threshold_account("Work", "claude", 10.0),
        ]);
        let cfg = AiUsageConfig {
            enabled: true,
            threshold_percent: 95.0,
            ..AiUsageConfig::default()
        };
        let (kept, _notes, gate_blocked) =
            AiService::apply_ai_usage_filter_with_snapshot(steps, &cfg, &snapshot, Vec::new());
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].provider, "claude");
        assert!(
            !gate_blocked,
            "残った step があるなら gate_blocked は false"
        );
    }

    #[test]
    fn test_filter_empty_input_does_not_set_gate_blocked() {
        // 入力 step が 0 件 → ai-usage は何も除外していないので gate_blocked は false。
        // (from_config はここでデフォルト chain にフォールバックできるようにする)
        let snapshot = AiUsageSnapshot::from_accounts(vec![]);
        let cfg = AiUsageConfig {
            enabled: true,
            ..AiUsageConfig::default()
        };
        let (kept, _notes, gate_blocked) =
            AiService::apply_ai_usage_filter_with_snapshot(Vec::new(), &cfg, &snapshot, Vec::new());
        assert!(kept.is_empty());
        assert!(!gate_blocked, "入力が空 → gate_blocked は立たない");
    }

    #[test]
    fn test_verify_installation_returns_ai_usage_error_when_gate_blocked() {
        // gate_blocked = true の AiService は verify_installation で AiUsageError を返す。
        let mut service = AiService::new();
        service.ai_usage_gate_blocked = true;
        service.steps = Vec::new();
        let err = service
            .verify_installation()
            .expect_err("gate_blocked のとき Err を返すはず");
        assert!(
            matches!(err, AppError::AiUsageError(_)),
            "AiUsageError を返すはず: {err:?}"
        );
    }

    #[test]
    fn test_from_config_all_over_threshold_does_not_fallback_to_default_chain() {
        // ai-usage フィルタが全 step を除外したときに default_steps へ戻さないことを
        // apply_ai_usage_filter_with_snapshot 経由で疑似的に検証する。
        // (from_config は外部プロセスを叩くため直接テストしない)
        let steps = vec![
            ProviderStep::from_provider("codex"),
            ProviderStep::from_provider("claude"),
        ];
        let snapshot = AiUsageSnapshot::from_accounts(vec![
            make_over_threshold_account("Work", "codex", 100.0),
            make_over_threshold_account("Work", "claude", 100.0),
        ]);
        let cfg = AiUsageConfig {
            enabled: true,
            threshold_percent: 95.0,
            ..AiUsageConfig::default()
        };
        let (kept, _notes, gate_blocked) =
            AiService::apply_ai_usage_filter_with_snapshot(steps, &cfg, &snapshot, Vec::new());

        // from_config のフォールバック判定を再現する
        let final_steps = if kept.is_empty() && !gate_blocked {
            AiService::default_steps()
        } else {
            kept
        };
        assert!(
            gate_blocked,
            "全 OverThreshold なので gate_blocked が立つはず"
        );
        assert!(
            final_steps.is_empty(),
            "gate_blocked=true のときフォールバックせず空のまま(default_steps に戻さない)"
        );
    }

    /// プロンプト起因の失敗はクールダウンに入れないこと
    ///
    /// Apple Intelligence のコンテキストは実測 4096 トークンしかなく、実リポジトリの
    /// diff では 1 割弱がこれを超える。超過を通常の失敗として扱うと、たまたま大きい
    /// 1 コミットのせいでプロバイダーが 1 時間使えなくなり、そのあとの小さな diff まで
    /// 巻き添えになる。打ち切り応答・空応答をクールダウン対象外にしているのと同じ判断。
    #[test]
    fn test_prompt_errors_do_not_trigger_cooldown() {
        assert!(
            !AiService::should_record_failure(&AppError::AiProviderInputError(
                "context size exceeded".to_string()
            )),
            "プロンプト起因の失敗はクールダウンに入れない"
        );
        assert!(
            AiService::should_record_failure(&AppError::AiProviderError(
                "CLI not responding".to_string()
            )),
            "プロバイダー側の失敗は従来どおりクールダウンに入れる"
        );
        assert!(
            AiService::should_record_failure(&AppError::NoAiProviderInstalled),
            "その他のエラーも従来どおりクールダウンに入れる"
        );
    }

    /// 起動の失敗は、差分が大きすぎたときだけクールダウンに入れないこと
    ///
    /// Linux は引数 1 つの上限が 128 KiB で、事前の検査 (512 KiB) を通る大きさでも
    /// 起動時に E2BIG になる。
    #[rstest]
    #[case(
        AiProvider::Antigravity,
        std::io::ErrorKind::ArgumentListTooLong,
        false,
        "exceeds the OS length limit"
    )]
    // ほかの CLI は差分を引数に載せないので、原因は設定した引数や環境変数の側にある
    #[case(
        AiProvider::Codex,
        std::io::ErrorKind::ArgumentListTooLong,
        true,
        "argument list too long"
    )]
    #[case(
        AiProvider::Antigravity,
        std::io::ErrorKind::NotFound,
        true,
        "Antigravity CLI not found"
    )]
    fn test_spawn_error_cools_down_unless_the_prompt_is_too_long(
        #[case] provider: AiProvider,
        #[case] kind: std::io::ErrorKind,
        #[case] cools_down: bool,
        #[case] expected: &str,
    ) {
        let error = AiService::spawn_error(&provider, &std::io::Error::from(kind));
        assert!(error.to_string().contains(expected), "{error}");
        assert_eq!(
            AiService::should_record_failure(&error),
            cools_down,
            "{error}"
        );
    }

    /// 正常終了した空応答はクールダウンに入れないこと
    ///
    /// 空応答は打ち切り応答と同じく確率的に起き、同じステップを次に呼べば普通に答える。
    /// タグや引用符だけの応答も整形後に空になるので同じ扱いにする。ここでステップを
    /// 1 時間降格させると、健全なプロバイダーが 1 回の外れでチェーンから外れる。
    #[rstest]
    #[case(AiProvider::Claude, "", "")]
    #[case(
        AiProvider::Claude,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"<commit></commit>"}"#,
        ""
    )]
    #[case(AiProvider::Opencode, "\"", "")]
    // stderr にヒントがある空応答(Codex はプロンプトを stderr にエコーする)
    #[case(AiProvider::Codex, "", "Reading prompt from stdin...")]
    fn test_empty_response_does_not_trigger_cooldown(
        #[case] provider: AiProvider,
        #[case] stdout: &str,
        #[case] stderr: &str,
    ) {
        let err = AiService::process_provider_output(&provider, exit_status(true), stdout, stderr)
            .unwrap_err();
        assert!(
            err.to_string().contains("empty response"),
            "stdout: {stdout:?}, err: {err}"
        );
        assert!(
            !AiService::should_record_failure(&err),
            "空応答はクールダウンに入れない: stdout: {stdout:?}, err: {err}"
        );
    }

    /// 異常終了はこれまでどおりクールダウンに入れること(空応答の除外を広げすぎない)
    #[test]
    fn test_failed_exit_still_triggers_cooldown() {
        let err = AiService::process_provider_output(
            &AiProvider::Claude,
            exit_status(false),
            "",
            "Error: authentication required",
        )
        .unwrap_err();
        assert!(AiService::should_record_failure(&err), "err: {err}");
    }
}
