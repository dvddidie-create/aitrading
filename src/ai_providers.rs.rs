use anyhow::{bail, Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Provider configuration for OpenAI-compatible chat-completions endpoints.
/// Native Anthropic and Gemini APIs require separate request adapters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiProvider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

impl AiProvider {
    pub fn chat_url(&self) -> String {
        format!("{}/chat/completions", self.base_url.trim_end_matches('/'))
    }

    pub async fn list_models(&self, client: &Client) -> Result<Vec<String>> {
        let url = format!("{}/models", self.base_url.trim_end_matches('/'));
        let mut request = client.get(&url);
        if !self.api_key.is_empty() {
            request = request.bearer_auth(&self.api_key);
        }
        let response = request.send().await.context("model discovery request failed")?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            bail!("model discovery failed (HTTP {}): {}", status, body);
        }
        let parsed: Value = serde_json::from_str(&body).context("invalid models response")?;
        let entries = parsed.get("data").and_then(Value::as_array)
            .context("provider did not return an OpenAI-compatible data array")?;
        let mut models: Vec<String> = entries.iter()
            .filter_map(|item| item.get("id").and_then(Value::as_str))
            .map(str::to_owned).collect();
        models.sort_unstable();
        models.dedup();
        Ok(models)
    }
}

/// Presets are endpoints, not claims that every model works with the agent.
/// Models are discovered live and must support chat completions and tool calls.
pub fn provider_presets() -> Vec<AiProvider> {
    [
        ("openai", "OpenAI", "https://api.openai.com/v1"),
        ("openrouter", "OpenRouter", "https://openrouter.ai/api/v1"),
        ("groq", "Groq", "https://api.groq.com/openai/v1"),
        ("deepseek", "DeepSeek", "https://api.deepseek.com"),
        ("mistral", "Mistral", "https://api.mistral.ai/v1"),
        ("xai", "xAI", "https://api.x.ai/v1"),
        ("perplexity", "Perplexity", "https://api.perplexity.ai"),
        ("ollama", "Ollama (local)", "http://localhost:11434/v1"),
    ].into_iter().map(|(id, name, base_url)| AiProvider {
        id: id.into(), name: name.into(), base_url: base_url.into(),
        api_key: String::new(), model: String::new(),
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chat_url_is_normalized() {
        let mut p = provider_presets().remove(0);
        p.base_url.push('/');
        assert_eq!(p.chat_url(), "https://api.openai.com/v1/chat/completions");
    }
}
