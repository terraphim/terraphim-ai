//! Kill every process a workflow left behind in the runner's own cgroup.
//!
//! The host executor starts each step shell in a fresh process group and, on
//! timeout or cancellation, signals that group ([`super::executor`]'s
//! `ProcessGroupGuard`). A descendant that moved to another process group is
//! out of its reach. nextest does exactly that: it runs every test in its own
//! process group (`nextest-runner` 0.123.0, `src/runner/unix.rs:32-33`,
//! `cmd.process_group(0)`). On 2026-12-03 a hung test and the server it had
//! spawned survived a step timeout this way and ran for 31 hours (#3688).
//!
//! Process groups and sessions can be left; a cgroup cannot be left without
//! write access to another cgroup. When the runner runs as a systemd service,
//! its unit's cgroup holds the runner and everything it ever started, so
//! "everything in the cgroup except the runner" is exactly the set of
//! leftovers. Reading `cgroup.procs` and calling `kill(2)` needs no cgroup
//! writes, so it works for an ordinary `systemd --user` unit without
//! `Delegate=yes`. (Per-step child cgroups or `cgroup.kill` would need
//! delegation, would hide running steps from busy checks that count the unit's
//! `cgroup.procs`, and `cgroup.kill` on the unit cgroup kills the runner too.)
//!
//! This is only safe when nothing else shares the cgroup, so
//! [`UnitCgroup::detect`] fails closed. It arms only when this process's
//! parent is outside the cgroup and, at the moment it is called, the cgroup
//! lists this process and nothing else. Call it at start-up, before the
//! runner starts anything: a dedicated systemd unit then passes, while a login
//! shell, `cargo test`, a container entrypoint with helpers, or a unit with a
//! sidecar is refused. The runner binary also requires an explicit opt-in
//! (`RUNNER_CGROUP_CLEANUP=1`), so a deployment that cannot promise a
//! dedicated cgroup never arms it.

use std::path::PathBuf;

/// The runner's own cgroup, armed for [`UnitCgroup::kill_all_but_self`].
#[derive(Debug, Clone)]
pub struct UnitCgroup {
    /// The `0::<path>` line from `/proc/self/cgroup`; a process belongs to the
    /// cgroup when its own `/proc/<pid>/cgroup` holds the same line.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    membership: String,
    /// `/sys/fs/cgroup<path>/cgroup.procs`.
    procs: PathBuf,
}

/// The cgroup v2 path in `/proc/<pid>/cgroup` content: the `0::<path>` line.
pub fn cgroup_v2_path(proc_cgroup: &str) -> Option<&str> {
    proc_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .filter(|path| path.starts_with('/'))
}

/// The PIDs listed in a `cgroup.procs` file.
pub fn parse_procs(text: &str) -> Vec<u32> {
    text.lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

impl UnitCgroup {
    /// Arm cleanup for this process's cgroup, or say why it is refused.
    ///
    /// Refused when there is no cgroup v2 membership, when this process's
    /// parent is in the same cgroup (so it is shared with whatever started
    /// us), or when the cgroup lists any process other than this one. Call it
    /// before starting any child process.
    pub fn detect() -> Result<Self, String> {
        Self::detect_impl()
    }

    #[cfg(target_os = "linux")]
    fn detect_impl() -> Result<Self, String> {
        let own = std::fs::read_to_string("/proc/self/cgroup")
            .map_err(|error| format!("read /proc/self/cgroup: {error}"))?;
        let path = cgroup_v2_path(&own)
            .ok_or_else(|| "no cgroup v2 membership in /proc/self/cgroup".to_string())?;
        let procs = PathBuf::from("/sys/fs/cgroup")
            .join(path.trim_start_matches('/'))
            .join("cgroup.procs");
        let members = parse_procs(
            &std::fs::read_to_string(&procs)
                .map_err(|error| format!("read {}: {error}", procs.display()))?,
        );
        let pid = std::process::id();
        let parent = std::os::unix::process::parent_id();
        if members.contains(&parent) {
            return Err(format!(
                "parent process {parent} shares cgroup {path}; this process is not its \
                 main process, so the cgroup may hold processes that are not ours"
            ));
        }
        if members != [pid] {
            return Err(format!(
                "{} lists {members:?}, not only this process ({pid}); the cgroup is \
                 not dedicated to it",
                procs.display()
            ));
        }
        Ok(Self {
            membership: format!("0::{path}"),
            procs,
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn detect_impl() -> Result<Self, String> {
        Err("cgroup cleanup needs Linux cgroup v2".to_string())
    }

    /// The `cgroup.procs` file this cleanup reads.
    pub fn procs_path(&self) -> &std::path::Path {
        &self.procs
    }

    /// SIGKILL every process in the cgroup except this one, until none is
    /// left. Returns how many distinct processes were signalled, or an error
    /// naming the survivors if the cgroup does not empty.
    ///
    /// Each PID is pinned with a pidfd and its membership re-checked before the
    /// signal, so a PID that exited and was reused by a process outside the
    /// cgroup is never signalled.
    pub fn kill_all_but_self(&self) -> Result<usize, String> {
        self.kill_impl()
    }

    #[cfg(target_os = "linux")]
    fn kill_impl(&self) -> Result<usize, String> {
        // Killed processes leave `cgroup.procs` once they are dead, which takes
        // a moment after SIGKILL. A process forking while we read gets another
        // round. 200 rounds of 10ms bound the wait at about two seconds.
        const ROUNDS: usize = 200;
        let own = std::process::id();
        let mut signalled = std::collections::BTreeSet::new();
        let mut others = Vec::new();
        for _ in 0..ROUNDS {
            let text = std::fs::read_to_string(&self.procs)
                .map_err(|error| format!("read {}: {error}", self.procs.display()))?;
            others = parse_procs(&text)
                .into_iter()
                .filter(|pid| *pid != own)
                .collect();
            if others.is_empty() {
                return Ok(signalled.len());
            }
            for pid in &others {
                if kill_if_member(*pid, &self.membership) {
                    signalled.insert(*pid);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Err(format!(
            "{} still lists {others:?} after {ROUNDS} kill rounds",
            self.procs.display()
        ))
    }

    #[cfg(not(target_os = "linux"))]
    fn kill_impl(&self) -> Result<usize, String> {
        Err("cgroup cleanup needs Linux cgroup v2".to_string())
    }
}

/// SIGKILL `pid` if it is still a member of the cgroup named by `membership`.
#[cfg(target_os = "linux")]
fn kill_if_member(pid: u32, membership: &str) -> bool {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::io::AsRawFd;

    let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor or
    // -1; no memory is passed.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, raw_pid, 0) };
    if fd < 0 {
        return false;
    }
    // SAFETY: pidfd_open returned a fresh descriptor that nothing else owns.
    let pidfd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    // The pidfd now names one process for good. If `pid` was reused before
    // pidfd_open, /proc shows the new process, whose membership is checked
    // here; if the pinned process exits and its pid is reused afterwards, the
    // signal below goes to the pidfd's dead process and fails harmlessly.
    let member = std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .map(|text| text.lines().any(|line| line == membership))
        .unwrap_or(false);
    if !member {
        return false;
    }
    // SAFETY: pidfd_send_signal(pidfd, sig, info = NULL, flags = 0) reads no
    // memory when `info` is null.
    let sent = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            libc::SIGKILL,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    sent == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_v2_line_and_ignores_v1_controllers() {
        let text = "12:pids:/user.slice\n0::/user.slice/user-1000.slice/user@1000.service/app.slice/terraphim-gitea-runner-2.service\n";
        assert_eq!(
            cgroup_v2_path(text),
            Some(
                "/user.slice/user-1000.slice/user@1000.service/app.slice/terraphim-gitea-runner-2.service"
            )
        );
        assert_eq!(cgroup_v2_path("12:pids:/user.slice\n"), None);
        assert_eq!(cgroup_v2_path("0::relative\n"), None);
    }

    #[test]
    fn parses_cgroup_procs() {
        assert_eq!(
            parse_procs("770306\n794231\n\n794402\n"),
            vec![770306, 794231, 794402]
        );
        assert!(parse_procs("").is_empty());
    }

    /// `cargo test` and nextest run this test binary as a child of a process
    /// in the same cgroup, so arming must be refused here. This is the guard
    /// that stops the cleanup from killing the processes of whoever runs the
    /// tests (a CI runner, a login session).
    #[cfg(target_os = "linux")]
    #[test]
    fn refuses_to_arm_when_the_parent_shares_the_cgroup() {
        let own = std::fs::read_to_string("/proc/self/cgroup").expect("read /proc/self/cgroup");
        let Some(path) = cgroup_v2_path(&own) else {
            // No v2 membership: detect must refuse for that reason instead.
            assert!(UnitCgroup::detect().is_err());
            return;
        };
        let procs = PathBuf::from("/sys/fs/cgroup")
            .join(path.trim_start_matches('/'))
            .join("cgroup.procs");
        let members = parse_procs(&std::fs::read_to_string(&procs).unwrap_or_default());
        let parent = std::os::unix::process::parent_id();
        let detected = UnitCgroup::detect();
        if members.contains(&parent) {
            let reason = detected.expect_err("a shared cgroup must not arm the cleanup");
            assert!(reason.contains("not its main process"), "{reason}");
        } else if members != [std::process::id()] {
            let reason = detected.expect_err("a cgroup with other members must not arm");
            assert!(reason.contains("not dedicated"), "{reason}");
        } else {
            // The harness itself is alone at the root of its cgroup (for
            // example a transient systemd unit): arming is correct there.
            assert!(detected.is_ok(), "{detected:?}");
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn never_arms_off_linux() {
        assert!(UnitCgroup::detect().is_err());
    }
}
