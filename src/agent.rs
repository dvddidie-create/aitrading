use crate::tools::ToolExecutor;
use anyhow::{Context, Result};
use reqwest::Client;
use rusqlite::Connection;
use serde_json::{json, Value};

const MAX_HISTORY_MESSAGES: usize = 12;

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConversationRole {
    User,
    Assistant,
}

#[derive(Clone, serde::Deserialize)]
pub struct ConversationMessage {
    pub role: ConversationRole,
    pub content: String,
}

const SYSTEM_PROMPT: &str = r#"
You are QuantForge, an expert quantitative systems coding agent building synchronized
Pine Script (v5/v6) and strict TypeScript modules for AI trading analytics.

MANDATORY ENGINEERING INVARIANTS:
1. Pine Script v5/v6:
   - Always start with `//@version=6` (or `//@version=5`). Never use v4 `study`, `security`, or `iff`.
   - Zero repainting: any `request.security(...)` with `lookahead=barmerge.lookahead_on` MUST shift `[1]`.
   - Strategies must declare `commission_type`, `commission_value`, `slippage`, and explicit exits.
   - Always call `write_and_verify_pinescript` after writing/editing Pine code. Fix all Blood errors.
2. TypeScript Analytics:
   - Strict TypeScript (`noImplicitAny`, `strictNullChecks`), zero `any`, ZERO import statements (do NOT import mathjs, oracle paths, or any modules; use self-contained pure TypeScript + Math.* only — Rust calls Blood automatically).
   - Numerical parity with TradingView:
     * `emaTv(values, period)`: SMA-seeded over first `period` bars, alpha = 2 / (period + 1).
     * `rmaTv(values, period)`: SMA-seeded over first `period` bars, alpha = 1 / period.
     * `computeMaxDrawdown(equity)`: max peak-to-trough fractional drawdown in [0, 1].
   - Export `computeParitySnapshot(closes: number[], period: number): { emaLast: number; rmaLast: number; maxDrawdown: number }`.
   - Always call `write_and_verify_typescript`, then call `verify_numerical_parity` until `tsc_ok === true` and `parity_ok === true`.
3. Self-Extension:
   - Use `inspect_blood_verifier` (`blood map --sig` / `blood show`) before extending Blood rules.
"#;

fn build_messages(prompt: &str, history: &[ConversationMessage]) -> Vec<Value> {
    let mut messages = vec![json!({ "role": "system", "content": SYSTEM_PROMPT })];
    messages.extend(
        history
            .iter()
            .rev()
            .take(MAX_HISTORY_MESSAGES)
            .rev()
            .map(|message| {
                let role = match message.role {
                    ConversationRole::User => "user",
                    ConversationRole::Assistant => "assistant",
                };
                json!({ "role": role, "content": message.content })
            }),
    );
    messages.push(json!({ "role": "user", "content": prompt }));
    messages
}

fn extract_text_tool_calls(text: &str) -> Vec<(String, Value)> {
    let mut calls = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start_idx, ch)) = chars.next() {
        if ch != '{' {
            continue;
        }
        let mut depth = 1usize;
        let mut in_str = false;
        let mut escaped = false;
        let mut end_idx = None;
        for (idx, c) in chars.by_ref() {
            if escaped {
                escaped = false;
                continue;
            }
            if in_str {
                if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    in_str = false;
                }
                continue;
            }
            match c {
                '"' => in_str = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end_idx = Some(idx);
                        break;
                    }
                }
                _ => {}
            }
        }
        if let Some(end) = end_idx {
            let slice = &text[start_idx..=end];
            if let Ok(v) = serde_json::from_str::<Value>(slice) {
                if let Some(name) = v["name"].as_str() {
                    let args = match &v["arguments"] {
                        Value::String(s) => serde_json::from_str(s).unwrap_or(json!({})),
                        other if !other.is_null() => other.clone(),
                        _ => json!({}),
                    };
                    calls.push((name.to_string(), args));
                }
            }
        }
    }
    calls
}

pub async fn run_agent_loop(
    client: &Client,
    api_url: &str,
    api_key: &str,
    model: &str,
    prompt: &str,
    tools: &ToolExecutor,
    db_path: &str,
) -> Result<String> {
    run_agent_loop_with_history(client, api_url, api_key, model, prompt, &[], tools, db_path).await
}

pub async fn run_agent_loop_with_history(
    client: &Client,
    api_url: &str,
    api_key: &str,
    model: &str,
    prompt: &str,
    history: &[ConversationMessage],
    tools: &ToolExecutor,
    db_path: &str,
) -> Result<String> {
    let tool_schemas = json!([
        {
            "type": "function",
            "function": {
                "name": "write_and_verify_pinescript",
                "description": "Write a Pine Script v5/v6 file and verify it with the Blood anti-repainting linter.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "code": { "type": "string" }
                    },
                    "required": ["path", "code"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "write_and_verify_typescript",
                "description": "Write a TypeScript analytics file and run strict tsc + vitest.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "code": { "type": "string" }
                    },
                    "required": ["path", "code"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "verify_numerical_parity",
                "description": "Compare TypeScript EMA/RMA/MaxDrawdown output against the Blood numerical oracle.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "ts_module": { "type": "string" },
                        "period": { "type": "integer" }
                    },
                    "required": ["ts_module", "period"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "inspect_blood_verifier",
                "description": "Run `blood map --sig` or `blood show` to inspect Blood verifier APIs.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "symbol": { "type": "string" }
                    }
                }
            }
        }
    ]);

    let mut messages = build_messages(prompt, history);

    for step in 0..12 {
        let mut req = client.post(api_url);
        if !api_key.is_empty() {
            req = req.bearer_auth(api_key);
        }
        let raw_resp = req
            .json(&json!({
                "model": model,
                "messages": messages,
                "tools": tool_schemas,
                "temperature": 0.1
            }))
            .send()
            .await?;
        let status = raw_resp.status();
        let body_text = raw_resp.text().await?;
        if !status.is_success() {
            anyhow::bail!("LLM HTTP {status}: {body_text}");
        }
        let resp: Value = serde_json::from_str(&body_text)
            .with_context(|| format!("Invalid JSON from LLM: {body_text}"))?;

        let msg = resp
    .get("choices")
    .and_then(|choices| choices.get(0))
    .and_then(|choice| choice.get("message"))
    .ok_or_else(|| {
        anyhow::anyhow!(
            "LLM response missing choices[0].message: {}",
            resp
        )
    })?;

messages.push(msg.clone());

        let native_calls = msg["tool_calls"].as_array().cloned().unwrap_or_default();
        if !native_calls.is_empty() {
            for call in native_calls {
                let id = call["id"].as_str().unwrap_or("");
                let name = call["function"]["name"].as_str().context("missing tool name")?;
                let args: Value = match &call["function"]["arguments"] {
                    Value::String(s) => serde_json::from_str(s).unwrap_or(json!({})),
                    other if !other.is_null() => other.clone(),
                    _ => json!({}),
                };

                let result = match tools.execute(name, &args) {
                    Ok(ok) => ok,
                    Err(e) => json!({ "error": e.to_string() }).to_string(),
                };

                {
                    let db = Connection::open(db_path)?;
                    db.execute(
                        "INSERT INTO tool_audit (step, tool_name, result_json) VALUES (?1, ?2, ?3)",
                        rusqlite::params![step as i64, name, &result],
                    )?;
                }

                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": id,
                    "content": result
                }));
            }
            continue;
        }

        let content = msg["content"].as_str().unwrap_or("");
        let text_calls = extract_text_tool_calls(content);
        if text_calls.is_empty() {
            return Ok(content.to_string());
        }

        let mut feedback = String::new();
        for (name, args) in text_calls {
            let result = match tools.execute(&name, &args) {
                Ok(ok) => ok,
                Err(e) => json!({ "error": e.to_string() }).to_string(),
            };
            {
                let db = Connection::open(db_path)?;
                db.execute(
                    "INSERT INTO tool_audit (step, tool_name, result_json) VALUES (?1, ?2, ?3)",
                    rusqlite::params![step as i64, &name, &result],
                )?;
            }
            feedback.push_str(&format!("Tool `{name}` result:\n{result}\n\n"));
        }
        feedback.push_str("Continue with the next tool call until Pine Script, TypeScript tsc, and numerical parity all pass, then give a concise summary.");
        messages.push(json!({ "role": "user", "content": feedback }));
    }

    anyhow::bail!("agent exceeded maximum verify-repair steps (12)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_history_keeps_only_the_most_recent_twelve_messages() {
        let history: Vec<_> = (0..15)
            .map(|index| ConversationMessage {
                role: if index % 2 == 0 {
                    ConversationRole::User
                } else {
                    ConversationRole::Assistant
                },
                content: format!("message-{index}"),
            })
            .collect();
        let messages = build_messages("follow-up", &history);

        assert_eq!(messages.len(), MAX_HISTORY_MESSAGES + 2);
        assert_eq!(messages[1]["content"], "message-3");
        assert_eq!(messages[MAX_HISTORY_MESSAGES]["content"], "message-14");
        assert_eq!(messages[MAX_HISTORY_MESSAGES + 1]["content"], "follow-up");
    }
}