use crate::blood_bridge::{BloodBridge, CBar};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct ToolExecutor {
    pub workspace: PathBuf,
    pub blood: BloodBridge,
}

impl ToolExecutor {
    fn npx_cmd() -> &'static str {
        if cfg!(windows) { "npx.cmd" } else { "npx" }
    }

    fn safe_path(&self, rel: &str) -> Result<PathBuf> {
        let p = Path::new(rel);
        if p.is_absolute() || rel.contains("..") {
            bail!("path traversal rejected: {rel}");
        }
        Ok(self.workspace.join(p))
    }

    pub fn execute(&self, name: &str, args: &Value) -> Result<String> {
        match name {
            "write_and_verify_pinescript" => {
                let rel = args["path"].as_str().context("missing path")?;
                let code = args["code"].as_str().context("missing code")?;
                let full = self.safe_path(rel)?;
                if let Some(parent) = full.parent() { fs::create_dir_all(parent)?; }
                fs::write(&full, code)?;

                let report = self.blood.verify_pinescript(code)?;
                Ok(serde_json::to_string_pretty(&report)?)
            }
            "write_and_verify_typescript" => {
                let rel = args["path"].as_str().context("missing path")?;
                let code = args["code"].as_str().context("missing code")?;
                let full = self.safe_path(rel)?;
                if code.contains("from '") || code.contains("from \"") {
                    return Ok(serde_json::to_string_pretty(&json!({
                        "tsc_ok": false,
                        "tsc_diagnostics": "External or relative imports are disabled. Remove all import statements and write self-contained pure TypeScript using Math.* only."
                    }))?);
                }
                if let Some(parent) = full.parent() { fs::create_dir_all(parent)?; }
                fs::write(&full, code)?;
                let tsc = Command::new(Self::npx_cmd())
                    .args(["tsc", "--noEmit", "--strict"])
                    .current_dir(&self.workspace)
                    .output()
                    .context("failed to invoke tsc")?;

                let tsc_ok = tsc.status.success();
                let tsc_diag = format!(
                    "{}{}",
                    String::from_utf8_lossy(&tsc.stdout),
                    String::from_utf8_lossy(&tsc.stderr)
                );

                let test_out = if tsc_ok {
                    let vitest = Command::new(Self::npx_cmd())
                        .args(["vitest", "run"])
                        .current_dir(&self.workspace)
                        .output();
                    match vitest {
                        Ok(o) => format!(
                            "vitest_ok={}\n{}{}",
                            o.status.success(),
                            String::from_utf8_lossy(&o.stdout),
                            String::from_utf8_lossy(&o.stderr)
                        ),
                        Err(e) => format!("vitest skipped: {e}"),
                    }
                } else {
                    "vitest skipped due to tsc errors".to_string()
                };

                Ok(serde_json::to_string_pretty(&json!({
                    "tsc_ok": tsc_ok,
                    "tsc_diagnostics": tsc_diag,
                    "test_output": test_out,
                }))?)
            }
            "verify_numerical_parity" => {
                let ts_entry = args["ts_module"].as_str().context("missing ts_module")?;
                let period = args["period"].as_u64().unwrap_or(14);
                let bars = vec![
                    CBar { open: 100.0, high: 102.0, low: 99.0, close: 101.5, volume: 1200.0 },
                    CBar { open: 101.5, high: 104.0, low: 101.0, close: 103.2, volume: 1450.0 },
                    CBar { open: 103.2, high: 103.5, low: 100.2, close: 100.8, volume: 980.0 },
                    CBar { open: 100.8, high: 101.4, low: 97.5, close: 98.1, volume: 2100.0 },
                    CBar { open: 98.1, high: 100.0, low: 97.0, close: 99.7, volume: 1600.0 },
                    CBar { open: 99.7, high: 105.0, low: 99.5, close: 104.4, volume: 2400.0 },
                ];
                let oracle = self.blood.oracle_metrics(&bars, period.min(4));
                let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
                let script = format!(
                    "import {{ computeParitySnapshot }} from './{ts_entry}'; \
                     console.log(JSON.stringify(computeParitySnapshot({}, {})));",
                    serde_json::to_string(&closes)?,
                    period.min(4)
                );
                let node = Command::new(Self::npx_cmd())
                    .args(["tsx", "-e", &script])
                    .current_dir(&self.workspace)
                    .output()
                    .context("failed to execute TypeScript via tsx")?;
                let ts_json: Value = serde_json::from_slice(&node.stdout)
                    .with_context(|| format!(
                        "TS parity stdout: {} | stderr: {}",
                        String::from_utf8_lossy(&node.stdout),
                        {
                        let s = String::from_utf8_lossy(&node.stderr);
                        let tail_start = s.len().saturating_sub(600);
                        s[tail_start..].to_string()
                    }
                    ))?;

                let ema_diff = (oracle.ema_last - ts_json["emaLast"].as_f64().unwrap_or(f64::NAN)).abs();
                let rma_diff = (oracle.rma_last - ts_json["rmaLast"].as_f64().unwrap_or(f64::NAN)).abs();
                let dd_diff = (oracle.max_drawdown - ts_json["maxDrawdown"].as_f64().unwrap_or(f64::NAN)).abs();

                Ok(serde_json::to_string_pretty(&json!({
                    "parity_ok": ema_diff < 1e-9 && rma_diff < 1e-9 && dd_diff < 1e-9,
                    "blood_oracle": {
                        "ema": oracle.ema_last,
                        "rma": oracle.rma_last,
                        "max_drawdown": oracle.max_drawdown
                    },
                    "ts_actual": ts_json,
                    "max_abs_error": ema_diff.max(rma_diff).max(dd_diff)
                }))?)
            }
            "inspect_blood_verifier" => {
                let sym = args["symbol"].as_str();
                self.blood.inspect_symbols(sym)
            }
            "run_blood_check_and_tests" => {
                let (ok, out) = self.blood.check_and_test()?;
                Ok(serde_json::to_string_pretty(&json!({ "ok": ok, "output": out }))?)
            }
            _ => bail!("unknown tool: {name}"),
        }
    }
}