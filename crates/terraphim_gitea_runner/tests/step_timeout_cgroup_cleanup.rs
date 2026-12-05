//! #3688: a step that times out must not leave a descendant running, even one
//! that moved to its own process group.
//!
//! On 2026-12-03 a nextest test binary and the server it spawned survived a
//! step timeout for 31 hours: nextest runs each test in its own process group,
//! and the executor's timeout kill targets only the step shell's group.
//!
//! This test reproduces that shape with a real step: the shell starts a
//! grandchild under `setsid` (new session, so a new process group) and the
//! step times out. It runs the executor the way production runs it, as the
//! main process of its own cgroup: the test process moves itself into a fresh
//! child of its current cgroup, so its parent (cargo or nextest) is outside.
//!
//! - Control: with only the process-group guard, the grandchild survives the
//!   timeout. This proves the setup reproduces the escape.
//! - Fix: with cgroup cleanup armed, the grandchild is dead when the step
//!   returns and the cgroup lists only the test process.
//! - Refusal: while a second process shares the cgroup, `UnitCgroup::detect`
//!   refuses to arm.
//!
//! Linux only. It needs write access to its own cgroup (true under a
//! `systemd --user` service such as the native CI runners). Elsewhere it prints
//! a SKIPPED line saying why and passes; check the log for the EXECUTED line.
//!
//! This binary must hold exactly this one test: moving the process into a new
//! cgroup moves all its threads, and the cleanup kills every other process in
//! that cgroup.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use terraphim_github_runner::{
    CommandExecutor, GitHubRunnerError, HostCommandExecutor, HostVmProvider, SessionId,
    SessionManager, SessionManagerConfig, SessionStartSpec, UnitCgroup,
};

/// The test process's stay in a private child cgroup; moves back on drop.
struct PrivateCgroup {
    original_procs: PathBuf,
    dir: PathBuf,
}

impl PrivateCgroup {
    fn enter() -> Result<Self, String> {
        let own = std::fs::read_to_string("/proc/self/cgroup")
            .map_err(|error| format!("read /proc/self/cgroup: {error}"))?;
        let path = terraphim_github_runner::workflow::unit_cgroup::cgroup_v2_path(&own)
            .ok_or("no cgroup v2 membership")?;
        let original = PathBuf::from("/sys/fs/cgroup").join(path.trim_start_matches('/'));
        let dir = original.join(format!("step-cleanup-test-{}", std::process::id()));
        std::fs::create_dir(&dir)
            .map_err(|error| format!("create child cgroup {}: {error}", dir.display()))?;
        if let Err(error) = std::fs::write(dir.join("cgroup.procs"), std::process::id().to_string())
        {
            let _ = std::fs::remove_dir(&dir);
            return Err(format!("move this process into {}: {error}", dir.display()));
        }
        Ok(Self {
            original_procs: original.join("cgroup.procs"),
            dir,
        })
    }

    fn members(&self) -> Vec<u32> {
        terraphim_github_runner::workflow::unit_cgroup::parse_procs(
            &std::fs::read_to_string(self.dir.join("cgroup.procs")).expect("read cgroup.procs"),
        )
    }
}

impl Drop for PrivateCgroup {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.original_procs, std::process::id().to_string());
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// Alive means present in /proc and not a zombie.
fn alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.trim_start().chars().next());
    !matches!(state, Some('Z') | Some('X') | None)
}

/// Run one step that starts a `setsid` grandchild and outlives its timeout.
/// Returns the grandchild's PID.
async fn run_timed_out_step(unit_cgroup: Option<Arc<UnitCgroup>>, dir: &Path, label: &str) -> u32 {
    let manager =
        SessionManager::with_provider(Arc::new(HostVmProvider), SessionManagerConfig::default());
    let session = manager
        .create_session_from_spec(&SessionStartSpec {
            session_id: SessionId::new(),
            vm_type: None,
        })
        .await
        .expect("host session");
    let executor = HostCommandExecutor::new(dir).with_unit_cgroup(unit_cgroup);
    let pid_file = dir.join(format!("{label}.pid"));
    // The grandchild writes its own PID, then becomes `sleep` (same PID).
    let step = format!(
        "setsid sh -c 'echo $$ > {}; exec sleep 600' & while [ ! -s {} ]; do :; done; sleep 600",
        pid_file.display(),
        pid_file.display()
    );
    let result = executor
        .execute(&session, &step, Duration::from_secs(3), "")
        .await;
    assert!(
        matches!(result, Err(GitHubRunnerError::Timeout { .. })),
        "{label}: the step must time out, got {result:?}"
    );
    std::fs::read_to_string(&pid_file)
        .unwrap_or_else(|error| panic!("{label}: grandchild PID file: {error}"))
        .trim()
        .parse()
        .expect("grandchild PID")
}

#[tokio::test]
async fn step_timeout_kills_a_grandchild_in_its_own_process_group() {
    let cgroup = match PrivateCgroup::enter() {
        Ok(cgroup) => cgroup,
        Err(reason) => {
            eprintln!("SKIPPED step_timeout_cgroup_cleanup: {reason}");
            return;
        }
    };
    // Negative: a second process in the cgroup at start-up must refuse arming.
    let mut peer = std::process::Command::new("sleep")
        .arg("600")
        .spawn()
        .expect("spawn a peer in the private cgroup");
    let refused = UnitCgroup::detect().expect_err("a cgroup with a peer must not arm");
    assert!(refused.contains("not dedicated"), "{refused}");
    peer.kill().expect("kill peer");
    peer.wait().expect("reap peer");

    let unit_cgroup = Arc::new(UnitCgroup::detect().unwrap_or_else(|reason| {
        panic!("the test process is now the main process of its cgroup, yet: {reason}")
    }));
    let work = tempfile::tempdir().expect("temporary work dir");

    // Control: the process-group guard alone misses the setsid grandchild.
    let escaped = run_timed_out_step(None, work.path(), "control").await;
    let survived = alive(escaped);
    if survived {
        let _ = std::process::Command::new("kill")
            .args(["-9", &escaped.to_string()])
            .status();
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(escaped) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(
        survived,
        "control: grandchild {escaped} died without cgroup cleanup, so this test \
         cannot tell the fix from no fix"
    );

    // Fix: cleanup armed, the grandchild is gone when the step returns.
    let grandchild = run_timed_out_step(Some(unit_cgroup), work.path(), "armed").await;
    assert!(
        !alive(grandchild),
        "grandchild {grandchild} survived the step timeout with cgroup cleanup armed"
    );
    assert_eq!(
        cgroup.members(),
        vec![std::process::id()],
        "the cgroup must hold only the test process after the timeout"
    );
    eprintln!(
        "EXECUTED step_timeout_cgroup_cleanup: arming refused with a peer in the cgroup \
         ({refused}); control grandchild {escaped} survived the process-group kill; armed \
         grandchild {grandchild} was killed"
    );
}
