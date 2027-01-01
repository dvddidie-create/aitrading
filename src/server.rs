use crate::agent;
use crate::ai_providers::{self, AiProvider};
use crate::bot::{
    self, BotConfig, BotConfigUpdate, BotStatusResponse, FlowSignal, QuoteTick, SignalResponse,
};
use crate::tools::ToolExecutor;
use axum::{
    body::Body,
    extract::State,
    http::{
        header::{self, HeaderName},
        HeaderValue, Method, Request, StatusCode,
    },
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use reqwest::Client;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path, sync::Arc};

pub struct AppState {
    pub client: Client,
    pub tools: ToolExecutor,
    pub db_path: String,
    pub default_api_url: String,
    pub default_api_key: String,
    pub default_model: String,
}

#[derive(Deserialize)]
pub struct PromptRequest {
    pub prompt: String,
    #[serde(default)]
    pub history: Vec<agent::ConversationMessage>,
    pub api_url: Option<String>,
    pub api_key: Option<String>,
    pub model: Option<String>,
}

#[derive(Serialize)]
pub struct PromptResponse {
    pub ok: bool,
    pub answer: String,
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct WorkspaceFile {
    pub path: String,
    pub content: String,
}

#[derive(Serialize)]
pub struct AuditEntry {
    pub step: i64,
    pub tool_name: String,
    pub result_json: String,
    pub created_at: String,
}

fn apply_cors_headers(h: &mut axum::http::HeaderMap) {
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST, OPTIONS"));
    h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("Content-Type, Authorization"));
    h.insert(HeaderName::from_static("access-control-allow-private-network"), HeaderValue::from_static("true"));
}

async fn cors_layer(req: Request<Body>, next: Next) -> Response {
    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_cors_headers(resp.headers_mut());
        return resp;
    }
    let mut resp = next.run(req).await;
    apply_cors_headers(resp.headers_mut());
    resp
}

async fn index() -> Html<&'static str> {
    Html(include_str!("ui.html"))
}

#[derive(Deserialize)]
struct ModelsRequest {
    base_url: String,
    #[serde(default)]
    api_key: String,
}

#[derive(Serialize)]
struct ModelsResponse {
    ok: bool,
    models: Vec<String>,
    error: Option<String>,
}

async fn list_providers() -> Json<Vec<AiProvider>> {
    let mut providers = ai_providers::provider_presets();
    // Never return configured credentials to the browser.
    for provider in &mut providers { provider.api_key.clear(); }
    Json(providers)
}

async fn discover_models(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ModelsRequest>,
) -> Json<ModelsResponse> {
    // Limit requests to known provider URLs or localhost to avoid arbitrary SSRF.
    let allowed = ai_providers::provider_presets().iter().any(|p| p.base_url == req.base_url)
        || req.base_url == "http://localhost:11434/v1"
        || req.base_url == "http://127.0.0.1:11434/v1";
    if !allowed {
        return Json(ModelsResponse { ok: false, models: vec![], error: Some("Unsupported provider URL".into()) });
    }
    let provider = AiProvider { id: String::new(), name: String::new(), base_url: req.base_url, api_key: req.api_key, model: String::new() };
    match provider.list_models(&state.client).await {
        Ok(models) => Json(ModelsResponse { ok: true, models, error: None }),
        Err(err) => Json(ModelsResponse { ok: false, models: vec![], error: Some(err.to_string()) }),
    }
}

async fn handle_prompt(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PromptRequest>,
) -> Json<PromptResponse> {
    let api_url = req.api_url.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| state.default_api_url.clone());
    let api_key = req.api_key.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| state.default_api_key.clone());
    let model = req.model.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| state.default_model.clone());

    match agent::run_agent_loop_with_history(
        &state.client,
        &api_url,
        &api_key,
        &model,
        &req.prompt,
        &req.history,
        &state.tools,
        &state.db_path,
    )
    .await
    {
        Ok(answer) => Json(PromptResponse { ok: true, answer, error: None }),
        Err(e) => Json(PromptResponse { ok: false, answer: String::new(), error: Some(e.to_string()) }),
    }
}

fn collect_files(base: &Path, dir: &Path, out: &mut Vec<WorkspaceFile>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name != "node_modules" && name != ".git" { collect_files(base, &p, out); }
        } else if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            if ext == "pine" || ext == "ts" {
                if let (Ok(rel), Ok(content)) = (p.strip_prefix(base), fs::read_to_string(&p)) {
                    out.push(WorkspaceFile { path: rel.to_string_lossy().replace('\\', "/"), content });
                }
            }
        }
    }
}

async fn list_files(State(state): State<Arc<AppState>>) -> Json<Vec<WorkspaceFile>> {
    let mut files = Vec::new();
    collect_files(&state.tools.workspace, &state.tools.workspace, &mut files);
    Json(files)
}

async fn list_audit(State(state): State<Arc<AppState>>) -> Json<Vec<AuditEntry>> {
    let mut rows = Vec::new();
    if let Ok(db) = Connection::open(&state.db_path) {
        if let Ok(mut stmt) = db.prepare("SELECT step, tool_name, result_json, COALESCE(created_at, '') FROM tool_audit ORDER BY id DESC LIMIT 30") {
            if let Ok(iter) = stmt.query_map([], |r| {
                Ok(AuditEntry { step: r.get(0)?, tool_name: r.get(1)?, result_json: r.get(2)?, created_at: r.get(3)? })
            }) {
                for item in iter.flatten() { rows.push(item); }
            }
        }
    }
    Json(rows)
}

async fn flow_signal(
    State(state): State<Arc<AppState>>,
    Json(sig): Json<FlowSignal>,
) -> Result<Json<SignalResponse>, (StatusCode, String)> {
    let res = bot::ingest_flow_signal(&state.db_path, &state.tools.blood, &sig)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(res))
}

async fn bot_quote(
    State(state): State<Arc<AppState>>,
    Json(tick): Json<QuoteTick>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let updated = bot::apply_quote_tick(&state.db_path, &tick)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    bot::evaluate_exits_once(&state.db_path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "updated": updated })))
}

async fn bot_status(State(state): State<Arc<AppState>>) -> Result<Json<BotStatusResponse>, (StatusCode, String)> {
    let status = bot::get_status(&state.db_path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(status))
}

async fn bot_config(
    State(state): State<Arc<AppState>>,
    Json(u): Json<BotConfigUpdate>,
) -> Result<Json<BotConfig>, (StatusCode, String)> {
    let cfg = bot::update_config(&state.db_path, &u)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(cfg))
}

async fn bot_kill(State(state): State<Arc<AppState>>) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    bot::trigger_kill_switch(&state.db_path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "killed": true })))
}

async fn bot_reset(State(state): State<Arc<AppState>>) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    bot::reset_kill_switch(&state.db_path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "mode": "PAPER", "kill_switch": false })))
}

pub async fn serve_app(state: Arc<AppState>, host: &str, port: u16) -> anyhow::Result<()> {
    let app = Router::new()
        .route("/", get(index))
        .route("/api/prompt", post(handle_prompt))
          .route("/api/ai/providers", get(list_providers))
          .route("/api/ai/models", post(discover_models))
        .route("/api/files", get(list_files))
        .route("/api/audit", get(list_audit))
        .route("/api/flow/signal", post(flow_signal))
        .route("/api/bot/quote", post(bot_quote))
        .route("/api/bot/status", get(bot_status))
        .route("/api/bot/config", post(bot_config))
        .route("/api/bot/kill", post(bot_kill))
        .route("/api/bot/reset", post(bot_reset))
        .with_state(state)
        .layer(middleware::from_fn(cors_layer));

    let addr = format!("{host}:{port}");
    println!("QuantForge Web & Trading Bot Server running at http://{addr}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}