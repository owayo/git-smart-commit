use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use tempfile::TempDir;

// Windows の `dirs::home_dir()` は HOME ではなくユーザーのプロファイル (Known Folder) を返す。
// `.env("HOME", …)` で設定と状態 (`~/.config/git-sc`) を一時ディレクトリへ逃がすテストは、
// Windows では本物の設定と状態を読み書きしてしまうので `cfg_attr(windows, ignore)` で外している。

/// テスト用ヘルパー: git-sc コマンドを取得
macro_rules! git_sc {
    () => {
        cargo_bin_cmd!("git-sc")
    };
}

#[rstest::rstest]
#[case("openai-api", "OPENAI_API_KEY")]
#[case("claude-api", "ANTHROPIC_API_KEY")]
#[cfg(unix)]
fn api_provider_reports_missing_key(#[case] provider: &str, #[case] key_env: &str) {
    let dir = setup_git_repo_with_commit();
    git_sc!()
        .args(["--generate-for", "HEAD", "--provider", provider])
        .env("HOME", dir.path())
        .env_remove(key_env)
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains(key_env));
}

#[rstest::rstest]
#[case("openai-api", "openai", "OPENAI_API_KEY", "OPENAI_BASE_URL")]
#[case("claude-api", "claude", "ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL")]
#[cfg(unix)]
fn global_api_key_takes_precedence_and_is_not_printed(
    #[case] provider: &str,
    #[case] setting: &str,
    #[case] key_env: &str,
    #[case] base_env: &str,
) {
    let dir = setup_git_repo_with_commit();
    let config_dir = dir.path().join(".config/git-sc");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        format!(
            r#"[api_keys]
{setting} = "fixture-global-key\ninvalid"
"#
        ),
    )
    .unwrap();
    git_sc!()
        .args(["--generate-for", "HEAD", "--provider", provider, "--debug"])
        .env("HOME", dir.path())
        .env(key_env, "fixture-env-key")
        .env_remove(base_env)
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("https_proxy", "http://127.0.0.1:1")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout("")
        .stderr(
            predicate::str::contains("API キーに無効な文字が含まれています")
                .and(predicate::str::contains("fixture-").not()),
        );
}

#[rstest::rstest]
#[case(
    r#"[api_keys]
openai = "fixture-project-key"
"#
)]
#[case(r#"api_keys_file = "fixture-project-key.toml""#)]
#[cfg(unix)]
fn api_key_settings_in_a_project_stop_before_generation(#[case] project_config: &str) {
    let dir = setup_git_repo_with_commit();
    std::fs::write(dir.path().join(".git-sc"), project_config).unwrap();
    git_sc!()
        .args(["--all", "--yes", "--provider", "openai-api"])
        .env("HOME", dir.path())
        .env_remove("OPENAI_API_KEY")
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout("")
        .stderr(
            predicate::str::contains("グローバル設定")
                .and(predicate::str::contains("fixture-project-key").not()),
        );
    let diff = std::process::Command::new("git")
        .args(["diff", "--cached", "--name-only"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(diff.status.success());
    assert!(diff.stdout.is_empty());
}

#[rstest::rstest]
#[case(
    "shared-credentials",
    r#"
export OPENAI_API_KEY = "fixture-file-key\ninvalid" # quoted value
HTTPS_PROXY = "http://127.0.0.1:2"
"#,
    "API キーに無効な文字"
)]
#[case(
    ".env",
    r#"OPENAI_API_KEY="fixture-file-key"#,
    "api_keys_file の .env 構文エラー"
)]
#[cfg(unix)]
fn api_keys_file_is_loaded_from_the_global_config_directory(
    #[case] file_name: &str,
    #[case] contents: &str,
    #[case] error: &str,
) {
    let dir = setup_git_repo_with_commit();
    let config_dir = dir.path().join(".config/git-sc");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        format!(r#"api_keys_file = "{file_name}""#),
    )
    .unwrap();
    std::fs::write(config_dir.join(file_name), contents).unwrap();

    git_sc!()
        .args([
            "--generate-for",
            "HEAD",
            "--provider",
            "openai-api",
            "--debug",
        ])
        .env("HOME", dir.path())
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("https_proxy", "http://127.0.0.1:1")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout("")
        .stderr(
            predicate::str::contains(error).and(predicate::str::contains("fixture-file-key").not()),
        );
}

#[rstest::rstest]
#[case("openai-api", "OPENAI_API_KEY", "OPENAI_BASE_URL")]
#[case("claude-api", "ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL")]
#[cfg(unix)]
fn api_provider_refuses_to_send_a_gateway_key_to_the_official_endpoint(
    #[case] provider: &str,
    #[case] key_env: &str,
    #[case] base_url_env: &str,
) {
    let dir = setup_git_repo_with_commit();
    git_sc!()
        .args(["--generate-for", "HEAD", "--provider", provider, "--debug"])
        .env("HOME", dir.path())
        .env(key_env, "fixture-gateway-key")
        .env(base_url_env, "https://gateway.example.com")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout("")
        .stderr(
            predicate::str::contains(base_url_env)
                .and(predicate::str::contains("fixture-gateway-key").not())
                .and(predicate::str::contains("gateway.example.com").not()),
        );
}

#[cfg(unix)]
#[rstest::rstest]
#[case(r#"prefix_type = "conventional""#, 1)]
#[case(r#"prefix_type = "plain""#, 0)]
#[case("", 0)]
fn api_chain_uses_the_next_provider_after_missing_and_invalid_keys(
    #[case] prefix_config: &str,
    #[case] json_prompts: usize,
) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(
        dir.path().join(".git-sc"),
        format!(
            r#"providers = ["openai-api", "claude-api", "opencode"]
{prefix_config}"#
        ),
    )
    .unwrap();
    git_sc!()
        .args(["--generate-for", "HEAD", "--debug"])
        .env("HOME", dir.path())
        .env("PATH", path)
        .env_remove("OPENAI_API_KEY")
        .env("ANTHROPIC_API_KEY", "fixture-key\ninvalid")
        .env_remove("ANTHROPIC_BASE_URL")
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout("feat: quiet integration test\n")
        .stderr(
            predicate::str::contains("POST https://api.anthropic.com/v1/messages")
                .and(
                    predicate::str::contains("Generate one Conventional Commit as JSON")
                        .count(json_prompts),
                )
                .and(predicate::str::contains("wrapped in <commit></commit> tags").count(1))
                .and(predicate::str::contains("fixture-key").not()),
        );
}

#[rstest::rstest]
#[case("", "refused", 2, true)]
#[case("", "still-refused", 2, false)]
#[case("", "authentication", 1, false)]
#[case("", "partial", 1, false)]
#[case(", \"--server\", \"http://127.0.0.1:1234\"", "refused", 1, false)]
#[case(", \"--attach=http://127.0.0.1:1234\"", "refused", 1, false)]
#[case(", \"--standalone\"", "still-refused", 1, false)]
#[cfg(unix)]
fn test_opencode_retries_shared_service_refusal_once(
    #[case] fixed_args: &str,
    #[case] mode: &str,
    #[case] attempts: usize,
    #[case] succeeds: bool,
) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(
        dir.path().join(".git-sc"),
        format!(
            "providers = [{{ provider = \"opencode\", command = [\"opencode\"{fixed_args}], \
             model = \"mock/model\", env = {{ MOCK_MODE = \"{mode}\" }} }}]\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("fake-bin/opencode"),
        r#"#!/bin/sh
printf '%s\n' "$*" >> attempts.txt
case "$MOCK_MODE" in
    authentication) echo 'Error: Unauthorized' >&2; exit 1 ;;
    partial) echo 'fix: partial output' ;;
    refused)
        case " $* " in
            *' --standalone '*) echo 'fix: recover OpenCode generation'; exit 0 ;;
        esac
        ;;
esac
printf '\033[91m\033[1mError: \033[0mTransport: ECONNREFUSED: Unable to connect. Is the computer able to access the url?\n' >&2
exit 1
"#,
    )
    .unwrap();

    let result = git_sc!()
        .args(["--generate-for", "HEAD"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert();
    if succeeds {
        result
            .success()
            .stdout("fix: recover OpenCode generation\n");
    } else {
        result.failure().stdout("");
    }

    let calls = std::fs::read_to_string(dir.path().join("attempts.txt")).unwrap();
    let calls: Vec<_> = calls.lines().collect();
    assert_eq!(calls.len(), attempts, "{calls:?}");
    if attempts == 2 {
        assert_eq!(calls[1], format!("{} --standalone", calls[0]));
    }
}

/// 構文・型・列挙値のエラーでも、設定値を警告に転載しない。
#[rstest::rstest]
#[case(
    "providers = [{ provider = \"opencode\", env = { API_TOKEN = \"test-only-secret-value\" } }\n"
)]
#[case("nano_buddy = \"test-only-secret-value\"\n")]
#[case("[ai_usage]\nwindow = \"test-only-secret-value\"\n")]
#[cfg(unix)]
fn test_invalid_config_warning_does_not_expose_values(
    #[values(false, true)] global: bool,
    #[case] content: &str,
) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    stage_change(&dir, "# Test\nconfig warning\n");
    let config_path = if global {
        let config_dir = dir.path().join(".config/git-sc");
        std::fs::create_dir_all(&config_dir).unwrap();
        config_dir.join("config.toml")
    } else {
        dir.path().join(".git-sc")
    };
    std::fs::write(&config_path, content).unwrap();

    git_sc!()
        .args(["--quiet", "--dry-run", "--provider", "opencode"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("feat: quiet integration test"))
        .stdout(predicate::str::contains("test-only-secret-value").not())
        .stderr(predicate::str::contains("警告:"))
        .stderr(predicate::str::contains(config_path.to_str().unwrap()))
        .stderr(predicate::str::contains("行 "))
        .stderr(predicate::str::contains("列 "))
        .stderr(predicate::str::contains(if global {
            "デフォルト設定を使用します"
        } else {
            "グローバル設定にフォールバックします"
        }))
        .stderr(predicate::str::contains("test-only-secret-value").not());
}

/// provider の診断行も、ほかのデバッグブロックと同じ出力先へ送る。
#[rstest::rstest]
#[cfg(unix)]
fn test_provider_stderr_debug_follows_selected_stream(
    #[values(false, true)] generate_for: bool,
    #[values(false, true)] quiet: bool,
    #[values(false, true)] debug: bool,
) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(
        dir.path().join("fake-bin/opencode"),
        "#!/bin/sh\necho provider-diagnostic-marker >&2\necho 'feat: quiet integration test'\n",
    )
    .unwrap();
    stage_change(&dir, "# Test\nprovider diagnostics\n");

    let mut cmd = git_sc!();
    cmd.args(["--provider", "opencode"]);
    if generate_for {
        cmd.args(["--generate-for", "HEAD"]);
    } else {
        cmd.arg("--dry-run");
    }
    if quiet {
        cmd.arg("--quiet");
    }
    if debug {
        cmd.arg("--debug");
    }
    let output = cmd
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        stdout.contains("provider-diagnostic-marker"),
        debug && !generate_for
    );
    assert_eq!(
        stderr.contains("provider-diagnostic-marker"),
        debug && generate_for
    );
    if generate_for {
        assert_eq!(stdout, "feat: quiet integration test\n");
    }
}

/// Git のコメント除去設定があっても、生成した件名と本文を全モードで保持する。
#[rstest::rstest]
#[case("commit")]
#[case("amend")]
#[case("reword-head")]
#[case("reword-older")]
#[case("reword-root")]
#[case("squash")]
#[cfg(unix)]
fn test_hash_prefixed_message_survives_strip_cleanup(
    #[case] mode: &str,
    #[values(false, true)] with_body: bool,
) {
    let dir = setup_git_repo_with_commit();
    let base = std::process::Command::new("git")
        .args(["branch", "base"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(base.status.success());
    commit_change(&dir, "second\n", "second commit");
    commit_change(&dir, "third\n", "third commit");
    let path = setup_fake_opencode_path(&dir);
    let response = if with_body {
        "<commit>#123 fix login\n\n# Keep this explanation\n- details</commit>"
    } else {
        "<commit>#123 fix login</commit>"
    };
    std::fs::write(
        dir.path().join("fake-bin/opencode"),
        format!("#!/bin/sh\nprintf '%s\\n' '{response}'\n"),
    )
    .unwrap();
    let config = std::process::Command::new("git")
        .args(["config", "commit.cleanup", "strip"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(config.status.success());
    let mut cmd = git_sc!();
    cmd.args(["--quiet", "--yes", "--provider", "opencode"]);
    let target = match mode {
        "commit" => {
            stage_change(&dir, "fourth\n");
            "HEAD"
        }
        "amend" => {
            cmd.arg("--amend");
            "HEAD"
        }
        "squash" => {
            cmd.args(["--squash", "base"]);
            "HEAD"
        }
        _ => {
            let target = match mode {
                "reword-head" => "HEAD",
                "reword-older" => "HEAD~1",
                "reword-root" => "HEAD~2",
                _ => unreachable!(),
            };
            cmd.args(["--reword", target]);
            target
        }
    };
    if with_body {
        cmd.arg("--body");
    }
    cmd.env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success();

    let output = std::process::Command::new("git")
        .args(["show", "-s", "--format=%B", target, "--"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim_end(),
        if with_body {
            "#123 fix login\n\n# Keep this explanation\n- details"
        } else {
            "#123 fix login"
        }
    );
}

/// 除外対象の数にかかわらず、残った本文だけで予算を分ける。
#[rstest::rstest]
#[case(false)]
#[case(true)]
#[cfg(unix)]
fn test_many_ignored_files_do_not_consume_prompt_body_budget(#[case] large_bodies: bool) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    std::fs::write(dir.path().join(".git-sc-ignore"), "data/\n").unwrap();
    std::fs::create_dir(dir.path().join("data")).unwrap();
    for index in 0..254 {
        std::fs::write(
            dir.path()
                .join(format!("data/record-{index:03}-{}.txt", "x".repeat(60))),
            "hidden-data-value\n",
        )
        .unwrap();
    }
    let count = if large_bodies { 1500 } else { 40 };
    for name in ["first", "second"] {
        std::fs::write(
            dir.path().join(format!("{name}.txt")),
            format!("{name} visible body line\n").repeat(count),
        )
        .unwrap();
    }
    let staged = std::process::Command::new("git")
        .args(["add", "data", "first.txt", "second.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(staged.status.success());
    let output = git_sc!()
        .args(["--dry-run", "--debug", "-p", "opencode"])
        .env("PATH", &path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8(output).unwrap();
    let changes = output.split_once("<changes>\n").unwrap().1;
    let changes = changes.split_once("\n</changes>").unwrap().0;
    let (_, body) = changes
        .split_once("body budget 10000 characters]\n\n")
        .unwrap();
    assert_eq!(changes.matches("[File] ").count(), 256);
    assert_eq!(
        changes
            .matches("[content omitted by .git-sc-ignore]")
            .count(),
        254
    );
    assert!(!changes.contains("hidden-data-value"));
    assert!(!body.contains("data/record-"));
    assert!(body.chars().count() <= 10000);
    for name in ["first", "second"] {
        let line = format!("+{name} visible body line");
        let actual = body.lines().filter(|candidate| *candidate == line).count();
        if large_bodies {
            assert!(actual > 0 && actual < count, "{name}: {actual}");
        } else {
            assert_eq!(actual, count, "{name}");
        }
    }
    assert_eq!(
        changes.matches("[body truncated]").count(),
        if large_bodies { 2 } else { 0 }
    );
}

/// 大きな先頭ファイルが後続ファイルを隠さず、実際に送るプロンプトに全体像を残す。
#[test]
#[cfg(unix)]
fn test_large_diff_prompt_keeps_every_file_and_raw_line_counts() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    let config_dir = dir.path().join(".config/git-sc");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "[dev_log]\nenabled = true\ncontent = \"metadata\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    std::fs::write(dir.path().join(".git-sc-ignore"), "private.txt\n").unwrap();
    for (name, content) in [
        ("A-large.md", format!("{}\n", "説明".repeat(6000))),
        (
            "Cargo.lock",
            "hidden-lock-value\nsecond lock line\n".to_string(),
        ),
        (
            "Z-last.txt",
            "last file first line\nlast file second line\n".to_string(),
        ),
        ("private.txt", "hidden-private-value\n".to_string()),
        ("image.bin", "\0hidden-binary-value\n".to_string()),
    ] {
        std::fs::write(dir.path().join(name), content).unwrap();
    }
    let staged = std::process::Command::new("git")
        .args([
            "add",
            "A-large.md",
            "Cargo.lock",
            "Z-last.txt",
            "private.txt",
            "image.bin",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(staged.status.success());
    let output = git_sc!()
        .args(["--dry-run", "--debug", "-p", "opencode"])
        .env("PATH", &path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let prompt = String::from_utf8(output).unwrap();
    for summary in [
        "A-large.md | +1 -0",
        "Cargo.lock | +2 -0",
        "Z-last.txt | +2 -0",
        "private.txt | +1 -0",
        "image.bin | binary",
    ] {
        assert!(prompt.contains(summary), "missing {summary}: {prompt}");
    }
    assert!(prompt.contains("last file second line"));
    assert!(prompt.contains("file bodies omitted or truncated"));
    for hidden in [
        "hidden-lock-value",
        "hidden-private-value",
        "hidden-binary-value",
    ] {
        assert!(!prompt.contains(hidden));
    }
    let records = std::fs::read_dir(config_dir.join("logs"))
        .unwrap()
        .filter(|date| date.as_ref().unwrap().path().is_dir())
        .flat_map(|date| std::fs::read_dir(date.unwrap().path()).unwrap())
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "json")
        })
        .map(|entry| {
            serde_json::from_slice::<serde_json::Value>(
                &std::fs::read(entry.unwrap().path()).unwrap(),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["input"]["files_changed"], 5);
}

/// 複数コミットの結合時にも各コミットの後方にあるファイル一覧を失わない。
#[test]
#[cfg(unix)]
fn test_generate_for_large_commits_keeps_all_file_overviews() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    let mut hashes = Vec::new();
    for index in 0..2 {
        let large = format!("A-large-{index}.txt");
        let last = format!("Z-last-{index}.txt");
        std::fs::write(dir.path().join(&large), "large line\n".repeat(1500)).unwrap();
        std::fs::write(dir.path().join(&last), "tail change\n").unwrap();
        for args in [
            vec!["add", &large, &last],
            vec!["commit", "-m", "add sample files"],
        ] {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(output.status.success());
        }
        hashes.push(head_hash(&dir));
    }
    let output = git_sc!()
        .args([
            "--debug",
            "-p",
            "opencode",
            "--generate-for",
            &hashes[0],
            &hashes[1],
        ])
        .env("PATH", &path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let prompt = String::from_utf8(output).unwrap();
    for index in 0..2 {
        assert!(prompt.contains(&format!("A-large-{index}.txt | +1500 -0")));
        assert!(prompt.contains(&format!("Z-last-{index}.txt | +1 -0")));
    }
}

/// インデントだけの変更も全モードで生成対象にし、他の差分との混在時も隠さない。
#[test]
#[cfg(unix)]
fn test_whitespace_changes_are_visible_and_committable_in_all_modes() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    commit_change(&dir, "if ready:\n    run()\nfinish()\n", "initial layout");
    let base = head_hash(&dir);
    stage_change(&dir, "if ready:\n    run()\n    finish() \n");

    let check_prompt = |mode: &[&str]| {
        git_sc!()
            .args(["--dry-run", "--debug", "-p", "opencode"])
            .args(mode)
            .env("PATH", &path)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .current_dir(dir.path())
            .assert()
            .success()
            .stdout(predicate::str::contains("+    finish() "));
    };
    check_prompt(&[]);
    // 内容の変更が別ファイルにあっても、インデントの差分を省略しない。
    std::fs::write(dir.path().join("other.txt"), "visible change\n").unwrap();
    let staged = std::process::Command::new("git")
        .args(["add", "other.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(staged.status.success());
    check_prompt(&[]);
    let unstaged = std::process::Command::new("git")
        .args(["reset", "HEAD", "--", "other.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(unstaged.status.success());

    git_sc!()
        .args(["--quiet", "--yes", "-p", "opencode"])
        .env("PATH", &path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("Committed"));
    let clean_index = std::process::Command::new("git")
        .args(["diff", "--cached", "--quiet"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(clean_index.success());
    check_prompt(&["--amend"]);
    check_prompt(&["--reword", "HEAD"]);
    check_prompt(&["--squash", &base]);

    // generate-for はデバッグ出力を stderr に出す。
    git_sc!()
        .args(["--debug", "--generate-for", "HEAD", "-p", "opencode"])
        .env("PATH", &path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stderr(predicate::str::contains("+    finish() "));
}

/// 各モードの結末(dry-run・確認の拒否・成功)は、モードごとの文言で知らせる。
///
/// `--quiet` での成功時の 1 語(`Committed` / `Amended` / `Reworded` / `Squashed` / `Pushed`)は
/// フックやスクリプトが読むので文言ごと固定する。確認を拒否したら失敗で終わり、履歴は動かさない。
#[test]
#[cfg(unix)]
fn test_each_mode_reports_outcome_in_its_own_wording() {
    let dir = setup_git_repo_with_commit();
    let remote = TempDir::new().unwrap();
    let path = setup_fake_opencode_path(&dir);
    // 利用者のグローバル設定(フックや署名)に左右されないよう HOME を差し替えて実行する
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let run = |args: &[&str], stdin: &str| {
        git_sc!()
            .args(args)
            .env("PATH", &path)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .current_dir(dir.path())
            .write_stdin(stdin.to_string())
            .assert()
    };
    let set_auto_push = |enabled: bool| {
        std::fs::write(
            dir.path().join(".git-sc"),
            format!("providers = [\"opencode\"]\nauto_push = {enabled}\n"),
        )
        .unwrap();
    };

    let base_branch = git(&["branch", "--show-current"]);
    git(&["checkout", "-q", "-b", "feature"]);
    commit_change(&dir, "second\n", "second commit");
    // auto-push の確認用に、ローカルの bare リポジトリを upstream にしておく
    let remote_path = remote.path().to_str().unwrap();
    git(&["init", "-q", "--bare", remote_path]);
    git(&["remote", "add", "origin", remote_path]);
    git(&["push", "-q", "-u", "origin", "feature"]);
    set_auto_push(false);

    // 通常のコミット
    stage_change(&dir, "third\n");
    run(&["--dry-run"], "")
        .success()
        .stdout(predicate::str::contains(
            "Dry run mode - no commit was made.",
        ));
    let head = head_hash(&dir);
    run(&[], "n\n")
        .failure()
        .stdout(predicate::str::contains("Commit cancelled."));
    assert_eq!(head_hash(&dir), head);
    run(&["--yes"], "")
        .success()
        .stdout(predicate::str::contains("✓ Commit created successfully!"));
    stage_change(&dir, "fourth\n");
    set_auto_push(true);
    run(&["--quiet", "--yes"], "")
        .success()
        .stdout(predicate::str::ends_with("\nCommitted\nPushed\n"));
    assert_eq!(git(&["rev-parse", "origin/feature"]), head_hash(&dir));
    set_auto_push(false);

    // 直前のコミットを更新する経路を確認する。
    run(&["--amend", "--dry-run"], "")
        .success()
        .stdout(predicate::str::contains(
            "Dry run mode - commit was not amended.",
        ));
    let head = head_hash(&dir);
    run(&["--amend"], "n\n")
        .failure()
        .stdout(predicate::str::contains("Amend cancelled."));
    assert_eq!(head_hash(&dir), head);
    run(&["--amend", "--yes"], "")
        .success()
        .stdout(predicate::str::contains("✓ Commit amended successfully!"));
    run(&["--amend", "--quiet", "--yes"], "")
        .success()
        .stdout(predicate::str::ends_with("\nAmended\n"));

    // reword(成功時は force push が要りうることも知らせる。--quiet では出さない)
    run(&["--reword", "HEAD~1", "--dry-run"], "")
        .success()
        .stdout(predicate::str::contains(
            "Dry run mode - commit was not reworded.",
        ));
    let head = head_hash(&dir);
    run(&["--reword", "HEAD~1"], "n\n")
        .failure()
        .stdout(predicate::str::contains("Reword cancelled."));
    assert_eq!(head_hash(&dir), head);
    run(&["--reword", "HEAD~1", "--yes"], "")
        .success()
        .stdout(predicate::str::contains("reworded successfully!"))
        .stdout(predicate::str::contains("Note: You may need to force push"));
    run(&["--reword", "HEAD~1", "--quiet", "--yes"], "")
        .success()
        .stdout(predicate::str::ends_with("\nReworded\n"));

    // squash(ベースからのコミットは second・third・fourth の 3 つ)
    run(&["--squash", &base_branch, "--dry-run"], "")
        .success()
        .stdout(predicate::str::contains(
            "Dry run mode - no squash was performed.",
        ));
    let head = head_hash(&dir);
    run(&["--squash", &base_branch], "n\n")
        .failure()
        .stdout(predicate::str::contains("Squash cancelled."));
    assert_eq!(head_hash(&dir), head);
    run(&["--squash", &base_branch, "--yes"], "")
        .success()
        .stdout(predicate::str::contains(
            "✓ 3 commits squashed successfully!",
        ));
    run(&["--squash", &base_branch, "--quiet", "--yes"], "")
        .success()
        .stdout(predicate::str::ends_with("\nSquashed\n"));
}

/// 状態ファイル(`~/.config/git-sc/.providers-state`)を読む。無ければ空文字列。
#[cfg(unix)]
fn read_provider_state(home: &std::path::Path) -> String {
    std::fs::read_to_string(home.join(".config/git-sc/.providers-state")).unwrap_or_default()
}

#[cfg(unix)]
#[rstest::rstest]
#[case("テスト: 境界値を追加", false)]
#[case("境界値を追加", false)]
#[case("境界値を追加", true)]
fn test_conventional_prefix_retries_before_fallback(#[case] reply: &str, #[case] corrected: bool) {
    let dir = setup_git_repo_with_commit();
    let config_dir = enable_dev_log_with_opencode(dir.path());
    std::fs::write(
        dir.path().join(".git-sc"),
        r#"prefix_type = "conventional"
providers = [
    { provider = "claude", command = ["sh", "reply.sh", "first"] },
    { provider = "claude", command = ["sh", "reply.sh", "fallback"] },
]"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("reply.sh"),
        r#"if [ "$1" = fallback ]; then
    cat >fallback.txt
    reply="feat: fallback"
elif [ -f first.txt ]; then
    cat >retry.txt
    reply="$RETRY_REPLY"
else
    cat >first.txt
    reply="$REPLY"
fi
printf '{"type":"result","subtype":"success","is_error":false,"result":"<commit>%s</commit>"}\n' "$reply"
"#,
    )
    .unwrap();

    let valid = "test: 境界値を追加";
    let expected = if corrected { valid } else { "feat: fallback" };
    git_sc!()
        .args(["--generate-for", "HEAD", "--lang", "Japanese"])
        .env("REPLY", reply)
        .env("RETRY_REPLY", if corrected { valid } else { reply })
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(format!("{expected}\n"));

    let read_prompt = |file| std::fs::read_to_string(dir.path().join(file)).unwrap();
    let first = read_prompt("first.txt");
    let retry = read_prompt("retry.txt");
    let correction = retry.strip_prefix(&first).unwrap();
    assert!(correction.contains("missing a valid English type"));
    assert!(correction.contains("Japanese"));
    assert!(!first.contains("previous subject"));
    assert!(!correction.contains(reply));
    if !corrected {
        assert_eq!(read_prompt("fallback.txt"), first);
    }

    let record = read_single_dev_log(&config_dir);
    let attempts = record["attempts"].as_array().unwrap();
    let rejected = if corrected { 1 } else { 2 };
    assert_eq!(attempts.len(), rejected + 1);
    for (attempt, decision) in attempts[..rejected].iter().zip(["retry", "fallback"]) {
        assert_eq!(attempt["decision"], decision);
        assert_eq!(attempt["findings"], serde_json::json!(["missing-prefix"]));
    }
    assert_eq!(attempts[rejected]["decision"], "accepted");
}

#[rstest::rstest]
#[case("変更を確認\nこのまま進めます", false, "multiline")]
#[case("fix: 入力を確認。", true, "punctuation")]
#[case("入力を確認しました", false, "sentence-ending")]
#[case("API Error: request failed", false, "diagnostic")]
#[case("**変更点**", false, "markdown")]
#[case("- 入力を確認", true, "markdown")]
#[cfg(unix)]
fn test_invalid_provider_message_falls_back(
    #[case] reply: &str,
    #[case] with_body: bool,
    #[case] finding: &str,
) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    let config_dir = enable_dev_log_with_opencode(dir.path());
    std::fs::write(
        dir.path().join(".git-sc"),
        r#"providers = ["claude", "opencode"]"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("fake-bin/claude"),
        r#"#!/bin/sh
cat >/dev/null
printf '%s\n' "$@" > args.txt
while [ "$#" -gt 1 ]; do
    if [ "$1" = "--settings" ]; then cp "$2" observed.json; fi
    shift
done
cat reply.txt
"#,
    )
    .unwrap();
    std::fs::set_permissions(
        dir.path().join("fake-bin/claude"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let result = serde_json::json!([
        {"type": "system", "subtype": "init"},
        {"type": "result", "subtype": "success", "is_error": false, "result": reply},
    ]);
    std::fs::write(dir.path().join("reply.txt"), result.to_string()).unwrap();

    let mut cmd = git_sc!();
    if with_body {
        cmd.arg("--body");
    }
    cmd.args(["--generate-for", "HEAD"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout("feat: quiet integration test\n");

    let record = read_single_dev_log(&config_dir);
    let attempts = record["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["provider"], "claude");
    assert_eq!(attempts[0]["decision"], "fallback");
    assert_eq!(attempts[0]["raw_stdout"], reply);
    assert_eq!(attempts[0]["findings"], serde_json::json!([finding]));
    assert_eq!(attempts[1]["provider"], "opencode");
    assert_eq!(attempts[1]["decision"], "accepted");
    let settings: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("observed.json")).unwrap()).unwrap();
    assert_eq!(settings, serde_json::json!({"disableAllHooks": true}));
    let args = std::fs::read_to_string(dir.path().join("args.txt")).unwrap();
    assert!(args.contains("--max-turns\n1\n--output-format\njson\n"));
}

/// 応答が `<test>…</test>` のように種別の名前のタグで囲まれていたら、種別を件名へ戻す。
///
/// タグを外すだけでは種別が失われる。Conventional Commits を使わない設定では足さない。
#[rstest::rstest]
#[case("conventional", "test: 入力の境界値を確認\n")]
#[case("none", "入力の境界値を確認\n")]
#[cfg(unix)]
fn test_type_used_as_the_tag_becomes_the_prefix(#[case] prefix_type: &str, #[case] message: &str) {
    let dir = setup_git_repo_with_commit();
    let reply = dir.path().join("reply.sh");
    std::fs::write(&reply, "echo '<test>入力の境界値を確認</test>'\n").unwrap();
    std::fs::write(
        dir.path().join(".git-sc"),
        format!(
            "prefix_type = {prefix_type:?}\n\
             providers = [{{ provider = \"opencode\", command = [\"sh\", {reply:?}] }}]\n"
        ),
    )
    .unwrap();

    git_sc!()
        .args(["--generate-for", "HEAD"])
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(message.to_string());
}

#[rstest::rstest]
#[case(r#"{"type":"result","subtype":"success","is_error":true,"result":"API request failed"}"#)]
#[case(r#"{"type":"result","subtype":"error_during_execution","is_error":false,"errors":["Request failed"]}"#)]
#[case("API Error: request failed")]
#[cfg(unix)]
fn test_claude_error_with_zero_exit_cannot_commit(#[case] stdout: &str) {
    let dir = setup_git_repo_with_commit();
    let before = head_hash(&dir);
    stage_change(&dir, "changed\n");
    std::fs::write(
        dir.path().join(".git-sc"),
        r#"providers = [{ provider = "claude", command = ["sh", "reply.sh", "--settings=account.json"] }]"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("reply.sh"),
        "cat >/dev/null\nprintf '%s\\n' \"$@\" > args.txt\ncat reply.txt\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("reply.txt"), stdout).unwrap();
    git_sc!()
        .arg("--yes")
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure();
    assert_eq!(head_hash(&dir), before);
    let args = std::fs::read_to_string(dir.path().join("args.txt")).unwrap();
    assert!(args.lines().any(|arg| arg == "--safe-mode"));
    assert!(args.lines().any(|arg| arg == "--settings=account.json"));
    assert!(!args.lines().any(|arg| arg == "--settings"));
}

/// 正常終了した空応答は 1 回の外れなので、そのステップをクールダウンに入れない。
#[test]
#[cfg(unix)]
fn test_empty_response_does_not_put_step_into_cooldown() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    // 何も出力せずに正常終了する偽 opencode
    std::fs::write(dir.path().join("fake-bin/opencode"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    stage_change(&dir, "# Test\nupdated\n");

    git_sc!()
        .args(["--dry-run"])
        .env("PATH", &path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("empty response"));

    let state = read_provider_state(dir.path());
    assert!(
        !state.contains("opencode"),
        "空応答でクールダウンに入ってはいけない: {state}"
    );
}

/// 状態ファイルは全リポジトリで共有する。クールダウンの短いリポジトリ(0 = 無効)で
/// 失敗したときの掃除が、他のリポジトリがまだ使う記録まで消してはいけない。
#[test]
#[cfg(unix)]
fn test_short_cooldown_in_one_repo_keeps_other_repos_cooldowns() {
    let home = TempDir::new().unwrap();
    let repo_a = setup_git_repo_with_commit();
    let repo_b = setup_git_repo_with_commit();
    let fail = home.path().join("fail.sh");
    std::fs::write(&fail, "#!/bin/sh\necho 'provider failed' >&2\nexit 1\n").unwrap();
    let mut perms = std::fs::metadata(&fail).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fail, perms).unwrap();
    let project_config = |cooldown: u64, name: &str| {
        format!(
            "provider_cooldown_minutes = {cooldown}\n\
             providers = [{{ provider = \"opencode\", command = [\"{}\"], name = \"{name}\" }}]\n",
            fail.display()
        )
    };
    std::fs::write(repo_a.path().join(".git-sc"), project_config(60, "fail-a")).unwrap();
    std::fs::write(repo_b.path().join(".git-sc"), project_config(0, "fail-b")).unwrap();

    for repo in [&repo_a, &repo_b] {
        stage_change(repo, "# Test\nupdated\n");
        git_sc!()
            .args(["--dry-run"])
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path())
            .current_dir(repo.path())
            .assert()
            .failure();
    }

    let state = read_provider_state(home.path());
    assert!(
        state.contains("fail-a"),
        "別リポジトリのクールダウン 0 の掃除で fail-a の記録が消えた: {state}"
    );
}

/// 生成中に履歴が動いたら、相対指定の再解決で別コミットを書き換えず中止する。
#[test]
#[cfg(unix)]
fn test_message_rewrite_aborts_when_head_moves_during_generation() {
    for target in [
        &["--reword", "HEAD"][..],
        &["--reword", "HEAD~1"],
        &["--amend"],
    ] {
        let dir = setup_git_repo_with_commit();
        commit_change(&dir, "second\n", "second commit");
        let path = setup_fake_opencode_path(&dir);
        std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
        std::fs::write(
            dir.path().join("fake-bin/opencode"),
            concat!(
                "#!/bin/sh\nset -eu\n",
                "printf 'unrelated\\n' > \"$TEST_REPO/unrelated.txt\"\n",
                "git -C \"$TEST_REPO\" add unrelated.txt\n",
                "git -C \"$TEST_REPO\" commit -qm 'unrelated work'\n",
                "echo 'fix: generated reword message'\n",
            ),
        )
        .unwrap();

        git_sc!()
            .args(["--quiet", "--yes"])
            .args(target)
            .env("PATH", path)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("TEST_REPO", dir.path())
            .current_dir(dir.path())
            .assert()
            .failure()
            .stderr(predicate::str::contains("HEAD が移動しました"));

        let log = std::process::Command::new("git")
            .args(["log", "--format=%s"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(log.status.success());
        assert_eq!(
            String::from_utf8(log.stdout).unwrap(),
            "unrelated work\nsecond commit\ninitial commit\n",
            "{target:?}: 生成済みメッセージで別のコミットを書き換えてはいけない"
        );
    }
}

/// 初回コミットの生成中に別の端末が一部だけコミットすると、index の木は変わらない。
#[test]
#[cfg(unix)]
fn test_commit_aborts_when_unborn_head_gets_a_commit() {
    let dir = setup_git_repo();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    std::fs::write(dir.path().join("first.txt"), "first\n").unwrap();
    std::fs::write(dir.path().join("staged.txt"), "staged\n").unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["add", "first.txt", "staged.txt"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(
        dir.path().join("fake-bin/opencode"),
        concat!(
            "#!/bin/sh\nset -eu\n",
            "git commit -qm 'concurrent root' -- first.txt\n",
            "echo 'feat: generated message'\n",
        ),
    )
    .unwrap();

    git_sc!()
        .args(["--quiet", "--yes"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("HEAD が移動しました"));

    let log = std::process::Command::new("git")
        .args(["log", "--format=%s"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(log.status.success());
    assert_eq!(log.stdout, b"concurrent root\n");
    let staged = std::process::Command::new("git")
        .args(["diff", "--cached", "--name-only"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(staged.status.success());
    assert_eq!(staged.stdout, b"staged.txt\n");
}

/// 件名が空のコミットで位置がずれても、対象より前の件名をプロンプトに含める。
#[test]
#[cfg(unix)]
fn test_reword_gets_earlier_subject_when_newer_subject_is_empty() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    commit_change(&dir, "second\n", "subject to rewrite");
    assert!(
        std::process::Command::new("git")
            .args([
                "commit",
                "--allow-empty",
                "--allow-empty-message",
                "-qm",
                ""
            ])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );

    git_sc!()
        .args(["--reword", "HEAD~1", "--dry-run", "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("initial commit"));
}

/// amend 対象の件名が空でも、直前のコミットの件名を形式検出に使う。
#[test]
#[cfg(unix)]
fn test_amend_keeps_parent_subject_when_head_subject_is_empty() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    stage_change(&dir, "second\n");
    assert!(
        std::process::Command::new("git")
            .args(["commit", "--allow-empty-message", "-qm", ""])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );

    git_sc!()
        .args(["--amend", "--dry-run", "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("initial commit"));
}

#[test]
#[cfg_attr(windows, ignore)]
fn test_squash_reports_unreadable_index_as_git_error() {
    let dir = setup_git_repo_with_commit();
    assert!(
        std::process::Command::new("git")
            .args(["branch", "base-point"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    commit_change(&dir, "second\n", "second commit");
    let original_head = head_hash(&dir);
    std::fs::write(dir.path().join(".git/index"), b"invalid").unwrap();

    git_sc!()
        .args(["--squash", "base-point", "--yes"])
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("LC_ALL", "C")
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("index"))
        .stderr(predicate::str::contains("staged 変更").not());
    assert_eq!(head_hash(&dir), original_head);
}

/// HEAD が同じでもタグは動くため、対象は生成前にコミット ID へ固定する。
#[test]
#[cfg(unix)]
fn test_reword_keeps_original_target_when_tag_moves_during_generation() {
    let dir = setup_git_repo_with_commit();
    let tagged = std::process::Command::new("git")
        .args(["tag", "reword-target"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(tagged.status.success());
    commit_change(&dir, "second\n", "second commit");
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    std::fs::write(
        dir.path().join("fake-bin/opencode"),
        concat!(
            "#!/bin/sh\nset -eu\n",
            "git -C \"$TEST_REPO\" update-ref refs/tags/reword-target HEAD\n",
            "echo 'fix: generated reword message'\n",
        ),
    )
    .unwrap();

    git_sc!()
        .args(["--quiet", "--reword", "reword-target", "--yes"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("TEST_REPO", dir.path())
        .current_dir(dir.path())
        .assert()
        .success();

    let log = std::process::Command::new("git")
        .args(["log", "--format=%s"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(log.status.success());
    assert_eq!(
        String::from_utf8(log.stdout).unwrap(),
        "second commit\nfix: generated reword message\n"
    );
}

/// 存在するが読めない除外設定を「設定なし」と誤認して差分を送信しない。
#[test]
#[cfg(unix)]
fn test_broken_ignore_symlink_aborts_instead_of_sending_diff() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    std::os::unix::fs::symlink("missing-ignore", dir.path().join(".git-sc-ignore")).unwrap();
    stage_change(&dir, "SENSITIVE_CONTENT_MUST_NOT_REACH_AI\n");

    git_sc!()
        .args(["--dry-run", "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains(".git-sc-ignore"))
        .stdout(predicate::str::contains("SENSITIVE_CONTENT_MUST_NOT_REACH_AI").not());
}

/// Git が出力に足す改行だけを除去し、ルート名自体の空白・改行は維持する。
#[test]
#[cfg(unix)]
fn test_root_with_trailing_whitespace_keeps_config_and_ignore_from_subdirectory() {
    let original = setup_git_repo_with_commit();
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo \n");
    std::fs::rename(original.path(), &repo).unwrap();
    std::fs::create_dir(repo.join("nested")).unwrap();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(
        repo.join(".git-sc"),
        "providers = [\"opencode\"]\nlanguage = \"ROOT_CONFIG_SENTINEL\"\n",
    )
    .unwrap();
    std::fs::write(repo.join(".git-sc-ignore"), "secret.txt\n").unwrap();
    std::fs::write(
        repo.join("secret.txt"),
        "SENSITIVE_CONTENT_MUST_NOT_REACH_AI\n",
    )
    .unwrap();
    std::fs::write(repo.join("public.txt"), "visible change\n").unwrap();
    let staged = std::process::Command::new("git")
        .args(["add", "secret.txt", "public.txt"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(staged.status.success());

    git_sc!()
        .args(["--dry-run", "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(repo.join("nested"))
        .assert()
        .success()
        .stdout(predicate::str::contains("ROOT_CONFIG_SENTINEL"))
        .stdout(predicate::str::contains(
            "[content omitted by .git-sc-ignore]",
        ))
        .stdout(predicate::str::contains("+visible change"))
        .stdout(predicate::str::contains("SENSITIVE_CONTENT_MUST_NOT_REACH_AI").not());
}

#[test]
#[cfg_attr(windows, ignore)]
fn test_debug_output_does_not_expose_provider_env_values() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    let secret = "git-sc-secret-sentinel-42";
    std::fs::write(
        dir.path().join(".git-sc"),
        format!(
            "providers = [{{ provider = \"opencode\", env = {{ TEST_API_TOKEN = \"{secret}\" }} }}]\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.path().join("README.md"), "# Updated\n").unwrap();
    let staged = std::process::Command::new("git")
        .args(["add", "README.md"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(staged.status.success());

    let output = git_sc!()
        .args(["--dry-run", "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .get_output()
        .clone();
    let trace = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(trace.contains("TEST_API_TOKEN"), "{trace}");
    assert!(!trace.contains(secret), "{trace}");
}

#[test]
#[cfg(unix)]
fn test_invalid_utf8_stderr_does_not_hide_provider_error() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(
        dir.path().join("fake-bin/opencode"),
        "#!/bin/sh\nprintf '\\377\\nerror: provider failed\\n' >&2\nprintf 'fix: untrustworthy response\\n'\n",
    )
    .unwrap();
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    std::fs::write(dir.path().join("README.md"), "# Updated\n").unwrap();
    let staged = std::process::Command::new("git")
        .args(["add", "README.md"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(staged.status.success());

    git_sc!()
        .arg("--dry-run")
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("error: provider failed"));
}

#[test]
#[cfg_attr(windows, ignore)]
fn test_lockfile_contents_are_omitted_from_prompts_in_all_modes() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    let base = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(base.status.success());
    let base = String::from_utf8(base.stdout).unwrap();
    std::fs::write(
        dir.path().join("Cargo.lock"),
        "LOCKFILE_CONTENT_MUST_NOT_REACH_AI\n".repeat(1000),
    )
    .unwrap();
    let staged = std::process::Command::new("git")
        .args(["add", "Cargo.lock"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(staged.status.success());

    let check_prompt = |mode: &[&str]| {
        let output = git_sc!()
            .args(["--dry-run", "--debug", "-p", "opencode"])
            .args(mode)
            .env("PATH", &path)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .current_dir(dir.path())
            .assert()
            .success()
            .get_output()
            .clone();
        let trace = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            trace.contains("[Lockfile] added: Cargo.lock"),
            "{mode:?}: {trace}"
        );
        assert!(
            !trace.contains("LOCKFILE_CONTENT_MUST_NOT_REACH_AI"),
            "{mode:?}"
        );
        assert!(!trace.contains("diff truncated"), "{mode:?}");
    };
    check_prompt(&[]);
    let committed = std::process::Command::new("git")
        .args(["commit", "-m", "build: add lockfile"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(committed.status.success());
    check_prompt(&["--amend"]);
    check_prompt(&["--reword", "HEAD"]);
    check_prompt(&["--squash", base.trim()]);
    check_prompt(&["--generate-for", "HEAD"]);
}

#[test]
#[cfg(unix)]
fn test_ignored_only_changes_generate_from_paths_in_all_modes() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(
        dir.path().join("fake-bin/opencode"),
        concat!(
            "#!/bin/sh\n",
            "while [ \"$#\" -gt 0 ]; do\n",
            "  if [ \"$1\" = '-f' ]; then cp \"$2\" \"$PROMPT_CAPTURE\"; break; fi\n",
            "  shift\n",
            "done\n",
            "echo 'docs: update corpus files'\n",
        ),
    )
    .unwrap();
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    std::fs::write(dir.path().join(".git-sc-ignore"), "docs\n").unwrap();
    let base = head_hash(&dir);
    std::fs::create_dir_all(dir.path().join("docs/corpus")).unwrap();
    std::fs::write(
        dir.path().join("docs/corpus/sample.md"),
        "IGNORED_CONTENT_MUST_NOT_REACH_AI\n".repeat(1000),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("docs/corpus/data.lock"),
        "IGNORED_LOCK_CONTENT_MUST_NOT_REACH_AI\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("docs/corpus/image.png"),
        b"\0binary content",
    )
    .unwrap();
    let staged = std::process::Command::new("git")
        .args(["add", "docs"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(staged.status.success());

    let capture = dir.path().join("prompt.txt");
    let check_prompt = |mode: &[&str]| {
        // 各モードで新しく渡されたプロンプトを検証する。
        if capture.exists() {
            std::fs::remove_file(&capture).unwrap();
        }
        git_sc!()
            .args(["--dry-run", "-p", "opencode"])
            .args(mode)
            .env("PATH", &path)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("PROMPT_CAPTURE", &capture)
            .current_dir(dir.path())
            .assert()
            .success()
            .stdout(predicate::str::contains("docs: update corpus files"));
        let prompt = std::fs::read_to_string(&capture).unwrap();
        for file in ["sample.md", "data.lock", "image.png"] {
            let header = format!("diff --git a/docs/corpus/{file} b/docs/corpus/{file}");
            assert!(prompt.contains(&header), "{mode:?}: {prompt}");
        }
        assert_eq!(
            prompt
                .matches("[content omitted by .git-sc-ignore]")
                .count(),
            3
        );
        for omitted in [
            "IGNORED_CONTENT_MUST_NOT_REACH_AI",
            "IGNORED_LOCK_CONTENT_MUST_NOT_REACH_AI",
            "binary content",
            "new file mode",
            "Binary files",
            "[Lockfile]",
            "diff truncated",
        ] {
            assert!(!prompt.contains(omitted), "{mode:?}: {omitted}");
        }
    };
    check_prompt(&[]);
    let committed = std::process::Command::new("git")
        .args(["commit", "-m", "wip"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(committed.status.success());
    let original_head = head_hash(&dir);
    check_prompt(&["--amend"]);
    check_prompt(&["--reword", "HEAD"]);
    check_prompt(&["--squash", &base]);
    check_prompt(&["--generate-for", "HEAD"]);
    assert_eq!(head_hash(&dir), original_head);
}

/// テスト用ヘルパー: 一時的なGitリポジトリを作成
fn setup_git_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    dir
}

/// テスト用ヘルパー: 初期コミットを含むGitリポジトリを作成
fn setup_git_repo_with_commit() -> TempDir {
    let dir = setup_git_repo();
    std::fs::write(dir.path().join("README.md"), "# Test").unwrap();
    std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(dir.path())
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "initial commit"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    dir
}

/// テスト用ヘルパー: フェイク opencode を配置した PATH を作成
fn setup_fake_opencode_path(dir: &TempDir) -> String {
    let bin_dir = dir.path().join("fake-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();

    #[cfg(windows)]
    let script_path = bin_dir.join("opencode.cmd");
    #[cfg(not(windows))]
    let script_path = bin_dir.join("opencode");

    #[cfg(windows)]
    let script_body = "@echo off\r\necho feat: quiet integration test\r\n";
    #[cfg(not(windows))]
    let script_body = "#!/bin/sh\necho \"feat: quiet integration test\"\n";

    std::fs::write(&script_path, script_body).unwrap();

    #[cfg(unix)]
    {
        let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).unwrap();
    }

    let current_path = std::env::var("PATH").unwrap_or_default();
    let separator = if cfg!(windows) { ";" } else { ":" };
    format!("{}{}{}", bin_dir.display(), separator, current_path)
}

/// テスト用ヘルパー: フェイク Codex CLI を配置した PATH を作成
#[cfg(unix)]
fn setup_fake_codex_path(dir: &TempDir) -> String {
    let bin_dir = dir.path().join("fake-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();

    let script_path = bin_dir.join("codex");
    let script_body = r#"#!/bin/sh
out=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "-o" ] || [ "$1" = "--output-last-message" ]; then
    shift
    out="$1"
  fi
  shift || break
done

if [ -z "$out" ]; then
  echo "missing codex output file" >&2
  exit 2
fi

cat >/dev/null
echo "codex"
echo "bad transcript line"
printf '%s\n' "fix: use codex output file" > "$out"
"#;

    std::fs::write(&script_path, script_body).unwrap();

    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();

    let current_path = std::env::var("PATH").unwrap_or_default();
    format!("{}:{}", bin_dir.display(), current_path)
}

fn resolve_real_git_path() -> String {
    #[cfg(windows)]
    let output = std::process::Command::new("where")
        .arg("git")
        .output()
        .unwrap();
    #[cfg(not(windows))]
    let output = std::process::Command::new("which")
        .arg("git")
        .output()
        .unwrap();

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap()
        .trim()
        .to_string()
}

/// テスト用ヘルパー: フェイク opencode とローカライズ済み git ラッパーを配置した PATH を作成
fn setup_fake_opencode_and_localized_git_path(dir: &TempDir) -> String {
    let bin_dir = dir.path().join("fake-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();

    #[cfg(windows)]
    let opencode_path = bin_dir.join("opencode.cmd");
    #[cfg(not(windows))]
    let opencode_path = bin_dir.join("opencode");

    #[cfg(windows)]
    let opencode_body = "@echo off\r\necho feat: quiet integration test\r\n";
    #[cfg(not(windows))]
    let opencode_body = "#!/bin/sh\necho \"feat: quiet integration test\"\n";

    std::fs::write(&opencode_path, opencode_body).unwrap();

    #[cfg(windows)]
    let git_path = bin_dir.join("git.cmd");
    #[cfg(not(windows))]
    let git_path = bin_dir.join("git");

    let real_git = resolve_real_git_path();

    #[cfg(windows)]
    let git_body = format!(
        "@echo off\r\n\
if \"%1\"==\"log\" if \"%2\"==\"--format=%s\" (\r\n\
  >&2 echo fatal: このブランチにはまだコミットがありません\r\n\
  exit /b 128\r\n\
)\r\n\
\"{}\" %*\r\n",
        real_git
    );
    #[cfg(not(windows))]
    let git_body = format!(
        "#!/bin/sh\n\
if [ \"$1\" = \"log\" ] && [ \"$2\" = \"--format=%s\" ]; then\n\
  echo \"fatal: このブランチにはまだコミットがありません\" >&2\n\
  exit 128\n\
fi\n\
exec \"{}\" \"$@\"\n",
        real_git
    );

    std::fs::write(&git_path, git_body).unwrap();

    #[cfg(unix)]
    {
        let mut opencode_perms = std::fs::metadata(&opencode_path).unwrap().permissions();
        opencode_perms.set_mode(0o755);
        std::fs::set_permissions(&opencode_path, opencode_perms).unwrap();

        let mut git_perms = std::fs::metadata(&git_path).unwrap().permissions();
        git_perms.set_mode(0o755);
        std::fs::set_permissions(&git_path, git_perms).unwrap();
    }

    let current_path = std::env::var("PATH").unwrap_or_default();
    let separator = if cfg!(windows) { ";" } else { ":" };
    format!("{}{}{}", bin_dir.display(), separator, current_path)
}

fn stage_change(dir: &TempDir, contents: &str) {
    std::fs::write(dir.path().join("README.md"), contents).unwrap();
    std::process::Command::new("git")
        .args(["add", "README.md"])
        .current_dir(dir.path())
        .output()
        .unwrap();
}

fn commit_change(dir: &TempDir, contents: &str, message: &str) {
    stage_change(dir, contents);
    std::process::Command::new("git")
        .args(["commit", "-m", message])
        .current_dir(dir.path())
        .output()
        .unwrap();
}

fn head_hash(dir: &TempDir) -> String {
    let hash_output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    String::from_utf8_lossy(&hash_output.stdout)
        .trim()
        .to_string()
}

fn setup_git_repo_with_merge_commit() -> (TempDir, String) {
    let dir = setup_git_repo_with_commit();
    let branch_output = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let base_branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();

    std::process::Command::new("git")
        .args(["checkout", "-b", "feature/reword-merge"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    std::fs::write(dir.path().join("feature.txt"), "feature\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "feature.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "feature commit"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    std::process::Command::new("git")
        .args(["checkout", &base_branch])
        .current_dir(dir.path())
        .output()
        .unwrap();
    std::fs::write(dir.path().join("main.txt"), "main\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "main.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "main commit"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    let merge_output = std::process::Command::new("git")
        .args([
            "merge",
            "--no-ff",
            "feature/reword-merge",
            "-m",
            "merge feature",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        merge_output.status.success(),
        "git merge failed: {}",
        String::from_utf8_lossy(&merge_output.stderr)
    );

    let merge_hash = head_hash(&dir);
    (dir, merge_hash)
}

// ============================================================
// --help のテスト
// ============================================================

#[test]
fn test_help_flag() {
    git_sc!()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("AI"));
}

#[test]
fn test_short_help_flag() {
    git_sc!()
        .arg("-h")
        .assert()
        .success()
        .stdout(predicate::str::contains("AI"));
}

// ============================================================
// --version のテスト
// ============================================================

#[test]
fn test_version_flag() {
    git_sc!()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains("git-sc"));
}

#[test]
fn test_short_version_flag() {
    git_sc!()
        .arg("-V")
        .assert()
        .success()
        .stdout(predicate::str::contains("git-sc"));
}

// ============================================================
// init サブコマンドのテスト
// ============================================================

#[test]
fn test_init_help() {
    git_sc!()
        .args(["init", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("設定ファイルを生成"));
}

// ============================================================
// dry-run のテスト（ステージ済み変更がない場合）
// ============================================================

#[test]
fn test_dry_run_no_staged_changes() {
    let dir = setup_git_repo_with_commit();

    git_sc!()
        .arg("--dry-run")
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("ステージ済みの変更がありません"));
}

// ============================================================
// .git-sc-ignore が読めないときは差分を送らず中止する (fail-closed)
// ============================================================

#[test]
fn test_unreadable_ignore_file_aborts_instead_of_sending_diff() {
    // 除外設定が適用できない状態のまま続行すると、除外したかったファイルが
    // そのまま AI プロバイダーへ送られる。CLI の出口でも中止することを固定する。
    let dir = setup_git_repo_with_commit();

    // `.git-sc-ignore` をディレクトリにすると読み取りは必ず失敗する
    // (パーミッション 000 は root 実行だと読めてしまい環境依存になる)。
    std::fs::create_dir(dir.path().join(".git-sc-ignore")).unwrap();

    std::fs::write(dir.path().join("secret.env"), "TOKEN=abc\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "secret.env"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // --dry-run でもコミットは作らないが、差分取得の時点で失敗するべき
    git_sc!()
        .arg("--dry-run")
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains(".git-sc-ignore"));
}

// ============================================================
// rebase 進行中は reword を拒否する
// ============================================================

#[rstest::rstest]
#[case("rebase-apply")]
#[case("rebase-merge")]
fn reword_detects_rebase_in_a_git_dir_with_leading_space(#[case] marker: &str) {
    let dir = setup_git_repo_with_commit();
    let repo = dir.path();
    let git_dir = " git-data";
    std::fs::rename(repo.join(".git"), repo.join(git_dir)).unwrap();
    let marker_path = repo.join(git_dir).join(marker);
    std::fs::create_dir(&marker_path).unwrap();

    // 対象の解決より先に進行中の rebase を検出する。
    git_sc!()
        .args(["--reword", "missing-ref", "--dry-run"])
        .current_dir(repo)
        .env("GIT_DIR", git_dir)
        .env("GIT_WORK_TREE", ".")
        .assert()
        .failure()
        .stderr(predicate::str::contains("rebaseが進行中です"));
    assert!(marker_path.is_dir());
}

#[test]
fn test_reword_refuses_while_another_rebase_is_in_progress() {
    // reword は失敗した rebase を必ず `git rebase --abort` で終わらせるため、
    // ユーザーの rebase の上で起動すると解決作業中の内容を破棄してしまう。
    // また、rebase 中は HEAD が detached なので、素通しすると原因と無関係な
    // InvalidRewordTarget が表示される。CLI の出口で正しい理由が出ることを固定する。
    let dir = setup_git_repo_with_commit();
    let repo = dir.path();

    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap()
    };

    let base_branch = String::from_utf8(git(&["branch", "--show-current"]).stdout)
        .unwrap()
        .trim()
        .to_string();

    // side ブランチと元ブランチで同じ行を書き換え、rebase で必ず衝突させる
    git(&["checkout", "-b", "side"]);
    std::fs::write(repo.join("conflict.txt"), "side\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "side change"]);

    git(&["checkout", &base_branch]);
    std::fs::write(repo.join("conflict.txt"), "main\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "main change"]);

    let target = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_string();

    // ユーザーの rebase を衝突で停止させる
    let rebase = git(&["rebase", "side"]);
    assert!(
        !rebase.status.success(),
        "衝突で停止させたいので rebase は失敗するはず"
    );

    git_sc!()
        .args(["--reword", &target, "--dry-run"])
        .current_dir(repo)
        .assert()
        .failure()
        .stderr(predicate::str::contains("rebaseが進行中です"));

    // ユーザーの rebase が生き残っていることが本題
    let status = git(&["status", "--porcelain=v1", "-b"]);
    let status = String::from_utf8_lossy(&status.stdout);
    assert!(
        status.contains("HEAD (no branch)"),
        "git-sc がユーザーの進行中 rebase を破棄してはいけない: {status}"
    );
}

// ============================================================
// 非Gitリポジトリでの実行テスト
// ============================================================

#[test]
fn test_run_outside_git_repo() {
    let dir = TempDir::new().unwrap();

    // Gitリポジトリ以外で実行すると正常終了（exit 0）
    git_sc!().current_dir(dir.path()).assert().success();
}

// ============================================================
// --all で変更がない場合のテスト
// ============================================================

/// 生成前の失敗が 1 実行 1 ファイルとして残ったことを確かめる
fn read_single_dev_log(config_dir: &std::path::Path) -> serde_json::Value {
    let logs: Vec<_> = std::fs::read_dir(config_dir.join("logs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .flat_map(|day| std::fs::read_dir(day).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    assert_eq!(logs.len(), 1, "失敗した実行のログは 1 件だけ残る");
    serde_json::from_slice(&std::fs::read(&logs[0]).unwrap()).unwrap()
}

/// 開発ログを有効にしたグローバル設定を一時 HOME に置き、その設定ディレクトリを返す
#[cfg(unix)]
fn enable_dev_log_with_opencode(home: &std::path::Path) -> std::path::PathBuf {
    let config_dir = home.join(".config/git-sc");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "nano_buddy = false\nproviders = [\"opencode\"]\n[dev_log]\nenabled = true\n",
    )
    .unwrap();
    config_dir
}

/// 確認を拒否した実行は `declined` として残る(拒否で返るエラーで `failed` に上書きしない)
#[test]
#[cfg(unix)]
fn test_dev_log_records_declined_commit_as_declined() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    let home = TempDir::new().unwrap();
    let config_dir = enable_dev_log_with_opencode(home.path());
    stage_change(&dir, "# Test\nupdated\n");

    git_sc!()
        .env("PATH", &path)
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .current_dir(dir.path())
        .write_stdin("n\n")
        .assert()
        .failure()
        .stdout(predicate::str::contains("Commit cancelled."));

    let record = read_single_dev_log(&config_dir);
    assert_eq!(record["result"]["status"], "declined");
    assert_eq!(record["result"]["message"], "feat: quiet integration test");
    assert!(record["result"].get("error").is_none(), "{record}");
    assert!(record["result"].get("commit_hash").is_none(), "{record}");
}

/// 生成中に staged 変更が消えてコミットを見送った実行は `skipped` として残る
///
/// hook で git-sc が 2 本並走し、片方が先にコミットしたときに通る経路。exit 0 で終わる
/// 正常な見送りなので、エラーの無い `failed` として記録してはいけない。
#[test]
#[cfg(unix)]
fn test_dev_log_records_commit_skipped_after_generation_as_skipped() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(
        dir.path().join("fake-bin/opencode"),
        "#!/bin/sh\ngit -C \"$TEST_REPO\" reset -q\necho 'feat: generated message'\n",
    )
    .unwrap();
    let home = TempDir::new().unwrap();
    let config_dir = enable_dev_log_with_opencode(home.path());
    stage_change(&dir, "# Test\nupdated\n");

    git_sc!()
        .args(["--yes"])
        .env("PATH", &path)
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("TEST_REPO", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("コミットをスキップしました"));

    let record = read_single_dev_log(&config_dir);
    assert_eq!(record["result"]["status"], "skipped");
    assert_eq!(record["result"]["message"], "feat: generated message");
    assert!(record["result"].get("error").is_none(), "{record}");
    assert!(record["result"].get("commit_hash").is_none(), "{record}");
}

/// HEAD 以外を reword したとき、`commit_hash` は書き換えたコミットを指す(HEAD ではない)
#[test]
#[cfg(unix)]
fn test_dev_log_records_reworded_commit_hash_not_head() {
    let dir = setup_git_repo_with_commit();
    commit_change(&dir, "second\n", "second commit");
    commit_change(&dir, "third\n", "third commit");
    let path = setup_fake_opencode_path(&dir);
    let home = TempDir::new().unwrap();
    let config_dir = enable_dev_log_with_opencode(home.path());

    git_sc!()
        .args(["--reword", "HEAD~1", "--yes"])
        .env("PATH", &path)
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .current_dir(dir.path())
        .assert()
        .success();

    let rev_parse = |rev: &str| {
        let output = std::process::Command::new("git")
            .args(["rev-parse", rev])
            .current_dir(dir.path())
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let subject = std::process::Command::new("git")
        .args(["log", "-1", "--format=%s", "HEAD~1"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(subject.stdout).unwrap().trim(),
        "feat: quiet integration test"
    );

    let record = read_single_dev_log(&config_dir);
    assert_eq!(record["result"]["status"], "committed");
    assert_eq!(record["result"]["commit_hash"], rev_parse("HEAD~1"));
    assert_ne!(record["result"]["commit_hash"], rev_parse("HEAD"));
}

/// index.lock による生成前のステージング失敗も、quiet モードでログに残る
#[test]
#[cfg_attr(windows, ignore)]
fn test_dev_log_records_staging_failure_before_generation() {
    let dir = setup_git_repo_with_commit();
    let home = TempDir::new().unwrap();
    let config_dir = home.path().join(".config/git-sc");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "nano_buddy = false\n[dev_log]\nenabled = true\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("README.md"), "# Updated\n").unwrap();
    std::fs::write(dir.path().join(".git/index.lock"), "").unwrap();

    let output = git_sc!()
        .args(["--all", "--yes", "--quiet"])
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("index.lock"))
        .get_output()
        .clone();
    assert!(output.stdout.is_empty());

    let record = read_single_dev_log(&config_dir);
    assert_eq!(record["result"]["status"], "failed");
    assert_eq!(
        record["result"]["error"].as_str().unwrap(),
        String::from_utf8(output.stderr)
            .unwrap()
            .trim()
            .strip_prefix("Error: ")
            .unwrap()
    );
    assert_eq!(record.get("prompt"), Some(&serde_json::Value::Null));
    assert!(record["attempts"].as_array().unwrap().is_empty());
    assert_eq!(record["invocation"]["mode"], "commit");
    assert_eq!(record["invocation"]["quiet"], true);
    assert_eq!(record["invocation"]["stage_all"], true);
    assert_eq!(record["invocation"]["auto_confirm"], true);
}

#[test]
#[cfg_attr(windows, ignore)]
fn test_dev_log_records_git_verification_failure_but_skips_non_repository() {
    let dir = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let config_dir = home.path().join(".config/git-sc");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "nano_buddy = false\n[dev_log]\nenabled = true\n",
    )
    .unwrap();

    // リポジトリ外での実行は exit 0 の通常スキップなので記録しない。
    git_sc!()
        .arg("--quiet")
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .current_dir(dir.path())
        .assert()
        .success();
    assert!(!config_dir.join("logs").exists());

    // Git 自体を起動できないエラーは、検証段階でも記録する。
    let empty_path = TempDir::new().unwrap();
    git_sc!()
        .arg("--quiet")
        .env("PATH", empty_path.path())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .current_dir(dir.path())
        .assert()
        .failure();
    let record = read_single_dev_log(&config_dir);
    assert_eq!(record["result"]["status"], "failed");
    assert!(!record["result"]["error"].as_str().unwrap().is_empty());
    assert_eq!(record.get("prompt"), Some(&serde_json::Value::Null));
    assert!(record["attempts"].as_array().unwrap().is_empty());
    assert_eq!(record["invocation"]["mode"], "commit");
    assert_eq!(record["invocation"]["quiet"], true);
}

#[test]
fn test_stage_all_no_changes() {
    let dir = setup_git_repo_with_commit();

    git_sc!()
        .args(["--all", "--dry-run"])
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("変更がありません"));
}

// ============================================================
// 排他オプションのテスト
// ============================================================

#[test]
fn test_generate_for_with_amend_conflict() {
    let dir = setup_git_repo_with_commit();

    git_sc!()
        .args(["--generate-for", "HEAD", "--amend"])
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("--generate-for"));
}

#[test]
fn test_generate_for_with_squash_conflict() {
    let dir = setup_git_repo_with_commit();

    git_sc!()
        .args(["--generate-for", "HEAD", "--squash", "main"])
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("--generate-for"));
}

#[test]
fn test_amend_with_squash_conflict() {
    let dir = setup_git_repo_with_commit();

    git_sc!()
        .args(["--amend", "--squash", "main"])
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("--amend"));
}

#[test]
fn test_amend_with_reword_conflict() {
    let dir = setup_git_repo_with_commit();

    git_sc!()
        .args(["--amend", "--reword", "HEAD"])
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("--amend"));
}

// ============================================================
// --quiet のテスト
// ============================================================

#[test]
fn test_quiet_stage_all_no_changes() {
    let dir = setup_git_repo_with_commit();

    // --quiet + --all + --dry-run で変更なしの場合、出力が抑制される
    git_sc!()
        .args(["--quiet", "--all", "--dry-run"])
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::is_empty());
}

#[test]
fn test_quiet_squash_on_base_branch_suppresses_progress_output() {
    let dir = setup_git_repo_with_commit();
    let branch_output = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let current_branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();

    git_sc!()
        .args(["--quiet", "--squash", &current_branch])
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "ベースブランチ上では squash できません",
        ));
}

#[test]
fn test_quiet_reword_invalid_hash_suppresses_progress_output() {
    let dir = setup_git_repo_with_commit();

    git_sc!()
        .args(["--quiet", "--reword", "invalid_hash_xyz"])
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("無効なコミットハッシュ"));
}

#[rstest::rstest]
#[case("refs/tags")]
#[case("refs/heads")]
#[cfg(unix)]
fn test_reword_rejects_ambiguous_short_hash(#[case] namespace: &str) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    commit_change(&dir, "second\n", "second commit");
    let short = git(&["rev-parse", "--short", "HEAD~1"]);
    let original_head = head_hash(&dir);
    git(&["update-ref", &format!("{namespace}/{short}"), "HEAD"]);
    git(&["config", "core.warnAmbiguousRefs", "false"]);

    let result = git_sc!()
        .args([
            "--quiet",
            "--reword",
            &short,
            "--yes",
            "--provider",
            "opencode",
        ])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert();

    assert_eq!(head_hash(&dir), original_head, "{result}");
    result.failure().stderr(predicate::str::contains("曖昧"));
}

#[test]
fn test_reword_multibyte_hash_does_not_panic() {
    // 表示用の短縮ハッシュ計算で文字境界違反によるパニックが起きないことを確認する。
    // マルチバイト文字を含む長いハッシュ（合計バイト長 > 7）を渡しても、
    // バリデーションエラーで終了する必要がある。
    let dir = setup_git_repo_with_commit();
    let multibyte_hash = "あいうえおかきく"; // 24バイト（8文字 * 3バイト）

    git_sc!()
        .args(["--reword", multibyte_hash])
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("無効なコミットハッシュ"));
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_quiet_reword_hash_outside_head_history_fails() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    let branch_output = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let base_branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();

    std::process::Command::new("git")
        .args(["checkout", "-b", "feature/reword-outside"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    commit_change(&dir, "# Test\nfeature\n", "feature commit");
    let outside_hash = head_hash(&dir);

    std::process::Command::new("git")
        .args(["checkout", &base_branch])
        .current_dir(dir.path())
        .output()
        .unwrap();

    git_sc!()
        .args(["--quiet", "--reword", &outside_hash, "--dry-run"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "無効なreword対象です。有効なコミットハッシュを指定してください。",
        ));
}

#[test]
fn test_quiet_reword_merge_commit_target_fails() {
    let (dir, merge_hash) = setup_git_repo_with_merge_commit();

    git_sc!()
        .args(["--quiet", "--reword", &merge_hash, "--dry-run"])
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "指定範囲にマージコミットが含まれています。rewordはマージコミットを含む範囲では使用できません。",
        ));
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_quiet_dry_run_with_ai_generation_suppresses_provider_output() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    stage_change(&dir, "# Test\nupdated\n");

    git_sc!()
        .args(["--quiet", "--dry-run"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("feat:"))
        .stderr(predicate::str::is_empty());
}

/// `.git-sc-ignore` が効くリポジトリを組む(ルートに ignore、`src/secrets/` に秘密)
fn setup_repo_with_ignored_secret(dir: &TempDir) {
    std::fs::write(dir.path().join(".git-sc-ignore"), "src/secrets/**\n").unwrap();
    std::fs::create_dir_all(dir.path().join("src").join("secrets")).unwrap();
    std::fs::write(
        dir.path().join("src").join("secrets").join("key.txt"),
        "token=SUPER_SECRET_VALUE\n",
    )
    .unwrap();
    // 除外されない変更も 1 つ置き、diff が空になって「変更なし」で終わらないようにする
    std::fs::write(dir.path().join("README.md"), "# Test\nupdated\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir.path())
        .output()
        .unwrap();
}

/// diff の見た目を変える Git 設定があっても `.git-sc-ignore` は効く
///
/// 除外は `diff --git a/… b/…` ヘッダーから読んだパスで判定するため、この行の形を
/// 変える設定があるとパス抽出が失敗し、判定が「除外しない」側に倒れて、隠したかった
/// ファイルがそのまま AI へ送られる。`.git-sc-ignore` は fail-closed が設計要件なので、
/// ユーザーの Git 設定に左右されてはいけない。
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_ignore_patterns_apply_regardless_of_diff_format_config() {
    let external_diff = std::env::temp_dir().join("git-sc-test-external-diff.sh");
    std::fs::write(&external_diff, "#!/bin/sh\necho 'EXTERNAL DIFF'\n").unwrap();
    #[cfg(unix)]
    {
        let mut perms = std::fs::metadata(&external_diff).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&external_diff, perms).unwrap();
    }

    let configs: Vec<Vec<(&str, String)>> = vec![
        vec![("diff.noprefix", "true".to_string())],
        vec![("diff.mnemonicPrefix", "true".to_string())],
        vec![("color.ui", "always".to_string())],
        vec![
            ("diff.srcPrefix", "x/".to_string()),
            ("diff.dstPrefix", "y/".to_string()),
        ],
        vec![(
            "diff.external",
            external_diff.to_string_lossy().into_owned(),
        )],
    ];

    for config in configs {
        let dir = setup_git_repo_with_commit();
        let path = setup_fake_opencode_path(&dir);

        for (key, value) in &config {
            std::process::Command::new("git")
                .args(["config", key, value])
                .current_dir(dir.path())
                .output()
                .unwrap();
        }
        setup_repo_with_ignored_secret(&dir);

        git_sc!()
            .args(["--dry-run", "--debug"])
            .env("PATH", &path)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .current_dir(dir.path())
            .assert()
            .success()
            .stdout(
                predicate::str::contains("SUPER_SECRET_VALUE")
                    .not()
                    .and(predicate::str::contains("secrets/key.txt"))
                    .and(predicate::str::contains(
                        "[content omitted by .git-sc-ignore]",
                    )),
            );
    }
}

/// `diff.relative` + サブディレクトリからの実行でも除外は効き、変更も取りこぼさない
///
/// この設定はパスの「基準」を変えるため、他の設定とは壊し方が二重になる。
/// cwd 相対のパスはリポジトリルート基準の `.git-sc-ignore` と一致しなくなり、
/// さらに cwd の外にある変更は diff から丸ごと消えて、コミットされる内容の一部しか
/// 見ないままメッセージが書かれる。
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_ignore_and_full_diff_survive_diff_relative_from_subdirectory() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    std::process::Command::new("git")
        .args(["config", "diff.relative", "true"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    setup_repo_with_ignored_secret(&dir);
    // cwd (src/) の外にある変更。--no-relative が無いと diff から消える
    std::fs::write(dir.path().join("src").join("main.rs"), "fn main() {}\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    git_sc!()
        .args(["--dry-run", "--debug"])
        .env("PATH", &path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path().join("src"))
        .assert()
        .success()
        // 除外は効いている
        .stdout(predicate::str::contains("SUPER_SECRET_VALUE").not())
        // cwd の外(リポジトリルート)の変更もプロンプトに載っている
        .stdout(predicate::str::contains("README.md"));
}

/// `--quiet` は進捗表示を止めるだけで、デバッグ出力の宛先は変えない。
///
/// stdout を生成メッセージ専用に保つのは `--generate-for` の契約であって、
/// `--quiet` の役目ではない。両者を混同すると、同じ実行の中で
/// 「AI Prompt は stdout、AI Provider Command は stderr」という食い違いが起きる。
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_quiet_with_debug_keeps_debug_output_on_stdout() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    stage_change(&dir, "# Test\nquiet debug\n");

    git_sc!()
        .args(["--quiet", "--debug", "--dry-run"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        // 5 つのデバッグブロックがすべて stdout に揃う
        .stdout(predicate::str::contains("=== DEBUG: Config Settings ==="))
        .stdout(predicate::str::contains("=== DEBUG: AI Prompt ==="))
        .stdout(predicate::str::contains(
            "=== DEBUG: AI Provider Command ===",
        ))
        .stdout(predicate::str::contains(
            "=== DEBUG: AI Provider Output (streaming) ===",
        ))
        .stderr(predicate::str::contains("=== DEBUG").not())
        // --quiet 本来の役割(進捗の抑制)は効いたままであること
        .stdout(predicate::str::contains("Using ").not())
        .stdout(predicate::str::contains("Generated commit message").not());
}

/// 入力をそのまま標準エラーに出した後、失敗または空の応答で終わる Codex を再現する。
#[cfg(unix)]
#[rstest::rstest]
#[case::failed(1, "", "Codex API request failed")]
#[case::empty(0, "", "returned an empty response")]
#[case::diagnostic(1, "connection closed", "connection closed")]
fn test_codex_prompt_echo_is_not_a_failure_reason(
    #[case] status: i32,
    #[case] diagnostic: &str,
    #[case] expected: &str,
) {
    let dir = setup_git_repo_with_commit();
    let config = enable_dev_log_with_opencode(dir.path());
    let path = setup_fake_codex_path(&dir);
    std::fs::write(
        dir.path().join("fake-bin/codex"),
        format!("#!/bin/sh\ncat >&2\necho '{diagnostic}' >&2\nexit {status}\n"),
    )
    .unwrap();
    stage_change(&dir, "# Test\r\nerror: private-diff-marker\r\n");

    git_sc!()
        .args(["--quiet", "--dry-run", "--provider", "codex"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains(expected))
        .stderr(predicate::str::contains("private-diff-marker").not());

    let log = read_single_dev_log(&config);
    assert!(!log.to_string().contains("private-diff-marker"));
    for error in [&log["attempts"][0]["error"], &log["result"]["error"]] {
        assert!(error.as_str().unwrap().contains(expected), "{error}");
    }
}

#[cfg(unix)]
#[test]
fn test_codex_provider_uses_output_file_not_transcript_stdout() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_codex_path(&dir);
    stage_change(&dir, "# Test\ncodex\n");

    git_sc!()
        .args(["--quiet", "--dry-run", "--provider", "codex"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("fix: use codex output file"))
        .stdout(predicate::str::contains("bad transcript line").not())
        .stderr(predicate::str::is_empty());
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_empty_repo_with_localized_git_stderr_still_generates_message() {
    let dir = setup_git_repo();
    let path = setup_fake_opencode_and_localized_git_path(&dir);

    std::fs::write(dir.path().join("README.md"), "# Test\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "README.md"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    git_sc!()
        .args(["--quiet", "--dry-run", "--provider", "opencode"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("feat:"))
        .stderr(predicate::str::is_empty());
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_quiet_amend_dry_run_with_ai_generation_suppresses_provider_output() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    commit_change(&dir, "# Test\nsecond\n", "second commit");

    git_sc!()
        .args(["--quiet", "--amend", "--dry-run"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("feat:"))
        .stderr(predicate::str::is_empty());
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_amend_dry_run_with_single_commit_repo() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    git_sc!()
        .args(["--amend", "--dry-run"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("feat:"));
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_quiet_reword_dry_run_with_ai_generation_suppresses_provider_output() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    let hash_output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let head_hash = String::from_utf8_lossy(&hash_output.stdout)
        .trim()
        .to_string();

    git_sc!()
        .args(["--quiet", "--reword", &head_hash, "--dry-run"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("feat:"))
        .stderr(predicate::str::is_empty());
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_quiet_squash_dry_run_with_ai_generation_suppresses_provider_output() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    let branch_output = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let base_branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();

    std::process::Command::new("git")
        .args(["checkout", "-b", "feature/quiet-test"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    commit_change(&dir, "# Test\nfeature\n", "feature commit");

    git_sc!()
        .args(["--quiet", "--squash", &base_branch, "--dry-run"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("feat:"))
        .stderr(predicate::str::is_empty());
}

#[test]
fn test_squash_with_existing_staged_changes_fails_before_reset() {
    let dir = setup_git_repo_with_commit();

    let branch_output = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let base_branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();

    std::process::Command::new("git")
        .args(["checkout", "-b", "feature/staged-squash"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    commit_change(&dir, "# Test\nfeature\n", "feature commit");

    std::fs::write(dir.path().join("staged.txt"), "staged\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "staged.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    git_sc!()
        .args(["--quiet", "--squash", &base_branch, "--yes"])
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "squash を実行する前に staged 変更",
        ));

    let staged_output = std::process::Command::new("git")
        .args(["diff", "--cached", "--name-only"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&staged_output.stdout).trim(),
        "staged.txt"
    );

    let message_output = std::process::Command::new("git")
        .args(["log", "-1", "--format=%s"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&message_output.stdout).trim(),
        "feature commit"
    );
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_agent_context_is_included_in_amend_debug_prompt() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    commit_change(&dir, "# Test\nsecond\n", "second commit");

    git_sc!()
        .args(["--amend", "--dry-run", "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("CLAW_HOOKS_AGENT_MESSAGE", "agent-intent-amend")
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("agent-intent-amend"));
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_agent_context_is_included_in_reword_debug_prompt() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    let hash = head_hash(&dir);

    git_sc!()
        .args(["--reword", &hash, "--dry-run", "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("CLAW_HOOKS_AGENT_MESSAGE", "agent-intent-reword")
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("agent-intent-reword"));
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_agent_context_is_included_in_squash_debug_prompt() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    let branch_output = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let base_branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();

    std::process::Command::new("git")
        .args(["checkout", "-b", "feature/context-test"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    commit_change(&dir, "# Test\nfeature\n", "feature commit");

    git_sc!()
        .args(["--squash", &base_branch, "--dry-run", "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("CLAW_HOOKS_AGENT_MESSAGE", "agent-intent-squash")
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("agent-intent-squash"));
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_agent_context_is_included_in_generate_for_debug_prompt() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    let hash = head_hash(&dir);

    git_sc!()
        .args(["--generate-for", &hash, "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("CLAW_HOOKS_AGENT_MESSAGE", "agent-intent-generate-for")
        .current_dir(dir.path())
        .assert()
        .success()
        .stderr(predicate::str::contains("agent-intent-generate-for"));
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_generate_for_combined_diff_is_truncated_to_max_chars() {
    // 回帰テスト: --generate-for は複数コミットの diff を結合する。
    // 各コミットの diff は個別に MAX_DIFF_CHARS(10000) 以下でも、結合後の総量は
    // 上限を超えうる。結合後にも切り詰めが効くことを、デバッグ出力（stderr）に現れる
    // 切り詰めマーカーで確認する。修正前は結合後に切り詰めず、マーカーが出なかった。
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    // 各コミットで別ファイルを追加する。各 diff は約6KB（10000字未満）だが、
    // 2コミット結合で約12KB となり 10000字上限を超える。
    let mut content1 = String::new();
    let mut content2 = String::new();
    for i in 0..150 {
        content1.push_str(&format!("f1 line {i:04}: lorem ipsum dolor sit amet\n"));
        content2.push_str(&format!("f2 line {i:04}: lorem ipsum dolor sit amet\n"));
    }

    std::fs::write(dir.path().join("file1.txt"), &content1).unwrap();
    std::process::Command::new("git")
        .args(["add", "file1.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "add file1"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let hash1 = head_hash(&dir);

    std::fs::write(dir.path().join("file2.txt"), &content2).unwrap();
    std::process::Command::new("git")
        .args(["add", "file2.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "add file2"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let hash2 = head_hash(&dir);

    git_sc!()
        .args(["--generate-for", &hash1, &hash2, "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "diff truncated: exceeded 10000 characters",
        ));
}

#[test]
fn test_generate_for_with_reword_conflict() {
    let dir = setup_git_repo_with_commit();

    git_sc!()
        .args(["--generate-for", "HEAD", "--reword", "HEAD"])
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("--generate-for"));
}

/// `rebase.abbreviateCommands=true` でも reword が成功することを確認する。
///
/// 以前の実装は GIT_SEQUENCE_EDITOR で `^pick` のみを置換していたため、
/// Git が todo を `p <hash>` 形式（短縮形）で出力する設定下では置換が当たらず、
/// rebase は成功扱いになる一方でメッセージは元のまま、という静かな不具合があった。
/// 修正後は rebase 起動時に `-c rebase.abbreviateCommands=false` を明示するため、
/// この設定があっても reword が機能する必要がある。
/// detached HEAD 状態で prefix_scripts の URL パターンが一致するとき、
/// `Running prefix script for...` を表示した直後に黙ってフォールスルーしないこと
/// （スキップ理由を明示することで黙ったフォールスルーを防ぐ）を検証する。
#[cfg(unix)]
#[test]
fn test_prefix_script_skips_with_notice_on_detached_head() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    // 2 つ目のコミットを追加して detached HEAD で戻れるようにする
    commit_change(&dir, "# Test\nsecond\n", "second commit");
    let detach_hash = head_hash(&dir);

    // リモート URL を設定（prefix_scripts は url_pattern で照合するため必要）
    std::process::Command::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "https://example.com/test/repo.git",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // ダミーの prefix script を配置（本テストでは実行されないことを確認するため、
    // 実行されてしまうと検出できるよう exit 2 で失敗させる）。
    let script_path = dir.path().join("prefix.sh");
    std::fs::write(
        &script_path,
        "#!/bin/sh\necho 'SHOULD NOT RUN' >&2\nexit 2\n",
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();

    // プロジェクト設定 .git-sc に prefix_scripts を1つ登録
    let project_config = format!(
        r#"providers = ["opencode"]

[[prefix_scripts]]
url_pattern = "example\\.com"
script = "{}"
"#,
        script_path.display()
    );
    std::fs::write(dir.path().join(".git-sc"), project_config).unwrap();

    // detached HEAD 状態にする
    std::process::Command::new("git")
        .args(["checkout", "--detach", &detach_hash])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // ステージ変更を作る（dry-run で生成のみ）
    std::fs::write(dir.path().join("changed.txt"), "changed\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "changed.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    git_sc!()
        .args(["--dry-run", "--provider", "opencode"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        // URL マッチを試みたメッセージが表示される
        .stdout(predicate::str::contains("Running prefix script"))
        // スキップ理由が明示される（黙ったフォールスルーではない）
        .stdout(predicate::str::contains("branch name unavailable"))
        // フェイク opencode の生成メッセージが表示される（フォールスルー成功）
        .stdout(predicate::str::contains("feat: quiet integration test"))
        // スクリプトは実行されない（実行されていれば stderr に "SHOULD NOT RUN" が出る）
        .stderr(predicate::str::contains("SHOULD NOT RUN").not());
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_reword_succeeds_with_rebase_abbreviate_commands_true() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    // リポジトリ単位で rebase.abbreviateCommands=true を設定
    std::process::Command::new("git")
        .args(["config", "rebase.abbreviateCommands", "true"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // reword 対象となる最も古いコミットのハッシュ（initial commit）を控える
    let old_hash = head_hash(&dir);

    // reword 対象より新しいコミットを 1 件追加（reword は HEAD 以外を対象にする必要がある）
    commit_change(&dir, "# Test\nsecond\n", "second commit");

    git_sc!()
        .args(["--reword", &old_hash, "--yes"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success();

    // 最も古いコミットのメッセージが書き換わっていることを確認
    // ※ rebase によりハッシュは変わるため、件名でアサートする
    let log = std::process::Command::new("git")
        .args(["log", "--format=%s"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let messages = String::from_utf8_lossy(&log.stdout);

    // fake opencode は "feat: quiet integration test" を返す → AI 生成側のメッセージで上書き
    assert!(
        messages.contains("feat: quiet integration test"),
        "reword 後のログに新メッセージが含まれていない: {}",
        messages
    );
    // 元のメッセージは消える
    assert!(
        !messages.contains("initial commit"),
        "reword 後のログに元メッセージが残存: {}",
        messages
    );
}

/// squash で `reset --soft` 後の `git commit` がフックに拒否された場合、
/// ブランチが merge-base まで巻き戻されたまま放置されず、元の HEAD へ
/// 復旧されることを確認する(復旧がないと元のコミット列は reflog にしか残らない)
#[cfg(unix)]
#[test]
fn test_squash_commit_failure_restores_original_head() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    let branch_output = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let base_branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();

    std::process::Command::new("git")
        .args(["checkout", "-b", "feature/squash-recovery"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    commit_change(&dir, "# Test\nfeature1\n", "feature commit 1");
    commit_change(&dir, "# Test\nfeature2\n", "feature commit 2");

    let head_output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let original_head = String::from_utf8_lossy(&head_output.stdout)
        .trim()
        .to_string();

    // squash 本体の commit だけを拒否する pre-commit フックを配置
    // (テスト用コミットの作成後に配置するため、上記の commit_change には影響しない)
    let hooks_dir = dir.path().join(".git").join("hooks");
    std::fs::create_dir_all(&hooks_dir).unwrap();
    let hook_path = hooks_dir.join("pre-commit");
    std::fs::write(&hook_path, "#!/bin/sh\nexit 1\n").unwrap();
    let mut perms = std::fs::metadata(&hook_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&hook_path, perms).unwrap();

    git_sc!()
        .args(["--quiet", "--squash", &base_branch, "--yes"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure();

    // ブランチが元の HEAD に復旧していること
    let restored_head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&restored_head.stdout).trim(),
        original_head,
        "squash 失敗後にブランチが元の HEAD へ復旧されていない"
    );

    // staged 状態も実行前(なし)に戻っていること
    let staged_output = std::process::Command::new("git")
        .args(["diff", "--cached", "--name-only"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&staged_output.stdout).trim(),
        "",
        "squash 失敗後に staged 変更が残存している"
    );
}

/// --generate-for は「stdout には生成メッセージのみ」が契約。
/// --debug を併用してもデバッグ出力(設定・コマンド・ストリーミング)は
/// すべて stderr へ出力され、stdout がメッセージのみであることを確認する
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_generate_for_debug_keeps_stdout_message_only() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    let hash_output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let head_hash = String::from_utf8_lossy(&hash_output.stdout)
        .trim()
        .to_string();

    git_sc!()
        .args(["--generate-for", &head_hash, "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::eq("feat: quiet integration test\n"))
        .stderr(predicate::str::contains("=== DEBUG"));
}

/// テスト用ヘルパー: 呼び出し中に別ファイルを `git add` するフェイク opencode を配置する。
/// AI 生成に数十秒かかる間に、別の端末やエディタの自動保存が `git add` する状況を再現する。
#[cfg(unix)]
fn setup_fake_opencode_that_stages_file(dir: &TempDir, file_to_stage: &str) -> String {
    let bin_dir = dir.path().join("fake-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();

    let script_path = bin_dir.join("opencode");
    let real_git = resolve_real_git_path();
    let script_body = format!(
        "#!/bin/sh\n\"{real_git}\" add \"{file_to_stage}\"\necho \"feat: quiet integration test\"\n"
    );
    std::fs::write(&script_path, script_body).unwrap();

    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();

    let current_path = std::env::var("PATH").unwrap_or_default();
    format!("{}:{}", bin_dir.display(), current_path)
}

/// 生成中に別プロセスが `git add` したら、生成済みメッセージは変更後の内容を
/// 説明していないためコミットせず中止する。
///
/// `has_staged_changes()` による有無判定だけではこの状況をすり抜ける
/// (紛れ込んだ変更があってもステージは「空でない」ままなので素通りする)。
/// index のツリーハッシュを生成前後で突き合わせる防御が効いていることを確認する。
#[cfg(unix)]
#[test]
fn test_index_change_during_generation_aborts_commit() {
    let dir = setup_git_repo_with_commit();

    // ユーザーが意図してステージした変更
    std::fs::write(dir.path().join("staged.txt"), "staged\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "staged.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // 生成中に紛れ込む変更（フェイク opencode が自分で stage する）
    std::fs::write(dir.path().join("sneaked.txt"), "sneaked\n").unwrap();
    let path = setup_fake_opencode_that_stages_file(&dir, "sneaked.txt");

    git_sc!()
        .args(["--yes"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("ステージ内容が変化しました"));

    // コミットは作られていない
    let message_output = std::process::Command::new("git")
        .args(["log", "-1", "--format=%s"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&message_output.stdout).trim(),
        "initial commit",
        "index が変化した場合はコミットしてはいけない"
    );

    // 紛れ込んだ変更を含め、ステージ内容はそのまま残る（破壊しない）
    let staged_output = std::process::Command::new("git")
        .args(["diff", "--cached", "--name-only"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let staged = String::from_utf8_lossy(&staged_output.stdout);
    let mut staged_files: Vec<&str> = staged.lines().collect();
    staged_files.sort_unstable();
    assert_eq!(staged_files, vec!["sneaked.txt", "staged.txt"]);
}

/// `rebase.rebaseMerges = true` のユーザー設定があっても reword が実際に働く。
///
/// この設定が効くと rebase todo の先頭に `label onto` / `reset onto` の前置きが入り、
/// 「1 行目の `pick` を `reword` に変える」置換が空振りする。それでも todo は全行
/// `pick` のまま有効なので rebase は exit 0 で完了し、git-sc は「成功」と表示しながら
/// メッセージが一切変わらない(無言の no-op)。ユーザーは reword 済みと信じて
/// force push まで案内されるため、成功表示だけでなく実際の書き換えを確認する。
#[cfg(unix)]
#[test]
fn test_reword_succeeds_with_rebase_merges_true() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    std::process::Command::new("git")
        .args(["config", "rebase.rebaseMerges", "true"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // reword 対象となる最も古いコミット（initial commit）を控える
    let old_hash = head_hash(&dir);
    // reword は HEAD 以外を対象にする必要があるため、後続コミットを 1 件積む
    commit_change(&dir, "# Test\nsecond\n", "second commit");

    git_sc!()
        .args(["--reword", &old_hash, "--yes"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success();

    let log = std::process::Command::new("git")
        .args(["log", "--format=%s"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let messages = String::from_utf8_lossy(&log.stdout);

    assert!(
        messages.contains("feat: quiet integration test"),
        "reword 後のログに新メッセージが含まれていない（成功表示だけの no-op）: {}",
        messages
    );
    assert!(
        !messages.contains("initial commit"),
        "reword 後のログに元メッセージが残存: {}",
        messages
    );
}

/// log.showRoot は表示の設定なので、ルートの変更まで「差分なし」にしない。
#[cfg(unix)]
#[rstest::rstest]
#[case(&["--amend", "--dry-run"])]
#[case(&["--reword", "HEAD", "--dry-run"])]
#[case(&["--generate-for", "HEAD"])]
fn test_root_commit_modes_ignore_log_show_root_false(#[case] args: &[&str]) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    let configured = std::process::Command::new("git")
        .args(["config", "log.showRoot", "false"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(configured.status.success());
    let head_before = head_hash(&dir);

    git_sc!()
        .args(args)
        .args(["-p", "opencode"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("feat: quiet integration test"));

    assert_eq!(head_hash(&dir), head_before);
}

/// `diff.relative = true` の設定下でサブディレクトリから実行しても、
/// cwd の外にある staged 変更を検出して squash を拒否する。
///
/// `git diff --cached --quiet` は `diff.relative` の影響を受けて cwd 配下しか見ない。
/// `--no-relative` を渡さないと「staged 変更なし」と誤判定し、squash 前のガードが
/// すり抜けて、無関係な変更が squash コミットへ混入する。
#[cfg(unix)]
#[test]
fn test_squash_guard_sees_staged_changes_outside_cwd_under_diff_relative() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    let branch_output = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let base_branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();

    std::process::Command::new("git")
        .args(["checkout", "-b", "feature/relative-squash"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // squash 対象のコミットはサブディレクトリ配下に積む
    let sub = dir.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    for (name, body) in [("a.txt", "a\n"), ("b.txt", "b\n")] {
        std::fs::write(sub.join(name), body).unwrap();
        std::process::Command::new("git")
            .args(["add", "-A"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "-m", &format!("feature {name}")])
            .current_dir(dir.path())
            .output()
            .unwrap();
    }

    std::process::Command::new("git")
        .args(["config", "diff.relative", "true"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // cwd（sub/）の外にある無関係な変更を stage する
    std::fs::write(dir.path().join("README.md"), "# Test\nunrelated\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "README.md"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    let head_before = head_hash(&dir);

    git_sc!()
        .args(["--quiet", "--squash", &base_branch, "--yes"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(&sub)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "squash を実行する前に staged 変更",
        ));

    assert_eq!(
        head_hash(&dir),
        head_before,
        "ガードが働かず履歴が書き換わっている"
    );

    // 無関係な変更は staged のまま残る（squash に巻き込まれていない）
    let staged_output = std::process::Command::new("git")
        .args(["diff", "--cached", "--name-only", "--no-relative"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&staged_output.stdout).trim(),
        "README.md"
    );
}

/// 確認プロンプトで stdin が EOF のとき、既定 Yes に倒して無人で承認しない。
///
/// `[Y/n]` の「空行 = Yes」は、ユーザーが Enter を押した応答。EOF は応答が
/// 返らない状態であって Yes ではない。同じ扱いにすると、stdin を閉じた
/// スクリプトや hook から `--yes` なしで呼ばれたときに、確認を表示した直後へ
/// 無人で承認が入る（commit だけでなく amend / squash / reword も同じ関数を通る）。
#[cfg(unix)]
#[test]
fn test_confirm_prompt_rejects_eof_instead_of_defaulting_to_yes() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    std::fs::write(dir.path().join("staged.txt"), "staged\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "staged.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // --yes を付けずに stdin を空（即 EOF）にして実行する
    git_sc!()
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .write_stdin("")
        .assert()
        .failure()
        .stderr(predicate::str::contains("EOF"));

    // コミットは作られていない
    let message_output = std::process::Command::new("git")
        .args(["log", "-1", "--format=%s"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&message_output.stdout).trim(),
        "initial commit",
        "EOF を承認として扱ってコミットしている"
    );
}

/// squash 中に別プロセスがコミットしたら、その後発コミットを畳まずに中止する。
///
/// squash が畳むのは index ではなく HEAD 側の履歴なので、staged 変更のガード
/// （index しか見ない）では素通りする。AI が見ていないコミットが squash 対象に
/// 巻き込まれ、生成済みメッセージが説明していない変更が 1 コミットに入る。
#[cfg(unix)]
#[test]
fn test_squash_aborts_when_head_moves_during_generation() {
    let dir = setup_git_repo_with_commit();

    let branch_output = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let base_branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();

    std::process::Command::new("git")
        .args(["checkout", "-b", "feature/head-moves"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    commit_change(&dir, "# Test\nfeature 1\n", "feature 1");
    commit_change(&dir, "# Test\nfeature 2\n", "feature 2");

    // フェイク opencode が生成中に別コミットを積む（別端末の作業を模す）
    let bin_dir = dir.path().join("fake-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let real_git = resolve_real_git_path();
    let repo = dir.path().display();
    let script_path = bin_dir.join("opencode");
    std::fs::write(
        &script_path,
        format!(
            "#!/bin/sh\n\
             echo unrelated > \"{repo}/unrelated.txt\"\n\
             \"{real_git}\" -C \"{repo}\" add unrelated.txt\n\
             \"{real_git}\" -C \"{repo}\" commit -qm \"unrelated work\"\n\
             echo \"feat: squashed\"\n"
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();
    let current_path = std::env::var("PATH").unwrap_or_default();
    let path = format!("{}:{}", bin_dir.display(), current_path);

    git_sc!()
        .args(["--quiet", "--squash", &base_branch, "--yes"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("HEAD が移動しました"));

    // squash されておらず、割り込みコミットも残っている
    let log = std::process::Command::new("git")
        .args(["log", "--format=%s"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let messages = String::from_utf8_lossy(&log.stdout);
    assert!(
        messages.contains("unrelated work") && messages.contains("feature 2"),
        "履歴が壊れている: {messages}"
    );
    assert!(
        !messages.contains("feat: squashed"),
        "HEAD が移動したのに squash が実行されている: {messages}"
    );
}

/// マージコミットでも `.git-sc-ignore` の除外が効く。
///
/// マージコミットへの `git show` は combined diff（`diff --cc <path>`）を出すため、
/// `diff --git` だけを見ていたブロック検出が空振りし、除外対象のファイルの中身が
/// そのまま AI プロバイダーへ送られていた。
#[cfg(unix)]
#[test]
fn test_ignore_patterns_apply_to_merge_commit_combined_diff() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    let branch_output = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let base_branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();

    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };

    std::fs::create_dir_all(dir.path().join("secrets")).unwrap();
    std::fs::write(dir.path().join("secrets/key.txt"), "BASE\n").unwrap();
    std::fs::write(dir.path().join("public.txt"), "BASE\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-m", "add files"]);

    // 両ブランチで同じ 2 ファイルを変更して競合させる（= combined diff に両方出る）
    git(&["checkout", "-b", "feature/merge-ignore"]);
    std::fs::write(dir.path().join("secrets/key.txt"), "FEATURE\n").unwrap();
    std::fs::write(dir.path().join("public.txt"), "FEATURE\n").unwrap();
    git(&["commit", "-am", "feature side"]);

    git(&["checkout", &base_branch]);
    std::fs::write(dir.path().join("secrets/key.txt"), "MAIN\n").unwrap();
    std::fs::write(dir.path().join("public.txt"), "MAIN\n").unwrap();
    git(&["commit", "-am", "main side"]);

    git(&["merge", "feature/merge-ignore"]);
    std::fs::write(
        dir.path().join("secrets/key.txt"),
        "RESOLVED-SECRET-VALUE\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("public.txt"), "RESOLVED-PUBLIC-VALUE\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-m", "merge resolved"]);

    std::fs::write(dir.path().join(".git-sc-ignore"), "secrets/**\n").unwrap();

    let output = git_sc!()
        .args(["--generate-for", "HEAD", "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&output.get_output().stderr).to_string();

    assert!(
        !stderr.contains("RESOLVED-SECRET-VALUE"),
        "マージコミットで除外対象の中身がプロンプトへ送られている"
    );
    assert!(
        stderr.contains("RESOLVED-PUBLIC-VALUE"),
        "除外していないファイルまでプロンプトから消えている"
    );
}

// ============================================================
// `git-sc init` の上書き確認
// ============================================================

/// 既存の設定ファイルがあるとき、`init` は上書き前に確認を求め、
/// 「いいえ」と答えたら中身を書き換えずに失敗する。
///
/// `--force` なしの経路と `confirm_overwrite` の応答判定は、対話入力を伴うため
/// ユニットテストからは踏めない(テストハーネスの stdin は端末に繋がったままになる)。
/// 実バイナリに stdin を与える統合テストでのみ検証できる。
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_init_refuses_to_overwrite_when_answer_is_no() {
    let home = TempDir::new().unwrap();
    let config_path = home.path().join(".config/git-sc/config.toml");
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    std::fs::write(&config_path, "# SENTINEL-ORIGINAL\n").unwrap();

    git_sc!()
        .arg("init")
        .env("HOME", home.path())
        .write_stdin("n\n")
        .assert()
        .failure()
        .stderr(predicate::str::contains("操作がキャンセルされました"));

    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        "# SENTINEL-ORIGINAL\n",
        "上書きを拒否したのに既存の設定ファイルが書き換えられている"
    );
}

/// 上書き確認に「はい」と答えたら、既存の設定ファイルを既定値で作り直す。
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_init_overwrites_when_answer_is_yes() {
    let home = TempDir::new().unwrap();
    let config_path = home.path().join(".config/git-sc/config.toml");
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    std::fs::write(&config_path, "# SENTINEL-ORIGINAL\n").unwrap();

    git_sc!()
        .arg("init")
        .env("HOME", home.path())
        .write_stdin("y\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("Created config file"));

    let content = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        !content.contains("SENTINEL-ORIGINAL"),
        "上書きを承諾したのに既存の内容が残っている"
    );
    assert!(
        content.contains("[models]"),
        "既定の設定内容が書き込まれていない"
    );
}

/// stdin が EOF (パイプが閉じている) のときは、空行を「はい」と解釈せず拒否する。
/// 確認プロンプトの既定は `[y/N]` なので、EOF は上書きしない側へ倒れる必要がある。
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_init_treats_stdin_eof_as_refusal() {
    let home = TempDir::new().unwrap();
    let config_path = home.path().join(".config/git-sc/config.toml");
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    std::fs::write(&config_path, "# SENTINEL-ORIGINAL\n").unwrap();

    git_sc!()
        .arg("init")
        .env("HOME", home.path())
        .write_stdin("")
        .assert()
        .failure()
        .stderr(predicate::str::contains("操作がキャンセルされました"));

    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        "# SENTINEL-ORIGINAL\n"
    );
}

/// `--force` は確認を挟まずに上書きする。
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_init_force_overwrites_without_prompt() {
    let home = TempDir::new().unwrap();
    let config_path = home.path().join(".config/git-sc/config.toml");
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    std::fs::write(&config_path, "# SENTINEL-ORIGINAL\n").unwrap();

    let assert = git_sc!()
        .args(["init", "--force"])
        .env("HOME", home.path())
        .write_stdin("")
        .assert()
        .success();

    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).to_string();
    assert!(
        !stderr.contains("上書きしますか"),
        "--force 指定時に確認プロンプトが表示されている: {stderr}"
    );

    let content = std::fs::read_to_string(&config_path).unwrap();
    assert!(!content.contains("SENTINEL-ORIGINAL"));
}

// ============================================================
// prefix ルール / スクリプトの url_pattern が不正な正規表現のとき
// ============================================================

/// `url_pattern` が正規表現としてコンパイルできない場合、そのルールを黙って
/// 飛ばすのではなく警告を出す。
///
/// 黙って飛ばすと「prefix を設定したのに付かない」理由がユーザーからまったく
/// 見えなくなる(`--debug` でも件数しか出ない)。同じループ内の不正な `prefix_type`
/// は既に警告して continue しているため、設定値の不正はそちらに揃える。
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_invalid_prefix_rule_url_pattern_warns_instead_of_silently_skipping() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    std::process::Command::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "https://github.com/example/demo.git",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // 閉じ括弧が無いので Regex::new は Err になる
    std::fs::write(
        dir.path().join(".git-sc"),
        "[[prefix_rules]]\nurl_pattern = \"github\\\\.com/(example\"\nprefix_type = \"bracket\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("change.txt"), "content\n").unwrap();

    let assert = git_sc!()
        .args(["--all", "--dry-run"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success();

    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).to_string();
    assert!(
        stderr.contains("url_pattern") && stderr.contains("正規表現として不正"),
        "不正な url_pattern が警告なしで無視されている: {stderr}"
    );
}

/// `prefix_scripts` 側の `url_pattern` も同様に警告する。
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_invalid_prefix_script_url_pattern_warns_instead_of_silently_skipping() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);

    std::process::Command::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "https://github.com/example/demo.git",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();

    std::fs::write(
        dir.path().join(".git-sc"),
        "[[prefix_scripts]]\nurl_pattern = \"github\\\\.com/(example\"\nscript = \"./prefix.sh\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("change.txt"), "content\n").unwrap();

    let assert = git_sc!()
        .args(["--all", "--dry-run"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success();

    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).to_string();
    assert!(
        stderr.contains("url_pattern") && stderr.contains("正規表現として不正"),
        "不正な url_pattern が警告なしで無視されている: {stderr}"
    );
}

// ============================================================
// サブモジュール関連の diff 設定
// ============================================================

/// サブモジュールを 1 つ持つリポジトリを作る。
///
/// 戻り値は (親リポジトリ, サブモジュール本体) で、後者は TempDir を保持するためだけに
/// 返している(drop されるとサブモジュールの参照先が消える)。
/// サブモジュールのポインタは 1 つ前のコミットに戻した状態にしてあるので、
/// `git add vendor/sub` で「ポインタ更新だけが staged」の状態を作れる。
fn setup_repo_with_submodule() -> (TempDir, TempDir) {
    let sub = TempDir::new().unwrap();
    let sub_git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(sub.path())
            .output()
            .unwrap();
    };
    sub_git(&["init", "-q", "."]);
    sub_git(&["config", "user.email", "test@example.com"]);
    sub_git(&["config", "user.name", "Test User"]);
    std::fs::write(sub.path().join("f.txt"), "v1\n").unwrap();
    sub_git(&["add", "-A"]);
    sub_git(&["commit", "-qm", "sub c1"]);
    let first = String::from_utf8(
        std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(sub.path())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    std::fs::write(sub.path().join("f.txt"), "v2\n").unwrap();
    sub_git(&["commit", "-qam", "sub c2"]);

    let main = setup_git_repo();
    let main_git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(main.path())
            .output()
            .unwrap()
    };
    main_git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        &sub.path().to_string_lossy(),
        "vendor/sub",
    ]);
    // サブモジュールを 1 つ前のコミットに戻して init コミットを作る
    std::process::Command::new("git")
        .args(["checkout", "-q", &first])
        .current_dir(main.path().join("vendor/sub"))
        .output()
        .unwrap();
    std::fs::write(main.path().join("a.txt"), "base\n").unwrap();
    main_git(&["add", "-A"]);
    main_git(&["commit", "-qm", "initial commit"]);

    (main, sub)
}

/// `.gitmodules` の `ignore = all` があっても、staged 済みのサブモジュール
/// ポインタ変更を見落とさない。
///
/// `.gitmodules` は**リポジトリにコミットされるファイル**なので、ローカル設定の
/// ミスを必要とせず clone しただけで成立する。見落とすと (a) ポインタ更新だけを
/// stage した通常コミットが「ステージ済みの変更がありません」で拒否され、
/// (b) `--squash` のガードが素通りして AI が一度も見ていない変更が squash コミット
/// へ混入する。これは AGENTS.md が `diff.relative` について記録した失敗と同一。
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_staged_submodule_pointer_is_seen_despite_gitmodules_ignore_all() {
    let (dir, _sub) = setup_repo_with_submodule();
    let path = setup_fake_opencode_path(&dir);

    // サブモジュールを最新へ進めてポインタ更新だけを stage する
    let head = String::from_utf8(
        std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir.path().join("vendor/sub"))
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(!head.trim().is_empty());
    std::process::Command::new("git")
        .args(["checkout", "-q", "-"])
        .current_dir(dir.path().join("vendor/sub"))
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["add", "vendor/sub"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // clone 相手から持ち込まれる想定の設定
    std::process::Command::new("git")
        .args([
            "config",
            "-f",
            ".gitmodules",
            "submodule.vendor/sub.ignore",
            "all",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();

    let assert = git_sc!()
        .args(["--dry-run", "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success();

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&assert.get_output().stdout),
        String::from_utf8_lossy(&assert.get_output().stderr)
    );
    assert!(
        !combined.contains("ステージ済みの変更がありません"),
        "ignore = all のせいで staged なサブモジュール変更が見落とされている: {combined}"
    );
    assert!(
        combined.contains("vendor/sub"),
        "diff にサブモジュールの変更が含まれていない: {combined}"
    );
}

/// `diff.submodule = log` でもサブモジュールのブロックヘッダーが `diff --git` のまま
/// 保たれ、`.git-sc-ignore` の除外が効く。
///
/// この設定はブロック開始行を `Submodule <path> <a>..<b>:` に変えるため、
/// `is_diff_block_start` が認識できず除外が丸ごと no-op になる。
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows の dirs::home_dir() は HOME を見ないため、設定と状態をテスト用に分けられない"
)]
fn test_ignore_patterns_apply_to_submodule_under_diff_submodule_log() {
    let (dir, _sub) = setup_repo_with_submodule();
    let path = setup_fake_opencode_path(&dir);

    std::process::Command::new("git")
        .args(["checkout", "-q", "-"])
        .current_dir(dir.path().join("vendor/sub"))
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "diff.submodule", "log"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    std::fs::write(dir.path().join(".git-sc-ignore"), "vendor/sub\n").unwrap();
    std::fs::write(dir.path().join("public.txt"), "visible\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "vendor/sub", "public.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    let assert = git_sc!()
        .args(["--dry-run", "--debug"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success();

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&assert.get_output().stdout),
        String::from_utf8_lossy(&assert.get_output().stderr)
    );
    assert!(
        combined
            .contains("diff --git a/vendor/sub b/vendor/sub\n[content omitted by .git-sc-ignore]"),
        "除外対象のサブモジュールのパスと省略通知が残っていない: {combined}"
    );
    assert!(!combined.contains("Subproject commit"), "{combined}");
    assert!(!combined.contains("Submodule vendor/sub"), "{combined}");
    assert!(
        combined.contains("public.txt"),
        "除外していないファイルまでプロンプトから消えている: {combined}"
    );
}

/// 作業ツリーに `HEAD` という名前のファイルがあっても、履歴を扱う各モードが動く。
///
/// `--` の無いリビジョン指定は git が作業ツリーのファイル名と照合し、
/// `fatal: ambiguous argument 'HEAD': both revision and filename` で拒否する。
#[test]
#[cfg(unix)]
fn test_history_modes_work_with_file_named_head_in_repository() {
    let dir = setup_git_repo_with_commit();
    let base = head_hash(&dir);
    commit_change(&dir, "second\n", "second commit");
    commit_change(&dir, "third\n", "third commit");
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(dir.path().join(".git-sc"), "providers = [\"opencode\"]\n").unwrap();
    std::fs::write(dir.path().join("HEAD"), "untracked file named HEAD\n").unwrap();

    let run = |args: &[&str], expected: &str| {
        git_sc!()
            .args(args)
            .env("PATH", &path)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .current_dir(dir.path())
            .assert()
            .success()
            .stdout(predicate::str::contains(expected));
    };
    run(
        &["--generate-for", "HEAD", "-p", "opencode"],
        "feat: quiet integration test",
    );
    run(&["--quiet", "--yes", "--amend"], "Amended");
    run(&["--quiet", "--yes", "--reword", "HEAD~1"], "Reworded");
    run(&["--quiet", "--yes", "--squash", &base], "Squashed");

    let log = std::process::Command::new("git")
        .args(["log", "--format=%s"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(log.status.success());
    assert_eq!(
        String::from_utf8(log.stdout).unwrap(),
        "feat: quiet integration test\ninitial commit\n"
    );
}

/// prefix スクリプトが `#123 ` のようなチケット番号を返しても、reword する位置
/// (HEAD かそれより前か)によって `#` で始まる件名が消えたり失敗したりしない。
#[test]
#[cfg(unix)]
fn test_reword_keeps_hash_prefixed_subject_on_every_path() {
    let dir = setup_git_repo_with_commit();
    commit_change(&dir, "second\n", "second commit");
    let path = setup_fake_opencode_path(&dir);
    let remote = std::process::Command::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "https://example.com/test/repo.git",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(remote.status.success());
    let script_path = dir.path().join("prefix.sh");
    std::fs::write(&script_path, "#!/bin/sh\nprintf '#123 \\n'\n").unwrap();
    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();
    std::fs::write(
        dir.path().join(".git-sc"),
        format!(
            "providers = [\"opencode\"]\n\n[[prefix_scripts]]\nurl_pattern = \"example\\\\.com\"\nscript = \"{}\"\n",
            script_path.display()
        ),
    )
    .unwrap();

    // HEAD~1 は最古のコミットなので `--root` の経路、HEAD は amend の経路を通る
    for target in ["HEAD~1", "HEAD"] {
        git_sc!()
            .args(["--quiet", "--yes", "--reword", target])
            .env("PATH", &path)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .current_dir(dir.path())
            .assert()
            .success()
            .stdout(predicate::str::contains("Reworded"));
    }

    let log = std::process::Command::new("git")
        .args(["log", "--format=%s"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(log.status.success());
    assert_eq!(
        String::from_utf8(log.stdout).unwrap(),
        "#123 quiet integration test\n#123 quiet integration test\n"
    );
}

// ============================================================
// リポジトリはあるのに git が開けないとき
// ============================================================

/// git が開くのを拒否したリポジトリを、リポジトリの外と同じ「無言の exit 0」にしない。
///
/// 終了コードはどちらも 128 なので、区別しないと `-a -y` を実行しても何もコミットされず、
/// 理由も表示されない。hook からの実行では、成功したように見えてしまう。
/// Git が壊れた内側のリポジトリを飛び越えても、外側の設定や履歴を使わない。
#[rstest::rstest]
#[case::outer_config(true)]
#[case::no_config(false)]
fn test_broken_nested_repository_does_not_commit_in_parent(#[case] outer_config: bool) {
    let dir = setup_git_repo_with_commit();
    let parent = dir.path();
    let head = head_hash(&dir);
    let nested = parent.join("inner");
    let cwd = nested.join("sub");
    std::fs::create_dir_all(&cwd).unwrap();
    assert!(
        std::process::Command::new("git")
            .arg("init")
            .current_dir(&nested)
            .output()
            .unwrap()
            .status
            .success()
    );
    std::fs::write(nested.join(".git/HEAD"), "").unwrap();
    std::fs::write(cwd.join("inner.txt"), "inner").unwrap();
    std::fs::write(parent.join("README.md"), "outer").unwrap();
    if outer_config {
        // 親の設定を読み込むと別のエラーになる。
        std::fs::write(parent.join(".git-sc"), "[api_keys]\n").unwrap();
    }
    let home = TempDir::new().unwrap();
    git_sc!()
        .args(["--all", "--yes", "--quiet", "--provider", "opencode"])
        .env("HOME", home.path())
        .env("PATH", setup_fake_opencode_path(&home))
        .current_dir(&cwd)
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("リポジトリとして開けません"));
    assert_eq!(head_hash(&dir), head);
    assert!(
        std::process::Command::new("git")
            .args(["diff", "--cached", "--quiet"])
            .current_dir(parent)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        std::fs::read_to_string(parent.join("README.md")).unwrap(),
        "outer"
    );
}

#[rstest::rstest]
#[case::dubious_ownership("dubious ownership")]
#[case::broken_config("bad config")]
// 古い Git は、元のリポジトリを移動した worktree でも同じ文言を出す
#[case::missing_git_dir("not a git repository: ")]
// HEAD が壊れたときの git の文言は、リポジトリの外と同じになる
#[case::empty_head("リポジトリとして開けません")]
fn test_unusable_repository_is_reported_instead_of_silently_skipped(#[case] reason: &str) {
    let dir = setup_git_repo_with_commit();
    std::fs::write(dir.path().join("README.md"), "changed\n").unwrap();

    let mut command = git_sc!();
    match reason {
        "bad config" => {
            let config = dir.path().join(".git/config");
            let mut contents = std::fs::read_to_string(&config).unwrap();
            contents.push_str("[core\nbroken");
            std::fs::write(&config, contents).unwrap();
        }
        "dubious ownership" => {
            // git が自身のテスト用に持つ変数で、所有者が違うリポジトリを再現する。
            // CI のランナーは safe.directory = * を設定していることがあるため、外側の設定は読ませない。
            command
                .env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", dir.path().join("no-such-gitconfig"));
        }
        "リポジトリとして開けません" => {
            std::fs::write(dir.path().join(".git/HEAD"), "").unwrap();
        }
        _ => {
            command.env("GIT_DIR", dir.path().join("no-such-git-dir"));
        }
    }

    command
        .args(["--all", "--yes", "--quiet"])
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains(reason));
}

/// 開けないリポジトリと取り違えて、リポジトリの外での実行をエラーにしない。
///
/// hook はリポジトリかどうかにかかわらず git-sc を呼ぶので、外では何も表示しない。
#[rstest::rstest]
#[case::git_directory_without_repository_files(false)]
// git に見つけさせない設定の先に、正常なリポジトリがある
#[case::repository_beyond_the_ceiling(true)]
fn test_outside_of_a_repository_is_skipped_silently(#[case] beyond_ceiling: bool) {
    let dir = if beyond_ceiling {
        setup_git_repo_with_commit()
    } else {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".git/hooks")).unwrap();
        dir
    };
    let nested = dir.path().join("nested");
    std::fs::create_dir(&nested).unwrap();

    git_sc!()
        .args(["--all", "--yes", "--quiet"])
        .env("HOME", dir.path())
        .env("GIT_CEILING_DIRECTORIES", dir.path())
        .current_dir(nested)
        .assert()
        .success()
        .stdout("")
        .stderr("");
}

// ============================================================
// 実行できない prefix スクリプト
// ============================================================

/// 実行できない prefix スクリプトを、進捗を出さないモードでも黙って飛ばさない。
///
/// 飛ばした事実が見えないと、チケット番号などが付かないままコミットされた理由が
/// 分からない。stdout はフックやスクリプトが読むので、警告は stderr に出す。
#[rstest::rstest]
#[cfg(unix)]
fn test_prefix_script_failure_is_reported_without_progress_output(
    #[values(None, Some("#!/bin/sh\nexit 2\n"))] script_body: Option<&str>,
    #[values(true, false)] generate_for: bool,
) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    let remote = std::process::Command::new("git")
        .args(["remote", "add", "origin", "https://example.com/demo.git"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(remote.status.success());

    let script_path = dir.path().join("prefix.sh");
    let reason = match script_body {
        Some(body) => {
            std::fs::write(&script_path, body).unwrap();
            std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
            "exit status: 2"
        }
        None => "os error 2",
    };
    std::fs::write(
        dir.path().join(".git-sc"),
        format!(
            "[[prefix_scripts]]\nurl_pattern = \"example\"\nscript = \"{}\"\n",
            script_path.display()
        ),
    )
    .unwrap();
    stage_change(&dir, "# Test\nupdated\n");

    let (args, stdout): (&[&str], &str) = if generate_for {
        (
            &["--generate-for", "HEAD"],
            "feat: quiet integration test\n",
        )
    } else {
        (
            &["--quiet", "--dry-run"],
            "[opencode] feat: quiet integration test\n",
        )
    };
    git_sc!()
        .args(args)
        .args(["--provider", "opencode"])
        .env("PATH", &path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(stdout.to_string())
        .stderr(
            predicate::str::contains("prefix_script")
                .and(predicate::str::contains("prefix.sh"))
                .and(predicate::str::contains(reason)),
        );
}

// ============================================================
// UTF-8 以外の文字コードを指定した Git 設定
// ============================================================

/// コミットオブジェクトをヘッダーと本文に分けて、変換されていないバイト列で返す
#[cfg(unix)]
fn raw_commit(dir: &TempDir, rev: &str) -> (String, Vec<u8>) {
    let output = std::process::Command::new("git")
        .args(["cat-file", "commit", rev])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let split = output
        .stdout
        .windows(2)
        .position(|pair| pair == b"\n\n")
        .unwrap();
    (
        String::from_utf8(output.stdout[..split].to_vec()).unwrap(),
        output.stdout[split + 2..].to_vec(),
    )
}

/// `i18n.commitEncoding` が UTF-8 以外でも、生成したメッセージを UTF-8 として記録する。
///
/// git は渡されたメッセージを変換せず、設定の文字コードで書かれたものとして `encoding`
/// ヘッダーを付ける。git-sc が渡すのは常に UTF-8 なので、設定のまま記録すると、
/// どのツールで見ても文字化けするコミットが履歴に残る。
#[test]
#[cfg(unix)]
fn test_generated_messages_are_recorded_as_utf8_under_legacy_commit_encoding() {
    let dir = setup_git_repo_with_commit();
    let base = head_hash(&dir);
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(
        dir.path().join("fake-bin/opencode"),
        "#!/bin/sh\necho 'fix: 文字化けを修正'\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
    };
    git(&["config", "i18n.commitEncoding", "cp932"]);

    let run = |args: &[&str]| {
        git_sc!()
            .args(args)
            .args(["--yes", "--quiet", "--provider", "opencode"])
            .env("PATH", &path)
            .env("HOME", dir.path())
            .current_dir(dir.path())
            .assert()
            .success();
    };
    let assert_utf8 = |rev: &str, mode: &str| {
        let (header, message) = raw_commit(&dir, rev);
        assert!(!header.contains("\nencoding "), "{mode}: {header}");
        assert_eq!(
            String::from_utf8(message).unwrap(),
            "fix: 文字化けを修正\n",
            "{mode}"
        );
    };

    stage_change(&dir, "second\n");
    run(&[]);
    assert_utf8("HEAD", "commit");
    run(&["--amend"]);
    assert_utf8("HEAD", "amend");

    // 手前を reword しても、後ろに続くコミットの文は変えない。cp932 に無い文字を含む
    // UTF-8 のコミットも、cp932 で書かれたコミット(件名は「日本」)も対象になる。
    let message_file = dir.path().join("message.txt");
    let neighbors: [(&str, &[u8], &str); 2] = [
        ("UTF-8", "fix: ✨ 修正\n".as_bytes(), "fix: ✨ 修正"),
        ("cp932", b"fix: \x93\xfa\x96\x7b\n", "fix: 日本"),
    ];
    for (encoding, message, _) in neighbors {
        std::fs::write(&message_file, message).unwrap();
        std::fs::write(dir.path().join("README.md"), encoding).unwrap();
        git(&[
            "-c",
            &format!("i18n.commitEncoding={encoding}"),
            "commit",
            "--quiet",
            "-a",
            "-F",
            message_file.to_str().unwrap(),
        ]);
    }
    run(&["--reword", "HEAD~2"]);
    assert_utf8("HEAD~2", "reword HEAD~2");
    for (rev, (_, _, expected)) in ["HEAD~1", "HEAD"].into_iter().zip(neighbors) {
        let log = std::process::Command::new("git")
            .args(["log", "-1", "--encoding=UTF-8", "--format=%s", rev])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&log.stdout).trim(), expected);
    }

    run(&["--reword", "HEAD"]);
    assert_utf8("HEAD", "reword HEAD");
    run(&["--squash", &base]);
    assert_utf8("HEAD", "squash");
}

/// `i18n.logOutputEncoding` が UTF-8 以外でも、履歴の件名を UTF-8 で読む。
///
/// git は件名を設定の文字コードへ変換して出力するため、固定しないと、書式の手本として
/// AI へ渡す履歴が文字化けする。
#[test]
#[cfg(unix)]
fn test_commit_subjects_are_read_as_utf8_under_legacy_log_encoding() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    commit_change(&dir, "second\n", "fix: 日本語の件名");
    commit_change(&dir, "third\n", "feat: 書き換える件名");
    let config = std::process::Command::new("git")
        .args(["config", "i18n.logOutputEncoding", "cp932"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(config.status.success());

    // reword は、対象の件名と、それより前の履歴の両方を表示する
    git_sc!()
        .args(["--reword", "HEAD", "--dry-run", "--provider", "opencode"])
        .env("PATH", &path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(
            predicate::str::contains("  feat: 書き換える件名")
                .and(predicate::str::contains("  fix: 日本語の件名")),
        );
}

// ============================================================
// 読めない設定ファイルと、使えない設定値
// ============================================================

/// 設定ファイルがあるのに読めないときは、既定の設定で動き続けずに止まる。
///
/// リンク切れを「設定なし」とみなすと、使うプロバイダーを設定で限定していても、
/// 既定のチェーンの先頭にある別の AI へ差分が渡る。
#[rstest::rstest]
#[case::global(true)]
#[case::project(false)]
#[cfg(unix)]
fn test_dangling_config_link_is_an_error_instead_of_defaults(#[case] global: bool) {
    let home = TempDir::new().unwrap();
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    let config_dir = home.path().join(".config/git-sc");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config_path = if global {
        config_dir.join("config.toml")
    } else {
        dir.path().join(".git-sc")
    };
    std::os::unix::fs::symlink(home.path().join("missing"), config_path).unwrap();
    stage_change(&dir, "# Test\nupdated\n");

    git_sc!()
        .args(["--quiet", "--dry-run"])
        .env("PATH", path)
        .env("HOME", home.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("設定エラー"));
}

/// 知らないプロバイダー名は、使える名前を添えて警告する。
///
/// 黙って外すと、`openai-api` を `openai` と書き間違えただけで既定のチェーンに戻り、
/// 意図していない AI へ差分が渡っても気付けない。
#[rstest::rstest]
#[case::one_of_the_steps(r#"providers = ["openai", "opencode"]"#, false)]
#[case::no_usable_step(r#"providers = ["openai"]"#, true)]
#[cfg(unix)]
fn test_unknown_provider_name_is_reported(#[case] config: &str, #[case] falls_back: bool) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(dir.path().join(".git-sc"), config).unwrap();
    stage_change(&dir, "# Test\nupdated\n");

    git_sc!()
        .args(["--quiet", "--dry-run"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout("[opencode] feat: quiet integration test\n")
        .stderr(
            predicate::str::contains("'openai'")
                .and(predicate::str::contains("openai-api"))
                .and(predicate::function(move |stderr: &str| {
                    stderr.contains("既定のチェーン") == falls_back
                })),
        );
}

/// 空の `--language` は未指定として扱い、設定の言語を使う。
#[test]
#[cfg(unix)]
fn test_blank_language_option_uses_the_configured_language() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(dir.path().join(".git-sc"), "language = \"French\"\n").unwrap();
    stage_change(&dir, "# Test\nupdated\n");

    git_sc!()
        .args(["--dry-run", "--debug", "--provider", "opencode", "-l", ""])
        .env("PATH", path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("in French"));
}

/// 相対パスの `[dev_log] dir` は設定ファイルの場所を基準にし、リポジトリにログを作らない。
#[test]
#[cfg(unix)]
fn test_relative_dev_log_dir_does_not_write_into_the_repository() {
    let home = TempDir::new().unwrap();
    let config_dir = enable_dev_log_with_opencode(home.path());
    let config_path = config_dir.join("config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap();
    config.push_str("dir = \"generation-logs\"\n");
    std::fs::write(&config_path, config).unwrap();
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    stage_change(&dir, "# Test\nupdated\n");

    git_sc!()
        .args(["--quiet", "--dry-run"])
        .env("PATH", path)
        .env("HOME", home.path())
        .current_dir(dir.path())
        .assert()
        .success();

    assert!(!dir.path().join("generation-logs").exists());
    assert!(config_dir.join("generation-logs").is_dir());
}

/// `--debug` は、種別が無くて引き直すときに送る別のプロンプトも表示する。
#[test]
#[cfg(unix)]
fn test_debug_shows_the_prompt_used_for_the_prefix_retry() {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    std::fs::write(
        dir.path().join(".git-sc"),
        "prefix_type = \"conventional\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("fake-bin/opencode"),
        "#!/bin/sh\necho '種別の無い件名'\n",
    )
    .unwrap();
    stage_change(&dir, "# Test\nupdated\n");

    git_sc!()
        .args(["--dry-run", "--debug", "--provider", "opencode"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout(predicate::str::contains("missing a valid English type").count(1));
}

// ============================================================
// 入れ子の起動、prefix スクリプトの出力、squash できない状態
// ============================================================

/// AI CLI の内側から起動されたときは、何もせずに正常終了する。
///
/// 生成に使う AI CLI は自分の stop hook を動かす。そこに git-sc が登録されていると、
/// 生成結果を待たずにその場でコミットされる。
#[rstest::rstest]
#[case("1", true)]
// 空の値は、設定していないのと同じに扱う
#[case("", false)]
#[cfg(unix)]
fn test_nested_invocation_does_nothing(#[case] value: &str, #[case] nested: bool) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    stage_change(&dir, "# Test\nupdated\n");
    let before = head_hash(&dir);

    let result = git_sc!()
        .args(["--quiet", "--yes", "--provider", "opencode"])
        .env("GIT_SC_NESTED", value)
        .env("PATH", path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stderr("");
    if nested {
        result.stdout("");
    }
    assert_eq!(head_hash(&dir) == before, nested);
}

/// prefix スクリプトの出力と終了コードで、件名の先頭が決まる。
#[rstest::rstest]
#[case::prefix(
    "printf 'JIRA-1 '",
    "JIRA-1 quiet integration test",
    "Applied prefix: JIRA-1"
)]
#[case::empty("exit 0", "quiet integration test", "No prefix applied")]
#[case::declined("exit 1", "feat: quiet integration test", "Using AI-generated format")]
#[case::prefix_type(
    "echo conventional",
    "feat: quiet integration test",
    "interpreted as prefix_type: conventional"
)]
#[cfg(unix)]
fn test_prefix_script_output_decides_the_subject(
    #[case] command: &str,
    #[case] subject: &str,
    #[case] notice: &str,
) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    for args in [
        &["remote", "add", "origin", "https://example.com/demo.git"][..],
        &["switch", "-q", "-c", "feature/JIRA-1"],
    ] {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(output.status.success());
    }
    let script_path = dir.path().join("prefix.sh");
    std::fs::write(
        &script_path,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > args.txt\n{command}\n"),
    )
    .unwrap();
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        dir.path().join(".git-sc"),
        "[[prefix_scripts]]\nurl_pattern = \"example\"\nscript = \"./prefix.sh\"\n",
    )
    .unwrap();
    stage_change(&dir, "# Test\nupdated\n");

    git_sc!()
        .args(["--yes", "--provider", "opencode"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains(notice));

    assert_eq!(
        raw_commit(&dir, "HEAD").1,
        format!("{subject}\n").as_bytes()
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("args.txt")).unwrap(),
        "https://example.com/demo.git\nfeature/JIRA-1\n"
    );
}

/// squash できない状態では、生成も履歴の書き換えもせずに理由を示して止まる。
#[rstest::rstest]
#[case::missing_base("no-such-branch", &[], "Base branch 'no-such-branch' does not exist")]
#[case::no_commits("base", &[], "squash対象のコミットがありません")]
#[case::no_difference("base", &["# Changed", "# Test"], "変更が見つかりません")]
#[cfg(unix)]
fn test_squash_stops_when_there_is_nothing_to_squash(
    #[case] base: &str,
    #[case] contents: &[&str],
    #[case] reason: &str,
) {
    let dir = setup_git_repo_with_commit();
    let path = setup_fake_opencode_path(&dir);
    for args in [&["branch", "base"][..], &["switch", "-q", "-c", "feature"]] {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(output.status.success());
    }
    for text in contents {
        commit_change(&dir, text, "work in progress");
    }
    std::fs::write(
        dir.path().join("fake-bin/opencode"),
        "#!/bin/sh\ntouch called.txt\necho 'feat: squashed'\n",
    )
    .unwrap();
    let before = head_hash(&dir);

    git_sc!()
        .args(["--quiet", "--yes", "--provider", "opencode"])
        .args(["--squash", base])
        .env("PATH", path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains(reason));

    assert_eq!(head_hash(&dir), before);
    assert!(!dir.path().join("called.txt").exists());
}

/// squash の生成中に別の端末がステージした変更を、squash のコミットへ巻き込まない。
#[test]
#[cfg(unix)]
fn test_squash_aborts_when_changes_are_staged_during_generation() {
    let dir = setup_git_repo_with_commit();
    for args in [&["branch", "base"][..], &["switch", "-q", "-c", "feature"]] {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(output.status.success());
    }
    commit_change(&dir, "# Test\nfeature\n", "work in progress");
    std::fs::write(dir.path().join("sneaked.txt"), "sneaked\n").unwrap();
    let path = setup_fake_opencode_that_stages_file(&dir, "sneaked.txt");
    let before = head_hash(&dir);

    git_sc!()
        .args(["--quiet", "--yes", "--provider", "opencode"])
        .args(["--squash", "base"])
        .env("PATH", path)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("staged 変更が追加されました"));

    assert_eq!(head_hash(&dir), before);
    let staged = std::process::Command::new("git")
        .args(["diff", "--cached", "--name-only"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(staged.stdout, b"sneaked.txt\n");
}
