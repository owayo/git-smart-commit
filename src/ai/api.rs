use std::borrow::Cow;
use std::time::Duration;

use serde_json::{Value, json};
use ureq::http::HeaderValue;

use super::prompt::CommitPrompt;
use crate::config::ApiKeys;
use crate::error::AppError;

#[derive(Debug, Clone, Copy)]
pub enum ApiProvider {
    OpenAi,
    Claude,
}

impl ApiProvider {
    pub(super) fn config_key(self) -> &'static str {
        match self {
            Self::OpenAi => "openai-api",
            Self::Claude => "claude-api",
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI API",
            Self::Claude => "Claude API",
        }
    }

    pub(super) fn endpoint(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1/responses",
            Self::Claude => "https://api.anthropic.com/v1/messages",
        }
    }

    pub(super) fn key_env(self) -> &'static str {
        match self {
            Self::OpenAi => ApiKeys::OPENAI_ENV,
            Self::Claude => ApiKeys::CLAUDE_ENV,
        }
    }

    pub(super) fn api_key(self, keys: &ApiKeys) -> Option<Cow<'_, str>> {
        let configured = match self {
            Self::OpenAi => keys.openai.as_deref(),
            Self::Claude => keys.claude.as_deref(),
        };
        if let Some(key) = configured.map(str::trim).filter(|key| !key.is_empty()) {
            return Some(Cow::Borrowed(key));
        }
        let key = std::env::var(self.key_env()).ok()?;
        let key = key.trim();
        (!key.is_empty()).then(|| Cow::Owned(key.to_owned()))
    }

    pub(super) fn generate(
        self,
        model: &str,
        effort: &str,
        prompt: &CommitPrompt,
        timeout: Duration,
        keys: &ApiKeys,
    ) -> Result<String, AppError> {
        let (base_url_env, default_base) = match self {
            Self::OpenAi => (ApiKeys::OPENAI_BASE_ENV, ApiKeys::OPENAI_BASE_URL),
            Self::Claude => (ApiKeys::CLAUDE_BASE_ENV, ApiKeys::CLAUDE_BASE_URL),
        };
        // ゲートウェイ用のキーと差分が公式 API に送られないようにする。
        if let Some(base_url) = std::env::var_os(base_url_env)
            && !base_url
                .to_str()
                .is_some_and(|value| ApiKeys::uses_official_base(value, default_base))
        {
            return Err(AppError::AiProviderInputError(format!(
                "{} を使うには {base_url_env} を解除するか {default_base} に設定してください。",
                self.name(),
            )));
        }
        let key = self.api_key(keys).ok_or_else(|| {
            AppError::AiProviderInputError(format!(
                "API キーをグローバル設定の [api_keys]、api_keys_file、または環境変数 {} で指定してください。",
                self.key_env()
            ))
        })?;
        let agent = Self::http_agent(timeout, ureq::Proxy::try_from_env());
        self.send_request(
            &agent,
            self.endpoint(),
            &key,
            &self.payload(model, effort, prompt),
        )
    }

    fn payload(self, model: &str, effort: &str, prompt: &CommitPrompt) -> Value {
        // 推論も出力の上限に含まれるため、深い推論を指定したときは余裕を持たせる。
        let max_output_tokens = match effort {
            "high" | "xhigh" | "max" => 16_384,
            _ => 4096,
        };
        match self {
            Self::OpenAi => {
                let mut body = json!({
                    "model": model,
                    "input": prompt.text(),
                    "store": false,
                    "max_output_tokens": max_output_tokens,
                });
                if !effort.is_empty() {
                    body["reasoning"] = json!({ "effort": effort });
                }
                if let Some(output) = prompt.output() {
                    body["text"] = json!({ "format": {
                        "type": "json_schema",
                        "name": "conventional_commit",
                        "strict": true,
                        "schema": output.schema(),
                    }});
                }
                body
            }
            Self::Claude => {
                let mut body = json!({
                    "model": model,
                    "messages": [{ "role": "user", "content": prompt.text() }],
                    "max_tokens": max_output_tokens,
                });
                if !effort.is_empty() {
                    body["output_config"] = json!({ "effort": effort });
                }
                if let Some(output) = prompt.output() {
                    body["output_config"]["format"] = json!({
                        "type": "json_schema",
                        "schema": output.schema(),
                    });
                }
                body
            }
        }
    }

    fn http_agent(timeout: Duration, proxy: Option<ureq::Proxy>) -> ureq::Agent {
        ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .max_redirects(0)
            .http_status_as_error(false)
            .proxy(proxy)
            .build()
            .new_agent()
    }

    fn send_request(
        self,
        agent: &ureq::Agent,
        endpoint: &str,
        key: &str,
        payload: &Value,
    ) -> Result<String, AppError> {
        let (header, value) = match self {
            Self::OpenAi => ("authorization", format!("Bearer {key}")),
            Self::Claude => ("x-api-key", key.to_owned()),
        };
        let mut value = HeaderValue::from_str(&value).map_err(|_| {
            AppError::AiProviderInputError(format!(
                "{} の API キーに無効な文字が含まれています。",
                self.name()
            ))
        })?;
        value.set_sensitive(true);
        let request = agent.post(endpoint).header(header, value);
        let request = match self {
            Self::OpenAi => request,
            Self::Claude => request.header("anthropic-version", "2026-10-21"),
        };

        // エラー本文・ヘッダー・HTTP クライアントの詳細はログに渡さない。
        let mut response = request
            .header("content-type", "application/json")
            .send(payload.to_string())
            .map_err(|error| self.transport_error(error))?;
        let status = response.status();
        if !status.is_success() {
            let message = format!("{} returned HTTP {}", self.name(), status.as_u16());
            return Err(match status.as_u16() {
                400 | 413 | 422 => AppError::AiProviderInputError(message),
                _ => AppError::AiProviderError(message),
            });
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(2 * 1024 * 1024)
            .read_to_vec()
            .map_err(|error| self.transport_error(error))?;
        let body = serde_json::from_slice(&bytes).map_err(|_| {
            AppError::AiProviderError(format!("{} returned invalid JSON", self.name()))
        })?;
        self.response_text(&body)
    }

    fn transport_error(self, error: ureq::Error) -> AppError {
        let reason = match error {
            ureq::Error::Timeout(_) => "request timed out",
            _ => "HTTP request failed",
        };
        AppError::AiProviderError(format!("{} {reason}", self.name()))
    }

    fn response_text(self, body: &Value) -> Result<String, AppError> {
        let incomplete = || {
            AppError::AiProviderInputError(format!("{} did not complete the message", self.name()))
        };
        let invalid =
            || AppError::AiProviderError(format!("{} returned an invalid response", self.name()));
        let blocks: Vec<&Value> = match self {
            Self::OpenAi => {
                match body["status"].as_str() {
                    Some("completed") => (),
                    Some("incomplete") => return Err(incomplete()),
                    _ => return Err(invalid()),
                }
                body["output"]
                    .as_array()
                    .ok_or_else(invalid)?
                    .iter()
                    .filter(|item| {
                        item["type"] == "message"
                            && item["role"] == "assistant"
                            && item["phase"] != "commentary"
                    })
                    .filter_map(|item| item["content"].as_array())
                    .flatten()
                    .collect()
            }
            Self::Claude => {
                if body["type"] != "message" {
                    return Err(invalid());
                }
                if body["stop_reason"] != "end_turn" {
                    return Err(incomplete());
                }
                body["content"]
                    .as_array()
                    .ok_or_else(invalid)?
                    .iter()
                    .collect()
            }
        };

        let text_type = match self {
            Self::OpenAi => "output_text",
            Self::Claude => "text",
        };
        let mut text = String::new();
        for block in blocks {
            if block["type"] == "refusal" {
                return Err(incomplete());
            }
            if block["type"] == text_type {
                text.push_str(block["text"].as_str().ok_or_else(invalid)?);
            }
        }
        if text.trim().is_empty() {
            return Err(AppError::AiProviderEmptyResponse(format!(
                "{} returned an empty response",
                self.name()
            )));
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::{
        AiProvider,
        prompt::{PromptCache, PromptInput},
    };
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[rstest::rstest]
    #[case(
        ApiProvider::OpenAi,
        "/v1/responses",
        "authorization: Bearer mock-key",
        json!({"status":"completed","output":[
            {"type":"reasoning"},
            {"type":"message","role":"assistant","phase":"commentary","content":[
                {"type":"output_text","text":"I will inspect the diff."}
            ]},
            {"type":"message","role":"assistant","phase":"final_answer","content":[
                {"type":"output_text","text":"<commit>fix: "},
                {"type":"output_text","text":"空の応答を処理する</commit>"}
            ]}
        ]})
    )]
    #[case(
        ApiProvider::Claude,
        "/v1/messages",
        "x-api-key: mock-key",
        json!({"type":"message","stop_reason":"end_turn","content":[
            {"type":"thinking","thinking":"internal reasoning"},
            {"type":"text","text":"<commit>fix: 空の応答を処理する</commit>"}
        ]})
    )]
    fn api_sends_authenticated_request_and_reads_only_final_text(
        #[case] provider: ApiProvider,
        #[case] path: &str,
        #[case] auth_header: &str,
        #[case] reply: Value,
    ) {
        let prompt = CommitPrompt::Tagged("変更差分".into());
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("http://{}{path}", listener.local_addr().unwrap());
        let (result, (headers, body)) = thread::scope(|scope| {
            let server = scope.spawn(|| mock_response(listener, "200 OK", "", &reply.to_string()));
            let agent = ApiProvider::http_agent(Duration::from_secs(5), None);
            let result = provider.send_request(
                &agent,
                &endpoint,
                "mock-key",
                &provider.payload("test-model", "high", &prompt),
            );
            (result, server.join().unwrap())
        });

        assert_eq!(result.unwrap(), "<commit>fix: 空の応答を処理する</commit>");
        assert!(headers.starts_with(&format!("POST {path} HTTP/1.1\r\n")));
        assert!(headers.lines().any(|line| line == auth_header), "{headers}");
        assert_eq!(body["model"], "test-model");
        match provider {
            ApiProvider::OpenAi => {
                assert_eq!(body["input"], "変更差分");
                assert!(body.get("text").is_none());
                assert_eq!(body["reasoning"]["effort"], "high");
                assert_eq!(body["store"], false);
                assert!(
                    provider
                        .payload("test-model", "", &prompt)
                        .get("reasoning")
                        .is_none()
                );
            }
            ApiProvider::Claude => {
                assert!(
                    headers
                        .lines()
                        .any(|line| line == "anthropic-version: 2026-10-21")
                );
                assert_eq!(body["messages"][0]["content"], "変更差分");
                assert_eq!(body["output_config"]["effort"], "high");
                assert!(body["output_config"].get("format").is_none());
                assert!(
                    provider
                        .payload("test-model", "", &prompt)
                        .get("output_config")
                        .is_none()
                );
            }
        }
    }

    #[rstest::rstest]
    #[case(ApiProvider::OpenAi)]
    #[case(ApiProvider::Claude)]
    fn structured_commit_round_trip(
        #[case] provider: ApiProvider,
        #[values("", "high")] effort: &str,
    ) {
        let input = PromptInput {
            diff: "diff",
            recent_commits: &[],
            language: "Japanese",
            prefix_type: Some("conventional"),
            with_body: true,
            agent_context: None,
        };
        let prompts = PromptCache::new(input);
        let prompt = prompts.for_provider(AiProvider::Api(provider), None);
        let output = prompt.output().unwrap();
        let payload = provider.payload("test-model", effort, prompt);
        let text = json!({
            "type": "fix", "scope": "api", "breaking": false,
            "description": "空の応答を処理", "body": ["空文字列を検出", "次の候補を試行"]
        })
        .to_string();
        let reply = match provider {
            ApiProvider::OpenAi => json!({"status":"completed","output":[
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}
            ]}),
            ApiProvider::Claude => json!({"type":"message","stop_reason":"end_turn","content":[
                {"type":"text","text":text}
            ]}),
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let (raw, (_, body)) = thread::scope(|scope| {
            let server = scope.spawn(|| mock_response(listener, "200 OK", "", &reply.to_string()));
            let agent = ApiProvider::http_agent(Duration::from_secs(5), None);
            let result = provider.send_request(&agent, &endpoint, "mock-key", &payload);
            (result.unwrap(), server.join().unwrap())
        });
        let (format, sent_effort) = match provider {
            ApiProvider::OpenAi => {
                assert_eq!(body["input"], prompt.text());
                assert_eq!(body["text"]["format"]["strict"], true);
                assert_eq!(body["text"]["format"]["name"], "conventional_commit");
                (&body["text"]["format"], &body["reasoning"]["effort"])
            }
            ApiProvider::Claude => {
                assert_eq!(body["messages"][0]["content"], prompt.text());
                (
                    &body["output_config"]["format"],
                    &body["output_config"]["effort"],
                )
            }
        };
        assert_eq!(sent_effort.as_str().unwrap_or_default(), effort);
        assert_eq!(format["type"], "json_schema");
        assert_eq!(format["schema"], output.schema());
        assert_eq!(
            output.parse(&raw).unwrap().message,
            "fix(api): 空の応答を処理\n\n- 空文字列を検出\n- 次の候補を試行"
        );
    }

    /// 設定に書ける最大のタイムアウトでも、期限の計算で異常終了しない
    #[test]
    fn largest_timeout_setting_does_not_panic() {
        let service = crate::ai::AiService::from_config(&crate::config::Config {
            provider_timeout_seconds: u64::MAX,
            ..Default::default()
        });
        // 閉じたポートへ送り、接続の失敗が普通のエラーとして返ることを確かめる
        let closed = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap();
        let agent = ApiProvider::http_agent(Duration::from_secs(service.timeout_seconds), None);
        let error = ApiProvider::Claude
            .send_request(&agent, &format!("http://{closed}/"), "mock-key", &json!({}))
            .unwrap_err();
        assert_eq!(error.to_string(), "Claude API HTTP request failed");
    }

    /// 応答が返らない接続は、設定した時間で打ち切る
    #[test]
    fn unanswered_request_times_out() {
        // 接続は OS が受け付けるが、誰も応答を書かない
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let agent = ApiProvider::http_agent(Duration::from_millis(100), None);
        let error = ApiProvider::Claude
            .send_request(&agent, &endpoint, "mock-key", &json!({}))
            .unwrap_err();
        assert_eq!(error.to_string(), "Claude API request timed out");
    }

    /// 成功の状態コードでも、決まった形でない本文はメッセージとして採用しない
    #[rstest::rstest]
    #[case(ApiProvider::Claude, "<html>proxy login</html>", "invalid JSON")]
    #[case(ApiProvider::Claude, r#"{"type":"error"}"#, "an invalid response")]
    #[case(
        ApiProvider::Claude,
        r#"{"type":"message","stop_reason":"end_turn","content":[{"type":"text"}]}"#,
        "an invalid response"
    )]
    #[case(ApiProvider::OpenAi, r#"{"output":[]}"#, "an invalid response")]
    #[case(
        ApiProvider::OpenAi,
        r#"{"status":"completed"}"#,
        "an invalid response"
    )]
    fn unexpected_success_bodies_are_rejected(
        #[case] provider: ApiProvider,
        #[case] body: &str,
        #[case] reason: &str,
    ) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let error = thread::scope(|scope| {
            let server = scope.spawn(|| mock_response(listener, "200 OK", "", body));
            let agent = ApiProvider::http_agent(Duration::from_secs(5), None);
            let result = provider.send_request(&agent, &endpoint, "mock-key", &json!({}));
            server.join().unwrap();
            result.unwrap_err()
        });
        assert_eq!(
            error.to_string(),
            format!("{} returned {reason}", provider.name())
        );
    }

    #[rstest::rstest]
    // 送った内容が原因の失敗。次の差分なら通るので、クールダウンに入れない
    #[case("400 Bad Request", "400", false)]
    #[case("413 Content Too Large", "413", false)]
    #[case("422 Unprocessable Content", "422", false)]
    // 認証・利用量・接続先が原因の失敗
    #[case("302 Found", "302", true)]
    #[case("401 Unauthorized", "401", true)]
    #[case("404 Not Found", "404", true)]
    #[case("429 Too Many Requests", "429", true)]
    #[case("500 Internal Server Error", "500", true)]
    fn api_errors_return_status_without_echoing_the_response(
        #[case] status_line: &str,
        #[case] status_code: &str,
        #[case] cools_down: bool,
    ) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("http://{}/v1/messages", listener.local_addr().unwrap());
        let err = thread::scope(|scope| {
            let server = scope.spawn(|| {
                mock_response(
                    listener,
                    status_line,
                    "Location: http://127.0.0.1:1/\r\n",
                    r#"{"error":"private response text"}"#,
                )
            });
            let agent = ApiProvider::http_agent(Duration::from_secs(5), None);
            let result =
                ApiProvider::Claude.send_request(&agent, &endpoint, "mock-key", &json!({}));
            server.join().unwrap();
            result.unwrap_err()
        });
        assert_eq!(
            err.to_string(),
            format!("Claude API returned HTTP {status_code}")
        );
        assert_eq!(
            crate::ai::AiService::should_record_failure(&err),
            cools_down
        );
    }

    #[rstest::rstest]
    #[case(ApiProvider::OpenAi, json!({"status":"incomplete","output":[]}))]
    #[case(ApiProvider::OpenAi, json!({"status":"completed","output":[
        {"type":"message","role":"assistant","content":[
            {"type":"output_text","text":"partial text"},
            {"type":"refusal","refusal":"declined"}
        ]}
    ]}))]
    #[case(ApiProvider::Claude, json!({"type":"message","stop_reason":"max_tokens","content":[{"type":"text","text":"A truncated message"}]}))]
    #[case(ApiProvider::Claude, json!({"type":"message","stop_reason":"refusal","content":[{"type":"text","text":"I cannot help."}]}))]
    fn incomplete_or_refused_responses_are_rejected(
        #[case] provider: ApiProvider,
        #[case] body: Value,
    ) {
        assert!(matches!(
            provider.response_text(&body),
            Err(AppError::AiProviderInputError(_))
        ));
    }

    #[test]
    fn completed_response_with_only_commentary_has_no_commit_message() {
        let body = json!({"status":"completed","output":[
            {"type":"message","role":"assistant","phase":"commentary","content":[
                {"type":"output_text","text":"Preparing a message"}
            ]}
        ]});
        assert!(matches!(
            ApiProvider::OpenAi.response_text(&body),
            Err(AppError::AiProviderEmptyResponse(_))
        ));
    }

    fn mock_response(
        listener: TcpListener,
        status: &str,
        extra_headers: &str,
        reply: &str,
    ) -> (String, Value) {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut headers = String::new();
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
            headers.push_str(&line);
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_headers}Connection: close\r\n\r\n{reply}",
            reply.len(),
        )
        .unwrap();
        (headers, serde_json::from_slice(&body).unwrap())
    }
}
