use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CBar {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CParityResult {
    pub ema_last: f64,
    pub rma_last: f64,
    pub max_drawdown: f64,
    pub valid: u8,
}

#[cfg(feature = "blood-ffi")]
extern "C" {
    fn quant_ema_tv(ptr: *const f64, len: usize, period: u64) -> f64;
    fn quant_rma_tv(ptr: *const f64, len: usize, period: u64) -> f64;
    fn quant_max_drawdown(ptr: *const f64, len: usize) -> f64;
    fn quant_verify_causal(ptr: *const CBar, len: usize, period: u64) -> CParityResult;
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PineReport {
    pub ok: bool,
    pub error_count: u64,
    pub warning_count: u64,
    pub findings: Vec<PineFinding>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PineFinding {
    pub line: u64,
    pub severity: String,
    pub rule: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct OrderProposal {
    pub bid: f64,
    pub ask: f64,
    pub limit_price: f64,
    pub contracts: u64,
    pub open_interest: u64,
    pub dte: u64,
    pub daily_realized_pnl: f64,
    pub open_positions: u64,
    pub kill_switch_on: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RiskDecision {
    pub approved: bool,
    pub reason: String,
}

pub struct BloodBridge {
    pub verifier_dir: std::path::PathBuf,
    pub binary_path: Option<std::path::PathBuf>,
}

impl BloodBridge {
    pub fn new(verifier_dir: impl AsRef<Path>) -> Self {
        let dir = verifier_dir.as_ref().to_path_buf();
        let exe_name = format!("target/quant-verify{}", std::env::consts::EXE_SUFFIX);
        let candidate = dir.join(exe_name);
        let binary_path = if candidate.exists() { Some(candidate) } else { None };
        Self { verifier_dir: dir, binary_path }
    }

    fn run_verifier(&self, stdin_payload: &str) -> Result<String> {
        let mut child = if let Some(bin) = &self.binary_path {
            Command::new(bin)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .context("failed to spawn compiled quant-verify binary")?
        } else {
            Command::new("blood")
                .arg("run")
                .current_dir(&self.verifier_dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .context("failed to run `blood run` in quant-verify")?
        };

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_payload.as_bytes())?;
        }
        let output = child.wait_with_output()?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    pub fn verify_pinescript(&self, source: &str) -> Result<PineReport> {
        let stdout = self.run_verifier(source)?;
        let report: PineReport = serde_json::from_str(&stdout)
            .with_context(|| format!("invalid JSON from Blood verifier: {stdout}"))?;
        Ok(report)
    }

    pub fn verify_order_risk(&self, p: &OrderProposal) -> Result<RiskDecision> {
        let payload = format!(
            "RISK\nbid={:.4}\nask={:.4}\nlimit={:.4}\ncontracts={}\noi={}\ndte={}\npnl={:.4}\npos={}\nkill={}\n",
            p.bid,
            p.ask,
            p.limit_price,
            p.contracts,
            p.open_interest,
            p.dte,
            p.daily_realized_pnl,
            p.open_positions,
            if p.kill_switch_on { 1 } else { 0 }
        );
        let stdout = self.run_verifier(&payload)?;
        let decision: RiskDecision = serde_json::from_str(&stdout)
            .with_context(|| format!("invalid RiskDecision JSON from Blood: {stdout}"))?;
        Ok(decision)
    }

    pub fn inspect_symbols(&self, symbol: Option<&str>) -> Result<String> {
        let mut cmd = Command::new("blood");
        cmd.current_dir(&self.verifier_dir);
        match symbol {
            Some(sym) => { cmd.args(["show", sym, "--sig", "--callers"]); }
            None => { cmd.args(["map", "--sig"]); }
        }
        let out = cmd.output().context("failed to run blood map/show")?;
        Ok(format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ))
    }

    pub fn check_and_test(&self) -> Result<(bool, String)> {
        let check = Command::new("blood")
            .args(["--json", "check"])
            .current_dir(&self.verifier_dir)
            .output()
            .context("failed to run `blood --json check`")?;

        let check_out = String::from_utf8_lossy(&check.stdout).to_string();
        if !check.status.success() {
            return Ok((false, format!("{check_out}\n{}", String::from_utf8_lossy(&check.stderr))));
        }

        let test = Command::new("blood")
            .args(["test"])
            .current_dir(&self.verifier_dir)
            .output()
            .context("failed to run `blood test`")?;

        let combined = format!(
            "{}\n{}\n{}",
            check_out,
            String::from_utf8_lossy(&test.stdout),
            String::from_utf8_lossy(&test.stderr)
        );
        Ok((test.status.success(), combined))
    }

    pub fn oracle_metrics(&self, bars: &[CBar], period: u64) -> CParityResult {
        #[cfg(feature = "blood-ffi")]
        unsafe {
            return quant_verify_causal(bars.as_ptr(), bars.len(), period);
        }

        #[cfg(not(feature = "blood-ffi"))]
        {
            let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
            let p = period as usize;
            if p == 0 || closes.len() < p {
                return CParityResult { ema_last: 0.0, rma_last: 0.0, max_drawdown: 0.0, valid: 0 };
            }
            let seed: f64 = closes[..p].iter().sum::<f64>() / (p as f64);
            let (mut ema, mut rma) = (seed, seed);
            let (a_ema, a_rma) = (2.0 / (p as f64 + 1.0), 1.0 / (p as f64));
            for &c in &closes[p..] {
                ema = a_ema * c + (1.0 - a_ema) * ema;
                rma = a_rma * c + (1.0 - a_rma) * rma;
            }
            let (mut peak, mut max_dd) = (closes[0], 0.0_f64);
            for &eq in &closes {
                if eq > peak { peak = eq; }
                if peak > 0.0 { max_dd = max_dd.max((peak - eq) / peak); }
            }
            CParityResult { ema_last: ema, rma_last: rma, max_drawdown: max_dd, valid: 1 }
        }
    }
}