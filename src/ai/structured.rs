//! API で Conventional Commits を指定したときの出力契約。

use serde::Deserialize;
use serde_json::{Value, json};

use super::prompt::{CONVENTIONAL_TYPE_DESCRIPTIONS, CONVENTIONAL_TYPES, CleanedResponse};
use super::service::AiService;
use crate::error::AppError;

#[derive(Clone, Copy)]
pub(super) struct ConventionalOutput {
    pub(super) with_body: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitFields {
    #[serde(rename = "type")]
    kind: String,
    scope: String,
    breaking: bool,
    description: String,
    body: Option<Vec<String>>,
}

impl ConventionalOutput {
    pub(super) fn schema(self) -> Value {
        let mut properties = json!({
            "type": {"type": "string", "enum": CONVENTIONAL_TYPES},
            "scope": {"type": "string"},
            "breaking": {"type": "boolean"},
            "description": {"type": "string"},
        });
        let mut required = vec!["type", "scope", "breaking", "description"];
        if self.with_body {
            properties["body"] = json!({"type": "array", "items": {"type": "string"}});
            required.push("body");
        }
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    }

    pub(super) fn prompt(self, diff: &str, language: &str, context: Option<&str>) -> String {
        let mut prompt = format!(
            "Generate one Conventional Commit as JSON. Choose the English type using these rules:\n\
             {CONVENTIONAL_TYPE_DESCRIPTIONS}\n\n\
             Use an empty scope unless one component clearly describes the change. Omit parentheses.\n\
             Set breaking to true only for a demonstrated breaking change.\n\
             Write the description in {language} on one line, ideally under 72 characters. \
             Omit the type, scope, prefix and trailing punctuation. \
             Use a direct noun phrase or imperative without past tense or polite endings. \
             Do not use markup, commentary or code fences."
        );
        if self.with_body {
            prompt.push_str(&format!(
                "\nWrite the body in {language} as an array of one to five specific changes. \
                 Use one line per item without bullet markers. Never add items to meet a count."
            ));
        }
        AiService::append_changes(&mut prompt, diff, context);
        prompt
    }

    /// API が返した JSON をプレーンテキストとして採用する経路は設けない。
    pub(super) fn parse(self, raw: &str) -> Result<CleanedResponse, AppError> {
        let invalid = || AppError::AiProviderInputError("Invalid structured commit message".into());
        // serde は構造体を位置で対応付ける配列からも読める。ここでは名前付きの項目を必須とする。
        if !raw.trim_start().starts_with('{') {
            return Err(invalid());
        }
        let fields: CommitFields = serde_json::from_str(raw).map_err(|_| invalid())?;
        let scope = fields.scope.trim();
        let description = fields.description.trim();
        if !CONVENTIONAL_TYPES.contains(&fields.kind.as_str())
            || fields.scope.chars().any(char::is_control)
            || scope.contains(['(', ')', ':', '!', '<', '>'])
            || !valid_line(&fields.description)
            || AiService::has_conventional_prefix(description)
            || AiService::message_format_violation(description, false).is_some()
        {
            return Err(invalid());
        }
        let body = match (self.with_body, fields.body) {
            (false, None) => Vec::new(),
            (true, Some(items)) if (1..=5).contains(&items.len()) => items,
            _ => return Err(invalid()),
        };

        let mut message = fields.kind;
        if !scope.is_empty() {
            message.push('(');
            message.push_str(scope);
            message.push(')');
        }
        if fields.breaking {
            message.push('!');
        }
        message.push_str(": ");
        message.push_str(description);
        for (i, line) in body.iter().enumerate() {
            if !valid_line(line)
                || ["- ", "* ", "• "]
                    .iter()
                    .any(|marker| line.trim().starts_with(marker))
            {
                return Err(invalid());
            }
            message.push_str(if i == 0 { "\n\n- " } else { "\n- " });
            message.push_str(line.trim());
        }
        Ok(CleanedResponse {
            message,
            envelope_tag: None,
        })
    }
}

fn valid_line(text: &str) -> bool {
    !text.trim().is_empty()
        && !text.chars().any(char::is_control)
        && !AiService::has_leftover_markup(text.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUBJECT: ConventionalOutput = ConventionalOutput { with_body: false };
    const WITH_BODY: ConventionalOutput = ConventionalOutput { with_body: true };

    fn fields() -> Value {
        json!({"type": "feat", "scope": "", "breaking": false, "description": "一覧を追加"})
    }

    #[test]
    fn schema_and_prompt_agree_on_the_output_format() {
        let described_types: Vec<_> = CONVENTIONAL_TYPE_DESCRIPTIONS
            .lines()
            .map(|line| line.strip_prefix("- ").unwrap().split_once(": ").unwrap().0)
            .collect();
        assert_eq!(described_types, CONVENTIONAL_TYPES);

        for output in [SUBJECT, WITH_BODY] {
            let schema = output.schema();
            let properties = schema["properties"].as_object().unwrap();
            let required = schema["required"].as_array().unwrap();
            assert_eq!(schema["additionalProperties"], false);
            assert_eq!(properties["type"]["enum"], json!(CONVENTIONAL_TYPES));
            assert_eq!(properties.contains_key("body"), output.with_body);
            assert_eq!(properties.len(), required.len());
            assert!(
                required
                    .iter()
                    .all(|key| properties.contains_key(key.as_str().unwrap()))
            );

            let prompt = output.prompt(
                "[Binary] added: icon.png",
                "Japanese",
                Some("proposed change"),
            );
            assert!(prompt.contains("as JSON"));
            assert!(prompt.contains("description in Japanese"));
            assert_eq!(prompt.contains("body in Japanese"), output.with_body);
            assert!(!prompt.contains("<commit>"));
            assert!(!prompt.contains("followed by a colon"));
            assert!(prompt.contains("proposed change"));
            assert!(prompt.contains("no changed hunk body rows"));
            assert!(prompt.contains("source of truth"));
        }
    }

    #[test]
    fn joins_prefix_and_description_once() {
        let mut reply = fields();
        let parsed = SUBJECT.parse(&reply.to_string()).unwrap();
        assert_eq!(parsed.message, "feat: 一覧を追加");
        assert_eq!(parsed.envelope_tag, None);

        reply["scope"] = json!("settings page");
        reply["breaking"] = json!(true);
        let message = SUBJECT.parse(&reply.to_string()).unwrap().message;
        assert_eq!(message, "feat(settings page)!: 一覧を追加");
        assert_eq!(
            AiService::subject_defect(&message, Some("conventional")),
            None
        );
    }

    #[test]
    fn rejects_invalid_fields_without_echoing_the_raw_output_or_cooling_down() {
        for (key, value) in [
            ("type", json!("機能")),
            ("type", json!("fix:")),
            ("type", json!("")),
            ("scope", json!("a): fix(b")),
            ("breaking", json!("false")),
            ("description", json!(" ")),
            ("description", json!("説明\n別の件名")),
            ("description", json!("fix: 二重の種別")),
            ("description", json!("error: invalid")),
            ("description", json!("<commit>wrapped</commit>")),
            ("description", json!("x\u{0}y")),
            ("body", json!(["unexpected"])),
            ("extra", json!("unexpected")),
        ] {
            let mut reply = fields();
            reply[key] = value;
            assert!(SUBJECT.parse(&reply.to_string()).is_err(), "{reply}");
        }
        let mut missing = fields();
        missing.as_object_mut().unwrap().remove("type");
        assert!(SUBJECT.parse(&missing.to_string()).is_err());
        assert!(SUBJECT.parse(r#"["fix","",false,"説明",null]"#).is_err());
        let error = SUBJECT.parse("feat: private text").unwrap_err();
        assert!(!error.to_string().contains("private text"));
        assert!(!AiService::should_record_failure(&error));
    }

    #[test]
    fn body_requires_one_to_five_unmarked_lines() {
        assert!(WITH_BODY.parse(&fields().to_string()).is_err());
        for items in [
            vec![],
            vec![""],
            vec!["- already marked"],
            vec!["line\ntwo"],
            vec!["a"; 6],
        ] {
            let mut reply = fields();
            reply["body"] = json!(items);
            assert!(WITH_BODY.parse(&reply.to_string()).is_err());
        }
    }
}
