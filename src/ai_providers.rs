use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiProvider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

#[derive(Debug, Deserialize)]
struct ModelsResponse {
    data: Vec<ModelInfo>,
}

#[derive(Debug, Deserialize)]
struct ModelInfo {
    id: String,
}

impl AiProvider {
    pub async fn list_models(
        &self,
        client: &reqwest::Client,
    ) -> anyhow::Result<Vec<String>> {
        let base = self.base_url.trim_end_matches('/');

        let url = if base.ends_with("/chat/completions") {
            format!(
                "{}/models",
                base.trim_end_matches("/chat/completions")
            )
        } else {
            format!("{}/models", base)
        };

        let mut request = client.get(&url);

        if !self.api_key.is_empty() {
            request = request.bearer_auth(&self.api_key);
        }

        let response = request
            .send()
            .await?
            .error_for_status()?;

        let models: ModelsResponse = response.json().await?;

        Ok(models.data.into_iter().map(|m| m.id).collect())
    }
}

pub fn provider_presets() -> Vec<AiProvider> {
    vec![
        AiProvider {
            id: "ollama".to_string(),
            name: "Ollama (Local)".to_string(),
            base_url: "http://localhost:11434/v1".to_string(),
            api_key: String::new(),
            model: "qwen2.5-coder:7b".to_string(),
        },
        AiProvider {
            id: "openai".to_string(),
            name: "OpenAI".to_string(),
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: String::new(),
            model: String::new(),
        },
        AiProvider {
            id: "anthropic".to_string(),
            name: "Anthropic".to_string(),
            base_url: "https://api.anthropic.com/v1".to_string(),
            api_key: String::new(),
            model: String::new(),
        },
        AiProvider {
            id: "gemini".to_string(),
            name: "Google Gemini".to_string(),
            base_url: "https://generativelanguage.googleapis.com/v1beta/openai".to_string(),
            api_key: String::new(),
            model: String::new(),
        },
    ]
}