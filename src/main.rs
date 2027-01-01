mod agent;
mod blood_bridge;
mod bot;
mod tools;
mod ai_providers;
mod server;

use blood_bridge::BloodBridge;
use clap::Parser;
use rusqlite::Connection;
use std::sync::Arc;
use tools::ToolExecutor;

#[derive(Parser)]
struct Cli {
    #[arg(long, default_value = "quant-verify")]
    verifier_dir: String,
    #[arg(long, default_value = "workspace")]
    workspace_dir: String,
    #[arg(long, env = "LLM_API_URL", default_value = "http://localhost:11434/v1/chat/completions")]
    api_url: String,
    #[arg(long, env = "LLM_API_KEY", default_value = "")]
    api_key: String,
    #[arg(long, env = "MODEL", default_value = "qwen2.5-coder:7b")]
    model: String,
    #[arg(long)]
    serve: bool,
    #[arg(long, default_value = "0.0.0.0")]
    host: String,
    #[arg(long, env = "PORT", default_value_t = 10000)]
    port: u16,
    prompt: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let db_path = "quantforge_audit.db".to_string();
    {
        let db = Connection::open(&db_path)?;
        db.execute(
            "CREATE TABLE IF NOT EXISTS tool_audit (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                step INTEGER NOT NULL,
                tool_name TEXT NOT NULL,
                result_json TEXT NOT NULL,
                created_at TEXT DEFAULT CURRENT_TIMESTAMP
            )",
            [],
        )?;
    }
    bot::init_bot_tables(&db_path)?;
    let blood = BloodBridge::new(&cli.verifier_dir);

    println!("Quantforge AI Agent starting");
    println!("Blood verification disabled for AI-only mode");

    if cli.serve {
        match blood.check_and_test() {
            Ok((true, _)) => println!("Blood verifier: ready"),
            Ok((false, log)) => {
                eprintln!("WARNING: Blood verifier unavailable or failed: {log}");
                eprintln!("Trading verification is unavailable until Blood is configured.");
            }
            Err(err) => {
                eprintln!("WARNING: Blood verifier could not start: {err}");
                eprintln!("Trading verification is unavailable until Blood is configured.");
            }
        }
    } else {
        let (ok, check_log) = blood.check_and_test()?;
        anyhow::ensure!(ok, "Blood verifier self-tests failed:\n{check_log}");
    }

    let tools = ToolExecutor { workspace: cli.workspace_dir.into(), blood };
    let client = reqwest::Client::new();

    if cli.serve {
        tokio::spawn(bot::run_exit_daemon(db_path.clone()));
        let state = Arc::new(server::AppState {
            client,
            tools,
            db_path,
            default_api_url: cli.api_url,
            default_api_key: cli.api_key,
            default_model: cli.model,
        });
        server::serve_app(state, &cli.host, cli.port).await?;
    } else {
        let prompt = cli
            .prompt
            .ok_or_else(|| anyhow::anyhow!("Provide a prompt or pass --serve to launch the web UI"))?;
        let final_answer = agent::run_agent_loop(
            &client, &cli.api_url, &cli.api_key, &cli.model, &prompt, &tools, &db_path,
        ).await?;
        println!("{final_answer}");
    }
    Ok(())
}