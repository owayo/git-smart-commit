use thiserror::Error;

/// アプリケーションエラーの種類
#[derive(Debug, Error)]
pub enum AppError {
    #[error("Gitリポジトリではありません。Gitリポジトリ内でこのコマンドを実行してください。")]
    NotGitRepository,

    #[error("変更が見つかりません。コミットメッセージを生成するには変更を加えてください。")]
    NoChanges,

    #[error(
        "ステージ済みの変更がありません。'git add'でファイルをステージするか、-aフラグをつけて実行してください。"
    )]
    NoStagedChanges,

    // 既定チェーン(opencode → grok → antigravity → codex → claude)の順に挙げる。
    // Apple Intelligence は配布バイナリでは無効なので案内しない
    #[error(
        "AI CLIがインストールされていません。opencode、grok、agy (Antigravity CLI)、codex、claude のいずれかをインストールしてください。"
    )]
    NoAiProviderInstalled,

    #[error("{0}")]
    AiProviderError(String),

    /// CLI が指定モデルを認識しない場合は、同じプロバイダーでモデルを切り替える。
    #[error("{0}")]
    AiModelUnavailable(String),

    /// プロンプトそのものが原因でプロバイダーが応答できなかった失敗。
    ///
    /// `AiProviderError` と分けているのはクールダウンの扱いが逆になるため。
    /// コンテキスト上限超過・ガードレール拒否のように「この diff だから失敗した」
    /// ものは、プロバイダー自体は健全で次の diff なら成功する。ここで
    /// `record_provider_failure` を呼ぶと、たまたま大きい 1 コミットのせいで
    /// プロバイダーが 1 時間使えなくなる。打ち切り応答や空応答をクールダウンの
    /// 対象外にしている既存の判断と同じ理由で、これも対象外にする。
    ///
    /// このバリアントを構築するのは `ai/apple.rs` だけで、そこは
    /// `all(target_os = "macos", feature = "apple-ai")` でゲートされている
    /// (`ai/mod.rs`)。判定側の `AiService::should_record_failure` は cfg なしで
    /// 参照するためバリアント定義自体はゲートできず、結果として feature を
    /// 外したビルド (Linux CI の `cargo clippy -- -D warnings` が該当) では
    /// 構築側が消えて `dead_code` になる。そこだけ許可する。
    #[cfg_attr(not(all(target_os = "macos", feature = "apple-ai")), allow(dead_code))]
    #[error("{0}")]
    AiProviderInputError(String),

    /// プロバイダーが正常終了しながら、整形後に空になる応答を返した失敗。
    ///
    /// 空応答は打ち切り応答と同じく確率的に起き、同じステップを次に呼べば普通に
    /// 答える。`AiProviderError` と分けているのはクールダウンの対象外にするため
    /// (`AiService::should_record_failure`)。異常終了やエラー出力を伴う失敗は
    /// これまでどおり `AiProviderError` になる。
    #[error("{0}")]
    AiProviderEmptyResponse(String),

    #[error("Gitコマンドが失敗しました: {0}")]
    GitError(String),

    #[error("ユーザーが操作をキャンセルしました")]
    UserCancelled,

    #[error("設定エラー: {0}")]
    ConfigError(String),

    #[error("ベースブランチが見つかりません。--squash <ブランチ名> で指定してください。")]
    NoBaseBranch,

    #[error(
        "squash対象のコミットがありません。現在のブランチにベースからの変更がないか確認してください。"
    )]
    NoCommitsToSquash,

    #[error("ベースブランチ上では squash できません。フィーチャーブランチに切り替えてください。")]
    OnBaseBranch,

    #[error(
        "指定範囲にマージコミットが含まれています。rewordはマージコミットを含む範囲では使用できません。"
    )]
    HasMergeCommits,

    #[error("rebase中にコンフリクトが発生しました。rebaseを中止しました。")]
    RebaseConflict,

    #[error(
        "rebaseが進行中です。'git rebase --continue' または 'git rebase --abort' で解決してから再実行してください。"
    )]
    RebaseInProgress,

    #[error("無効なreword対象です。有効なコミットハッシュを指定してください。")]
    InvalidRewordTarget,

    #[error("無効なコミットハッシュ: {0}")]
    InvalidCommitHash(String),

    #[error(
        "コミット指定が曖昧です: {0}。完全なコミットハッシュまたは refs/ から始まる参照名を指定してください。"
    )]
    AmbiguousCommitHash(String),

    #[error("--generate-for と --{0} は同時に使用できません")]
    ConflictingOptions(String),

    #[error("無効な引数: {0}")]
    InvalidArgument(String),

    /// ai-usage --json 連携の失敗。fatal ではなく fail-open で扱う想定。
    #[error("ai-usage 連携エラー: {0}")]
    AiUsageError(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    // ============================================================
    // AppError メッセージのテスト
    // ============================================================

    #[test]
    fn test_error_not_git_repository() {
        let err = AppError::NotGitRepository;
        assert_eq!(
            err.to_string(),
            "Gitリポジトリではありません。Gitリポジトリ内でこのコマンドを実行してください。"
        );
    }

    #[test]
    fn test_error_no_changes() {
        let err = AppError::NoChanges;
        assert_eq!(
            err.to_string(),
            "変更が見つかりません。コミットメッセージを生成するには変更を加えてください。"
        );
    }

    #[test]
    fn test_error_no_staged_changes() {
        let err = AppError::NoStagedChanges;
        assert_eq!(
            err.to_string(),
            "ステージ済みの変更がありません。'git add'でファイルをステージするか、-aフラグをつけて実行してください。"
        );
    }

    #[test]
    fn test_error_no_ai_provider_installed() {
        let err = AppError::NoAiProviderInstalled;
        assert_eq!(
            err.to_string(),
            "AI CLIがインストールされていません。opencode、grok、agy (Antigravity CLI)、codex、claude のいずれかをインストールしてください。"
        );
    }

    #[test]
    fn test_error_ai_provider_error() {
        let err = AppError::AiProviderError("API rate limit exceeded".to_string());
        assert_eq!(err.to_string(), "API rate limit exceeded");
    }

    #[test]
    fn test_error_git_error() {
        let err = AppError::GitError("fatal: not a git repository".to_string());
        assert_eq!(
            err.to_string(),
            "Gitコマンドが失敗しました: fatal: not a git repository"
        );
    }

    #[test]
    fn test_error_user_cancelled() {
        let err = AppError::UserCancelled;
        assert_eq!(err.to_string(), "ユーザーが操作をキャンセルしました");
    }

    #[test]
    fn test_error_config_error() {
        let err = AppError::ConfigError("Invalid TOML format".to_string());
        assert_eq!(err.to_string(), "設定エラー: Invalid TOML format");
    }

    #[test]
    fn test_error_no_base_branch() {
        let err = AppError::NoBaseBranch;
        assert_eq!(
            err.to_string(),
            "ベースブランチが見つかりません。--squash <ブランチ名> で指定してください。"
        );
    }

    #[test]
    fn test_error_no_commits_to_squash() {
        let err = AppError::NoCommitsToSquash;
        assert_eq!(
            err.to_string(),
            "squash対象のコミットがありません。現在のブランチにベースからの変更がないか確認してください。"
        );
    }

    #[test]
    fn test_error_on_base_branch() {
        let err = AppError::OnBaseBranch;
        assert_eq!(
            err.to_string(),
            "ベースブランチ上では squash できません。フィーチャーブランチに切り替えてください。"
        );
    }

    #[test]
    fn test_error_debug_format() {
        let err = AppError::NoBaseBranch;
        let debug_str = format!("{:?}", err);
        assert!(debug_str.contains("NoBaseBranch"));
    }

    #[test]
    fn test_error_has_merge_commits() {
        let err = AppError::HasMergeCommits;
        assert_eq!(
            err.to_string(),
            "指定範囲にマージコミットが含まれています。rewordはマージコミットを含む範囲では使用できません。"
        );
    }

    #[test]
    fn test_error_rebase_conflict() {
        let err = AppError::RebaseConflict;
        assert_eq!(
            err.to_string(),
            "rebase中にコンフリクトが発生しました。rebaseを中止しました。"
        );
    }

    #[test]
    fn test_error_rebase_in_progress() {
        // 進行中の rebase をユーザー自身が解決できるよう、次に打つコマンドまで示す
        let err = AppError::RebaseInProgress;
        assert_eq!(
            err.to_string(),
            "rebaseが進行中です。'git rebase --continue' または 'git rebase --abort' で解決してから再実行してください。"
        );
    }

    #[test]
    fn test_error_invalid_reword_target() {
        let err = AppError::InvalidRewordTarget;
        assert_eq!(
            err.to_string(),
            "無効なreword対象です。有効なコミットハッシュを指定してください。"
        );
    }

    #[test]
    fn test_error_invalid_commit_hash() {
        let err = AppError::InvalidCommitHash("xyz123".to_string());
        assert_eq!(err.to_string(), "無効なコミットハッシュ: xyz123");
    }

    #[test]
    fn test_error_conflicting_options() {
        let err = AppError::ConflictingOptions("amend".to_string());
        assert_eq!(
            err.to_string(),
            "--generate-for と --amend は同時に使用できません"
        );
    }

    #[test]
    fn test_error_invalid_argument() {
        let err = AppError::InvalidArgument("Unknown provider 'foo'".to_string());
        assert_eq!(err.to_string(), "無効な引数: Unknown provider 'foo'");
    }

    #[test]
    fn test_error_conflicting_options_squash() {
        let err = AppError::ConflictingOptions("squash".to_string());
        assert_eq!(
            err.to_string(),
            "--generate-for と --squash は同時に使用できません"
        );
    }

    #[test]
    fn test_error_conflicting_options_reword() {
        let err = AppError::ConflictingOptions("reword".to_string());
        assert_eq!(
            err.to_string(),
            "--generate-for と --reword は同時に使用できません"
        );
    }
}
