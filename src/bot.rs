use crate::blood_bridge::{BloodBridge, OrderProposal};
use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub struct FlowSignal {
    pub symbol: String,
    pub option_type: String,
    pub strike: f64,
    pub expiration: String,
    pub dte: Option<u64>,
    pub side: Option<String>,
    pub premium: f64,
    pub volume: u64,
    pub open_interest: u64,
    pub bid: f64,
    pub ask: f64,
    pub iv: Option<f64>,
    pub delta: Option<f64>,
    pub sentiment: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct QuoteTick {
    pub symbol: String,
    pub option_type: String,
    pub strike: f64,
    pub expiration: String,
    pub mark: f64,
}

#[derive(Debug, Deserialize)]
pub struct BotConfigUpdate {
    pub take_profit_pct: Option<f64>,
    pub stop_loss_pct: Option<f64>,
    pub trailing_trigger_pct: Option<f64>,
    pub trailing_floor_pct: Option<f64>,
    pub min_premium: Option<f64>,
    pub min_vol_oi: Option<f64>,
    pub max_notional: Option<f64>,
    pub mode: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct BotConfig {
    pub mode: String,
    pub kill_switch: bool,
    pub take_profit_pct: f64,
    pub stop_loss_pct: f64,
    pub trailing_trigger_pct: f64,
    pub trailing_floor_pct: f64,
    pub min_premium: f64,
    pub min_vol_oi: f64,
    pub max_notional: f64,
}

#[derive(Debug, Serialize)]
pub struct BotPosition {
    pub id: i64,
    pub symbol: String,
    pub option_type: String,
    pub strike: f64,
    pub expiration: String,
    pub entry_price: f64,
    pub mark_price: f64,
    pub peak_price: f64,
    pub contracts: i64,
    pub status: String,
    pub exit_reason: String,
    pub realized_pnl: f64,
    pub unrealized_pnl: f64,
    pub opened_at: String,
    pub closed_at: String,
}

#[derive(Debug, Serialize)]
pub struct FlowDecisionRow {
    pub id: i64,
    pub symbol: String,
    pub option_type: String,
    pub strike: f64,
    pub expiration: String,
    pub premium: f64,
    pub decision: String,
    pub reason: String,
    pub created_at: String,
}

#[derive(Debug, Serialize)]
pub struct SignalResponse {
    pub accepted: bool,
    pub reason: String,
    pub position_id: Option<i64>,
    pub mode: String,
    pub limit_price: f64,
    pub contracts: u64,
}

#[derive(Debug, Serialize)]
pub struct BotStatusResponse {
    pub config: BotConfig,
    pub daily_realized_pnl: f64,
    pub open_count: usize,
    pub positions: Vec<BotPosition>,
    pub recent_flow: Vec<FlowDecisionRow>,
}

pub fn init_bot_tables(db_path: &str) -> Result<()> {
    let db = Connection::open(db_path)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS bot_config (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            mode TEXT NOT NULL DEFAULT 'PAPER',
            kill_switch INTEGER NOT NULL DEFAULT 0,
            take_profit_pct REAL NOT NULL DEFAULT 0.40,
            stop_loss_pct REAL NOT NULL DEFAULT 0.25,
            trailing_trigger_pct REAL NOT NULL DEFAULT 0.20,
            trailing_floor_pct REAL NOT NULL DEFAULT 0.05,
            min_premium REAL NOT NULL DEFAULT 25000.0,
            min_vol_oi REAL NOT NULL DEFAULT 1.5,
            max_notional REAL NOT NULL DEFAULT 600.0
        );
        INSERT OR IGNORE INTO bot_config (id) VALUES (1);

        CREATE TABLE IF NOT EXISTS bot_positions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            symbol TEXT NOT NULL,
            option_type TEXT NOT NULL,
            strike REAL NOT NULL,
            expiration TEXT NOT NULL,
            entry_price REAL NOT NULL,
            mark_price REAL NOT NULL,
            peak_price REAL NOT NULL,
            contracts INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'OPEN',
            exit_reason TEXT NOT NULL DEFAULT '',
            realized_pnl REAL NOT NULL DEFAULT 0.0,
            opened_at TEXT DEFAULT CURRENT_TIMESTAMP,
            closed_at TEXT DEFAULT ''
        );

        CREATE TABLE IF NOT EXISTS flow_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            symbol TEXT NOT NULL,
            option_type TEXT NOT NULL,
            strike REAL NOT NULL,
            expiration TEXT NOT NULL,
            premium REAL NOT NULL,
            decision TEXT NOT NULL,
            reason TEXT NOT NULL,
            created_at TEXT DEFAULT CURRENT_TIMESTAMP
        );",
    )?;
    Ok(())
}

fn load_config(db: &Connection) -> Result<BotConfig> {
    let cfg = db.query_row(
        "SELECT mode, kill_switch, take_profit_pct, stop_loss_pct, trailing_trigger_pct, \
         trailing_floor_pct, min_premium, min_vol_oi, max_notional FROM bot_config WHERE id = 1",
        [],
        |r| {
            Ok(BotConfig {
                mode: r.get(0)?,
                kill_switch: r.get::<_, i64>(1)? != 0,
                take_profit_pct: r.get(2)?,
                stop_loss_pct: r.get(3)?,
                trailing_trigger_pct: r.get(4)?,
                trailing_floor_pct: r.get(5)?,
                min_premium: r.get(6)?,
                min_vol_oi: r.get(7)?,
                max_notional: r.get(8)?,
            })
        },
    )?;
    Ok(cfg)
}

pub fn ingest_flow_signal(
    db_path: &str,
    blood: &BloodBridge,
    sig: &FlowSignal,
) -> Result<SignalResponse> {
    let (cfg, daily_pnl, open_count) = {
        let db = Connection::open(db_path)?;
        let cfg = load_config(&db)?;
        let pnl: f64 = db.query_row(
            "SELECT COALESCE(SUM(realized_pnl), 0.0) FROM bot_positions WHERE status = 'CLOSED'",
            [],
            |r| r.get(0),
        )?;
        let cnt: i64 = db.query_row(
            "SELECT COUNT(*) FROM bot_positions WHERE status = 'OPEN'",
            [],
            |r| r.get(0),
        )?;
        (cfg, pnl, cnt.max(0) as u64)
    };

    let mut reject_reason: Option<String> = None;
    let vol_oi = if sig.open_interest > 0 {
        sig.volume as f64 / sig.open_interest as f64
    } else {
        0.0
    };

    if cfg.kill_switch || cfg.mode == "KILLED" {
        reject_reason = Some("KILL_SWITCH_ACTIVE".into());
    } else if sig.premium < cfg.min_premium {
        reject_reason = Some(format!("PREMIUM_BELOW_MIN ({:.0} < {:.0})", sig.premium, cfg.min_premium));
    } else if vol_oi < cfg.min_vol_oi {
        reject_reason = Some(format!("VOL_OI_TOO_LOW ({vol_oi:.2} < {:.2})", cfg.min_vol_oi));
    } else if let Some(d) = sig.delta {
        let abs_d = d.abs();
        if !(0.20..=0.65).contains(&abs_d) {
            reject_reason = Some(format!("DELTA_OUT_OF_RANGE ({abs_d:.2})"));
        }
    }

    let limit_price = ((sig.bid + sig.ask) * 0.5 * 100.0).round() / 100.0;
    let contracts = if limit_price > 0.0 {
        ((cfg.max_notional / (limit_price * 100.0)).floor() as u64).clamp(1, 5)
    } else {
        0
    };

    if reject_reason.is_none() {
        let proposal = OrderProposal {
            bid: sig.bid,
            ask: sig.ask,
            limit_price,
            contracts,
            open_interest: sig.open_interest,
            dte: sig.dte.unwrap_or(14),
            daily_realized_pnl: daily_pnl,
            open_positions: open_count,
            kill_switch_on: cfg.kill_switch,
        };
        let decision = blood.verify_order_risk(&proposal)?;
        if !decision.approved {
            reject_reason = Some(format!("BLOOD_GATE: {}", decision.reason));
        }
    }

    let db = Connection::open(db_path)?;
    if let Some(reason) = reject_reason {
        db.execute(
            "INSERT INTO flow_events (symbol, option_type, strike, expiration, premium, decision, reason) \
             VALUES (?1, ?2, ?3, ?4, ?5, 'REJECTED', ?6)",
            rusqlite::params![
                sig.symbol.to_uppercase(),
                sig.option_type.to_uppercase(),
                sig.strike,
                sig.expiration,
                sig.premium,
                &reason
            ],
        )?;
        return Ok(SignalResponse {
            accepted: false,
            reason,
            position_id: None,
            mode: cfg.mode,
            limit_price,
            contracts,
        });
    }

    db.execute(
        "INSERT INTO bot_positions (symbol, option_type, strike, expiration, entry_price, mark_price, peak_price, contracts, status) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?5, ?6, 'OPEN')",
        rusqlite::params![
            sig.symbol.to_uppercase(),
            sig.option_type.to_uppercase(),
            sig.strike,
            sig.expiration,
            limit_price,
            contracts as i64
        ],
    )?;
    let pos_id = db.last_insert_rowid();
    let ok_reason = format!("ENTERED_{}_AT_{limit_price:.2}", cfg.mode);
    db.execute(
        "INSERT INTO flow_events (symbol, option_type, strike, expiration, premium, decision, reason) \
         VALUES (?1, ?2, ?3, ?4, ?5, 'ENTERED', ?6)",
        rusqlite::params![
            sig.symbol.to_uppercase(),
            sig.option_type.to_uppercase(),
            sig.strike,
            sig.expiration,
            sig.premium,
            &ok_reason
        ],
    )?;

    Ok(SignalResponse {
        accepted: true,
        reason: ok_reason,
        position_id: Some(pos_id),
        mode: cfg.mode,
        limit_price,
        contracts,
    })
}

pub fn apply_quote_tick(db_path: &str, tick: &QuoteTick) -> Result<usize> {
    let db = Connection::open(db_path)?;
    let changed = db.execute(
        "UPDATE bot_positions SET mark_price = ?1, peak_price = MAX(peak_price, ?1) \
         WHERE status = 'OPEN' AND symbol = ?2 AND option_type = ?3 AND ABS(strike - ?4) < 0.001 AND expiration = ?5",
        rusqlite::params![
            tick.mark,
            tick.symbol.to_uppercase(),
            tick.option_type.to_uppercase(),
            tick.strike,
            tick.expiration
        ],
    )?;
    Ok(changed)
}

pub fn evaluate_exits_once(db_path: &str) -> Result<()> {
    let db = Connection::open(db_path)?;
    let cfg = load_config(&db)?;
    let mut stmt = db.prepare(
        "SELECT id, entry_price, mark_price, peak_price, contracts FROM bot_positions WHERE status = 'OPEN'",
    )?;
    let open_rows: Vec<(i64, f64, f64, f64, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .flatten()
        .collect();
    drop(stmt);

    for (id, entry, mark, peak, contracts) in open_rows {
        let mut exit_reason: Option<&str> = None;
        if cfg.kill_switch || cfg.mode == "KILLED" {
            exit_reason = Some("KILL_SWITCH");
        } else if entry > 0.0 {
            if mark >= entry * (1.0 + cfg.take_profit_pct) {
                exit_reason = Some("TAKE_PROFIT");
            } else if mark <= entry * (1.0 - cfg.stop_loss_pct) {
                exit_reason = Some("STOP_LOSS");
            } else if peak >= entry * (1.0 + cfg.trailing_trigger_pct)
                && mark <= entry * (1.0 + cfg.trailing_floor_pct)
            {
                exit_reason = Some("TRAILING_LOCK");
            }
        }

        if let Some(reason) = exit_reason {
            let pnl = (mark - entry) * 100.0 * (contracts as f64);
            db.execute(
                "UPDATE bot_positions SET status = 'CLOSED', exit_reason = ?1, realized_pnl = ?2, closed_at = CURRENT_TIMESTAMP WHERE id = ?3",
                rusqlite::params![reason, pnl, id],
            )?;
        }
    }
    Ok(())
}

pub fn trigger_kill_switch(db_path: &str) -> Result<()> {
    {
        let db = Connection::open(db_path)?;
        db.execute("UPDATE bot_config SET kill_switch = 1, mode = 'KILLED' WHERE id = 1", [])?;
    }
    evaluate_exits_once(db_path)
}

pub fn reset_kill_switch(db_path: &str) -> Result<()> {
    let db = Connection::open(db_path)?;
    db.execute("UPDATE bot_config SET kill_switch = 0, mode = 'PAPER' WHERE id = 1", [])?;
    Ok(())
}

pub fn update_config(db_path: &str, u: &BotConfigUpdate) -> Result<BotConfig> {
    let db = Connection::open(db_path)?;
    if let Some(v) = u.take_profit_pct { db.execute("UPDATE bot_config SET take_profit_pct = ?1 WHERE id = 1", [v])?; }
    if let Some(v) = u.stop_loss_pct { db.execute("UPDATE bot_config SET stop_loss_pct = ?1 WHERE id = 1", [v])?; }
    if let Some(v) = u.trailing_trigger_pct { db.execute("UPDATE bot_config SET trailing_trigger_pct = ?1 WHERE id = 1", [v])?; }
    if let Some(v) = u.trailing_floor_pct { db.execute("UPDATE bot_config SET trailing_floor_pct = ?1 WHERE id = 1", [v])?; }
    if let Some(v) = u.min_premium { db.execute("UPDATE bot_config SET min_premium = ?1 WHERE id = 1", [v])?; }
    if let Some(v) = u.min_vol_oi { db.execute("UPDATE bot_config SET min_vol_oi = ?1 WHERE id = 1", [v])?; }
    if let Some(v) = u.max_notional { db.execute("UPDATE bot_config SET max_notional = ?1 WHERE id = 1", [v])?; }
    if let Some(ref m) = u.mode {
        if m == "PAPER" {
            db.execute("UPDATE bot_config SET mode = 'PAPER', kill_switch = 0 WHERE id = 1", [])?;
        }
    }
    load_config(&db)
}

pub fn get_status(db_path: &str) -> Result<BotStatusResponse> {
    let db = Connection::open(db_path)?;
    let config = load_config(&db)?;
    let daily_realized_pnl: f64 = db.query_row(
        "SELECT COALESCE(SUM(realized_pnl), 0.0) FROM bot_positions WHERE status = 'CLOSED'",
        [],
        |r| r.get(0),
    )?;

    let mut pos_stmt = db.prepare(
        "SELECT id, symbol, option_type, strike, expiration, entry_price, mark_price, peak_price, \
         contracts, status, exit_reason, realized_pnl, COALESCE(opened_at, ''), COALESCE(closed_at, '') \
         FROM bot_positions ORDER BY id DESC LIMIT 25",
    )?;
    let positions: Vec<BotPosition> = pos_stmt
        .query_map([], |r| {
            let entry: f64 = r.get(5)?;
            let mark: f64 = r.get(6)?;
            let contracts: i64 = r.get(8)?;
            let status: String = r.get(9)?;
            let unrealized = if status == "OPEN" {
                (mark - entry) * 100.0 * (contracts as f64)
            } else {
                0.0
            };
            Ok(BotPosition {
                id: r.get(0)?,
                symbol: r.get(1)?,
                option_type: r.get(2)?,
                strike: r.get(3)?,
                expiration: r.get(4)?,
                entry_price: entry,
                mark_price: mark,
                peak_price: r.get(7)?,
                contracts,
                status,
                exit_reason: r.get(10)?,
                realized_pnl: r.get(11)?,
                unrealized_pnl: unrealized,
                opened_at: r.get(12)?,
                closed_at: r.get(13)?,
            })
        })?
        .flatten()
        .collect();

    let open_count = positions.iter().filter(|p| p.status == "OPEN").count();

    let mut flow_stmt = db.prepare(
        "SELECT id, symbol, option_type, strike, expiration, premium, decision, reason, COALESCE(created_at, '') \
         FROM flow_events ORDER BY id DESC LIMIT 20",
    )?;
    let recent_flow: Vec<FlowDecisionRow> = flow_stmt
        .query_map([], |r| {
            Ok(FlowDecisionRow {
                id: r.get(0)?,
                symbol: r.get(1)?,
                option_type: r.get(2)?,
                strike: r.get(3)?,
                expiration: r.get(4)?,
                premium: r.get(5)?,
                decision: r.get(6)?,
                reason: r.get(7)?,
                created_at: r.get(8)?,
            })
        })?
        .flatten()
        .collect();

    Ok(BotStatusResponse {
        config,
        daily_realized_pnl,
        open_count,
        positions,
        recent_flow,
    })
}

pub async fn run_exit_daemon(db_path: String) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(3));
    loop {
        interval.tick().await;
        if let Err(e) = evaluate_exits_once(&db_path) {
            eprintln!("exit daemon error: {e}");
        }
    }
}