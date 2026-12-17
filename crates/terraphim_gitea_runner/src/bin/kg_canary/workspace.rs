//! Run only the operator-installed workspace helper. No task fields cross this boundary.
use std::{env, process::Stdio, time::Duration};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

const MAX_REPORT: usize = 16 * 1024;
// The helper owns cleanup and has a 760s deadline. Leave it time to exit normally.
const WATCHDOG: Duration = Duration::from_secs(800);

#[derive(Deserialize)]
struct Report {
    status: String,
    sha: String,
    tests: u64,
    restores: u8,
    seconds: f64,
    cleanup: bool,
    deps_hit: bool,
    root_hit: bool,
}

fn summary(bytes: &[u8], sha: &str) -> Result<String> {
    ensure!(bytes.len() <= MAX_REPORT, "oversized workspace report");
    let report: Report = serde_json::from_slice(bytes)?;
    ensure!(
        report.status == "passed"
            && report.sha == sha
            && report.tests > 0
            && report.restores <= 1
            && report.seconds.is_finite()
            && report.seconds > 0.0
            && report.cleanup
            && report.deps_hit
            && report.root_hit,
        "workspace evidence not verified"
    );
    // Never forward arbitrary helper output, even on success.
    Ok(format!(
        "Workspace: {} passed; seconds={:.2}; restores={}; cleanup=true; deps_hit=true; root_hit=true",
        report.tests, report.seconds, report.restores
    ))
}

pub(super) async fn run(sha: &str) -> Result<String> {
    let exe = env::current_exe()?;
    let dir = exe.parent().context("missing deployment directory")?;
    let mut child = Command::new("/usr/bin/python3")
        .args(["-B", "-s"])
        .arg(dir.join("kg_workspace.py"))
        .args(["run", sha])
        .current_dir(dir)
        .env_clear()
        .env("HOME", env::var_os("HOME").context("missing HOME")?)
        .env("PATH", "/usr/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = child.stdout.take().context("missing workspace pipe")?;
    let mut bytes = Vec::new();
    timeout(WATCHDOG, async {
        (&mut stdout)
            .take(MAX_REPORT as u64 + 1)
            .read_to_end(&mut bytes)
            .await?;
        // Drain excess output without allocating or interrupting the helper's cleanup.
        if bytes.len() > MAX_REPORT {
            tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await?;
        }
        ensure!(child.wait().await?.success(), "workspace helper failed");
        summary(&bytes, sha)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn passed() -> serde_json::Value {
        json!({"status":"passed", "sha":SHA, "tests":157, "restores":0,
            "seconds":42.75, "cleanup":true, "deps_hit":true, "root_hit":true,
            "extra":"must not be logged"})
    }

    #[test]
    fn logs_only_verified_metrics_for_both_restore_counts() {
        for restores in [0, 1] {
            let mut report = passed();
            report["restores"] = json!(restores);
            let line = summary(&serde_json::to_vec(&report).unwrap(), SHA).unwrap();
            assert!(line.contains("157 passed"));
            assert!(line.contains("42.75"));
            assert!(line.contains(&format!("restores={restores}")));
            assert!(!line.contains("must not be logged"));
        }
    }

    #[test]
    fn rejects_wrong_pin_incomplete_or_invalid_evidence() {
        for (key, value) in [
            ("status", json!("failed")),
            ("sha", json!("a".repeat(40))),
            ("tests", json!(0)),
            ("tests", json!(1.5)),
            ("restores", json!(2)),
            ("seconds", json!(-1)),
            ("cleanup", json!(false)),
            ("deps_hit", json!(false)),
            ("root_hit", json!(false)),
        ] {
            let mut report = passed();
            report[key] = value;
            assert!(summary(&serde_json::to_vec(&report).unwrap(), SHA).is_err());
            report.as_object_mut().unwrap().remove(key);
            assert!(summary(&serde_json::to_vec(&report).unwrap(), SHA).is_err());
        }
        let repeated = format!("{}\n{}", passed(), passed());
        assert!(summary(repeated.as_bytes(), SHA).is_err());
        assert!(summary(&vec![b' '; MAX_REPORT + 1], SHA).is_err());
    }
}
