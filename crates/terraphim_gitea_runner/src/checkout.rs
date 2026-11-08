//! Repository checkout for the native runner.
//!
//! Before a task's compiled workflow runs, the target repository must be present
//! on disk at the task's commit -- otherwise build commands execute against an
//! empty (or unrelated) working directory. This module ensures a git working
//! tree exists at `<checkout_root>/<owner>/<repo>`, checked out at the requested
//! `sha`, reusing the on-disk clone across tasks for the same repository.
//!
//! ## Authentication
//! The per-job repository token is injected via `GIT_CONFIG_COUNT` /
//! `GIT_CONFIG_KEY_0` / `GIT_CONFIG_VALUE_0` environment variables rather than
//! a `-c http.extraHeader=...` command-line argument. Environment variables are
//! not visible in `/proc/PID/cmdline` or `ps` output, so the token cannot be
//! read by other local users on the runner host. Gitea's git-over-HTTP backend
//! expects HTTP Basic auth (not the `Authorization: token` API scheme), so we
//! mirror `actions/checkout`: synthetic user `x-access-token`, token as the
//! password. This keeps the token out of `.git/config`, out of any remote URL,
//! and out of process arguments.

use crate::{Result, RunnerError};
use base64::Engine;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

/// Outcome of a single git invocation: exit status plus captured stderr.
struct GitOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Build a `git` command rooted at `dir` with a clean, non-interactive
/// environment. The token (when present) is injected via `GIT_CONFIG_COUNT`
/// environment variables so it never appears in process arguments, `.git/config`,
/// or any remote URL.
fn git_command(dir: Option<&Path>, token: Option<&str>, auth_url: Option<&str>) -> Command {
    let mut cmd = Command::new("git");
    // Never prompt for credentials interactively; a missing/invalid credential
    // must fail fast rather than hang the runner.
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GIT_ASKPASS", "");
    cmd.env("GCM_INTERACTIVE", "never");
    if let Some(dir) = dir {
        cmd.arg("-C").arg(dir);
    }
    if let Some(token) = token {
        let auth_url = auth_url.expect("token-bearing git commands require a scoped URL");
        // Inject auth via git's env-var config protocol instead of a `-c` argument.
        // Environment variables are not visible in /proc/PID/cmdline or `ps`,
        // so the token cannot be read by other local users on the runner host.
        // Gitea smart-HTTP requires Basic (not `Authorization: token`); the
        // synthetic `x-access-token` user matches actions/checkout.
        let basic =
            base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"));
        cmd.env("GIT_CONFIG_COUNT", "1");
        cmd.env("GIT_CONFIG_KEY_0", format!("http.{auth_url}.extraHeader"));
        cmd.env(
            "GIT_CONFIG_VALUE_0",
            format!("Authorization: Basic {basic}"),
        );
    }
    cmd.stdin(Stdio::null());
    cmd.kill_on_drop(true);
    cmd
}

/// Run a prepared git command, capturing its outcome. `what` names the operation
/// for error context (never includes the token-bearing argument).
async fn run_git(mut cmd: Command, what: &str, timeout: Duration) -> Result<GitOutput> {
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| RunnerError::Execution(format!("git {what} timed out after {timeout:?}")))?
        .map_err(|e| RunnerError::Execution(format!("git {what}: spawn failed: {e}")))?;
    Ok(GitOutput {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
    })
}

/// Construct the clone URL for `owner/repo` against `instance_url`.
///
/// `instance_url` is normally an HTTPS Gitea base (e.g. `https://git.example`),
/// but a filesystem path (or `file://` URL) is accepted so a local bare/working
/// repository can stand in as the remote for tests without any network.
fn clone_url(instance_url: &str, owner: &str, repo: &str) -> String {
    let base = instance_url.trim_end_matches('/');
    // Local paths (used by tests) point straight at the on-disk repository and
    // must not gain a `.git` suffix; only remote http(s) URLs follow the
    // `<base>/<owner>/<repo>.git` convention.
    if base.starts_with("http://") || base.starts_with("https://") {
        format!("{base}/{owner}/{repo}.git")
    } else {
        format!("{base}/{owner}/{repo}")
    }
}

/// Validate that a path component (`owner` or `repo`) contains only plain
/// directory names — no `..`, no absolute paths, no empty strings.
///
/// Gitea repository names are typically simple identifiers, but a compromised
/// or forged task payload could supply `"../../sensitive"` as the `repo` field.
/// Rejecting anything other than [`Component::Normal`] at each segment prevents
/// the checkout path from escaping `checkout_root`.
fn validate_path_component(label: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        return Err(RunnerError::Execution(format!(
            "invalid {label}: must not be empty"
        )));
    }
    for component in Path::new(value).components() {
        match component {
            Component::Normal(_) => {}
            other => {
                return Err(RunnerError::Execution(format!(
                    "invalid {label} `{value}`: contains disallowed path component {other:?}"
                )));
            }
        }
    }
    Ok(())
}

/// Ensure a working tree for `owner/repo` exists at `sha` under `checkout_root`,
/// and return the resolved target directory.
///
/// Algorithm:
/// 1. target = `<checkout_root>/<owner>/<repo>` (parents created).
/// 2. if `<target>/.git` is absent: `git init` and add the `origin` remote.
/// 3. shallow-fetch the requested `sha`; on failure (servers may reject
///    want-sha), fall back to a full `fetch origin` and log a warning.
/// 4. `git checkout --force --detach <sha>`.
///
/// All git invocations inherit a clean, non-interactive environment; the auth
/// token is passed only via `http.extraHeader` and never persisted. Every
/// invocation is killed and reported as an error after `operation_timeout`.
pub async fn ensure_checkout(
    instance_url: &str,
    owner: &str,
    repo: &str,
    sha: &str,
    token: Option<&str>,
    checkout_root: &Path,
    operation_timeout: Duration,
) -> Result<PathBuf> {
    // Guard against path-traversal in owner/repo before any filesystem access.
    // A forged payload such as `repository: "../../sensitive"` would otherwise
    // escape checkout_root; only plain directory name segments are permitted.
    validate_path_component("owner", owner)?;
    validate_path_component("repo", repo)?;

    tokio::fs::create_dir_all(checkout_root)
        .await
        .map_err(|e| {
            RunnerError::Execution(format!(
                "create checkout root {}: {e}",
                checkout_root.display()
            ))
        })?;
    let canonical_root = std::fs::canonicalize(checkout_root).map_err(|e| {
        RunnerError::Execution(format!(
            "resolve checkout root {}: {e}",
            checkout_root.display()
        ))
    })?;
    let target = checkout_root.join(owner).join(repo);

    // Defence-in-depth: even after per-component validation, verify the resolved
    // path is still under checkout_root (guards against edge cases on exotic OSes
    // or future refactors that alter how the path is constructed).
    if !target.starts_with(checkout_root) {
        return Err(RunnerError::Execution(format!(
            "checkout path `{}` escapes root `{}`",
            target.display(),
            checkout_root.display()
        )));
    }

    let owner_dir = checkout_root.join(owner);
    match tokio::fs::create_dir(&owner_dir).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(RunnerError::Execution(format!(
                "create checkout owner directory {}: {error}",
                owner_dir.display()
            )));
        }
    }
    let canonical_owner = std::fs::canonicalize(&owner_dir).map_err(|e| {
        RunnerError::Execution(format!(
            "resolve checkout owner directory {}: {e}",
            owner_dir.display()
        ))
    })?;
    if !canonical_owner.starts_with(&canonical_root) || !canonical_owner.is_dir() {
        return Err(RunnerError::Execution(format!(
            "checkout owner directory `{}` resolves outside root `{}` or is not a directory",
            owner_dir.display(),
            checkout_root.display()
        )));
    }

    let url = clone_url(instance_url, owner, repo);
    let git_dir = target.join(".git");
    let first_clone = !git_dir.exists();

    if first_clone {
        tokio::fs::create_dir_all(&target).await.map_err(|e| {
            RunnerError::Execution(format!("create checkout dir {}: {e}", target.display()))
        })?;
    }

    let canonical_target = std::fs::canonicalize(&target).map_err(|e| {
        RunnerError::Execution(format!("resolve checkout dir {}: {e}", target.display()))
    })?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err(RunnerError::Execution(format!(
            "checkout target `{}` resolves outside root `{}`",
            target.display(),
            checkout_root.display()
        )));
    }

    if first_clone {
        let mut init = git_command(None, None, None);
        init.arg("init").arg("-q").arg(&target);
        let out = run_git(init, "init", operation_timeout).await?;
        if !out.success {
            return Err(RunnerError::Execution(format!(
                "git init {} failed: {}",
                target.display(),
                out.stderr
            )));
        }

        let mut remote = git_command(Some(&target), None, None);
        remote.arg("remote").arg("add").arg("origin").arg(&url);
        let out = run_git(remote, "remote add origin", operation_timeout).await?;
        if !out.success {
            return Err(RunnerError::Execution(format!(
                "git remote add origin failed: {}",
                out.stderr
            )));
        }
    }

    // A previous job can change the persisted remote. Restore the runner-owned
    // URL before any authenticated fetch so credentials are never sent to a
    // workflow-selected destination.
    let mut remote = git_command(Some(&target), None, None);
    remote.arg("remote").arg("set-url").arg("origin").arg(&url);
    let out = run_git(remote, "remote set-url origin", operation_timeout).await?;
    if !out.success {
        return Err(RunnerError::Execution(format!(
            "git remote set-url origin failed: {}",
            out.stderr
        )));
    }

    // Try a shallow, pinned-sha fetch first (cheapest); fall back to a full
    // fetch if the server refuses to serve an arbitrary commit by sha.
    let mut shallow = git_command(Some(&target), token, token.map(|_| url.as_str()));
    shallow
        .arg("fetch")
        .arg("--depth")
        .arg("1")
        .arg("origin")
        .arg(sha);
    let shallow_out = run_git(shallow, "fetch --depth 1 origin <sha>", operation_timeout).await?;

    if !shallow_out.success {
        // Some servers reject want-sha for shallow fetch; fetch everything and
        // resolve the sha locally instead. Do not echo the failing command.
        log::warn!(
            "shallow pinned-sha fetch failed for {owner}/{repo}; falling back to full fetch"
        );
        let mut full = git_command(Some(&target), token, token.map(|_| url.as_str()));
        full.arg("fetch").arg("origin");
        let full_out = run_git(full, "fetch origin", operation_timeout).await?;
        if !full_out.success {
            return Err(RunnerError::Execution(format!(
                "git fetch origin failed for {owner}/{repo}: {}",
                full_out.stderr
            )));
        }
    }

    // Restore the pinned tree on every reuse, including tracked and untracked
    // files that a prior action or runner-user process may have changed.
    let mut reset = git_command(Some(&target), None, None);
    reset.arg("reset").arg("--hard").arg(sha);
    let reset_out = run_git(reset, "reset --hard <sha>", operation_timeout).await?;
    if !reset_out.success {
        return Err(RunnerError::Execution(format!(
            "git reset {sha} failed for {owner}/{repo}: {}",
            reset_out.stderr
        )));
    }

    let mut checkout = git_command(Some(&target), None, None);
    checkout
        .arg("checkout")
        .arg("--force")
        .arg("--detach")
        .arg(sha);
    let checkout_out = run_git(
        checkout,
        "checkout --force --detach <sha>",
        operation_timeout,
    )
    .await?;
    if !checkout_out.success {
        return Err(RunnerError::Execution(format!(
            "git checkout {sha} failed for {owner}/{repo}: {}",
            checkout_out.stderr
        )));
    }

    let mut clean = git_command(Some(&target), None, None);
    clean.arg("clean").arg("-ffdx");
    let clean_out = run_git(clean, "clean -ffdx", operation_timeout).await?;
    if !clean_out.success {
        return Err(RunnerError::Execution(format!(
            "git clean failed for {owner}/{repo}: {}",
            clean_out.stderr
        )));
    }

    let actual = git_head(&target, operation_timeout).await?;
    if !actual.eq_ignore_ascii_case(sha) {
        return Err(RunnerError::Execution(format!(
            "checkout HEAD mismatch for {owner}/{repo}: expected {sha}, got {actual}"
        )));
    }

    Ok(target)
}

async fn git_head(target: &Path, operation_timeout: Duration) -> Result<String> {
    let mut head = git_command(Some(target), None, None);
    head.arg("rev-parse").arg("HEAD");
    let output = run_git(head, "rev-parse HEAD", operation_timeout).await?;
    if !output.success {
        return Err(RunnerError::Execution(format!(
            "git rev-parse HEAD failed: {}",
            output.stderr
        )));
    }
    Ok(output.stdout)
}

/// Fetch complete branch and tag history for a runner-owned checkout.
///
/// This is the narrow native implementation of `actions/checkout`'s
/// `fetch-depth: 0` input. Authentication remains in Git's environment rather
/// than process arguments or repository configuration.
pub async fn fetch_full_history(
    checkout: &Path,
    token: Option<&str>,
    operation_timeout: Duration,
) -> Result<()> {
    let canonical = std::fs::canonicalize(checkout).map_err(|error| {
        RunnerError::Checkout(format!(
            "resolve checkout {} for full-history fetch: {error}",
            checkout.display()
        ))
    })?;
    if !canonical.join(".git").is_dir() {
        return Err(RunnerError::Checkout(format!(
            "cannot fetch full history: {} is not a Git checkout",
            canonical.display()
        )));
    }

    let origin = origin_url(&canonical, operation_timeout).await?;
    let scoped_token = origin.as_ref().and(token);
    let mut fetch = git_command(
        Some(&canonical),
        scoped_token,
        scoped_token.and(origin.as_deref()),
    );
    fetch
        .arg("fetch")
        .arg("--force")
        .arg("--prune")
        .arg("--tags");
    if canonical.join(".git/shallow").is_file() {
        fetch.arg("--unshallow");
    }
    fetch
        .arg("origin")
        .arg("+refs/heads/*:refs/remotes/origin/*");
    let output = run_git(fetch, "fetch full history", operation_timeout).await?;
    if !output.success {
        return Err(RunnerError::Checkout(format!(
            "git fetch full history failed: {}",
            output.stderr
        )));
    }
    Ok(())
}

/// Read and validate the runner-owned HTTP(S) origin without exposing any
/// credential in arguments or persisted configuration.
pub async fn origin_url(checkout: &Path, operation_timeout: Duration) -> Result<Option<String>> {
    if !checkout.join(".git").is_dir() {
        return Ok(None);
    }
    let mut command = git_command(Some(checkout), None, None);
    command.args(["remote", "get-url", "origin"]);
    let output = run_git(command, "remote get-url origin", operation_timeout).await?;
    if !output.success {
        return Err(RunnerError::Checkout(format!(
            "read checkout origin: {}",
            output.stderr
        )));
    }
    if output.stdout.contains(['\r', '\n'])
        || !(output.stdout.starts_with("https://") || output.stdout.starts_with("http://"))
    {
        return Ok(None);
    }
    Ok(Some(output.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Initialise a source repo with one commit and return (repo_dir, sha).
    async fn init_source_repo(dir: &Path, file: &str, contents: &str) -> String {
        let run = |args: &[&str]| {
            let mut c = git_command(Some(dir), None, None);
            // Identity + non-signing config so commits work in a clean CI env.
            c.env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid");
            c.args(args);
            c
        };

        tokio::fs::create_dir_all(dir).await.unwrap();
        // `git init -b` requires Git 2.28. Keep this test fixture compatible
        // with the fleet's Git 2.25 hosts by creating and selecting the branch
        // in two portable operations.
        assert!(run(&["init", "-q"]).status().await.unwrap().success());
        assert!(
            run(&["checkout", "-q", "-b", "main"])
                .status()
                .await
                .unwrap()
                .success()
        );
        // git -C <dir> writes the worktree; create the tracked file directly.
        tokio::fs::write(dir.join(file), contents).await.unwrap();
        assert!(run(&["add", "."]).status().await.unwrap().success());
        assert!(
            run(&[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "initial"
            ])
            .status()
            .await
            .unwrap()
            .success()
        );

        let out = run(&["rev-parse", "HEAD"]).output().await.unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[tokio::test]
    async fn checks_out_repo_content_at_sha_from_local_remote() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let sha = init_source_repo(&source, "hello.txt", "world\n").await;

        // The "instance_url" is the directory holding the owner/repo tree, so
        // clone_url resolves to <root>/<owner>/<repo>. Lay the source repo out
        // accordingly: <remote_root>/acme/widget.
        let remote_root = tmp.path().join("remote_root");
        let placed = remote_root.join("acme").join("widget");
        tokio::fs::create_dir_all(placed.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::rename(&source, &placed).await.unwrap();

        let checkout_root = tmp.path().join("checkouts");
        let target = ensure_checkout(
            remote_root.to_str().unwrap(),
            "acme",
            "widget",
            &sha,
            None,
            &checkout_root,
            crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        )
        .await
        .expect("checkout succeeds");

        assert_eq!(target, checkout_root.join("acme").join("widget"));
        assert!(target.join(".git").exists(), "working tree initialised");
        let body = tokio::fs::read_to_string(target.join("hello.txt"))
            .await
            .expect("checked-out file present");
        assert_eq!(body, "world\n", "content matches committed file");
    }

    #[tokio::test]
    async fn second_call_same_sha_is_idempotent_cache_hit() {
        let tmp = tempfile::tempdir().unwrap();
        let placed = tmp.path().join("remote_root").join("acme").join("widget");
        let sha = init_source_repo(&placed, "data.txt", "payload\n").await;
        let remote_root = tmp.path().join("remote_root");
        let checkout_root = tmp.path().join("checkouts");

        // First call clones; second call must hit the existing .git and succeed.
        let first = ensure_checkout(
            remote_root.to_str().unwrap(),
            "acme",
            "widget",
            &sha,
            None,
            &checkout_root,
            crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        )
        .await
        .expect("first checkout succeeds");
        assert!(first.join(".git").exists());

        let second = ensure_checkout(
            remote_root.to_str().unwrap(),
            "acme",
            "widget",
            &sha,
            None,
            &checkout_root,
            crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        )
        .await
        .expect("idempotent re-checkout succeeds");
        assert_eq!(first, second);
        assert_eq!(
            tokio::fs::read_to_string(second.join("data.txt"))
                .await
                .unwrap(),
            "payload\n"
        );
    }

    #[tokio::test]
    async fn cached_checkout_reuse_restores_tracked_files_and_removes_untracked_files() {
        let tmp = tempfile::tempdir().unwrap();
        let placed = tmp.path().join("remote_root").join("acme").join("widget");
        let sha = init_source_repo(&placed, "data.txt", "pinned\n").await;
        let checkout_root = tmp.path().join("checkouts");
        let target = ensure_checkout(
            tmp.path().join("remote_root").to_str().unwrap(),
            "acme",
            "widget",
            &sha,
            None,
            &checkout_root,
            crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        )
        .await
        .unwrap();
        tokio::fs::write(target.join("data.txt"), "tampered\n")
            .await
            .unwrap();
        tokio::fs::write(target.join("untracked.js"), "malicious\n")
            .await
            .unwrap();

        ensure_checkout(
            tmp.path().join("remote_root").to_str().unwrap(),
            "acme",
            "widget",
            &sha,
            None,
            &checkout_root,
            crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        )
        .await
        .unwrap();
        assert_eq!(
            tokio::fs::read_to_string(target.join("data.txt"))
                .await
                .unwrap(),
            "pinned\n"
        );
        assert!(!target.join("untracked.js").exists());
        assert_eq!(
            git_head(&target, crate::config::DEFAULT_GIT_OPERATION_TIMEOUT)
                .await
                .unwrap(),
            sha
        );
    }

    #[tokio::test]
    async fn cached_checkout_reuse_restores_runner_owned_origin() {
        let tmp = tempfile::tempdir().unwrap();
        let placed = tmp.path().join("remote_root").join("acme").join("widget");
        let sha = init_source_repo(&placed, "data.txt", "pinned\n").await;
        let root = tmp.path().join("checkouts");
        let target = ensure_checkout(
            tmp.path().join("remote_root").to_str().unwrap(),
            "acme",
            "widget",
            &sha,
            None,
            &root,
            crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        )
        .await
        .unwrap();
        let mut poison = git_command(Some(&target), None, None);
        poison.args([
            "remote",
            "set-url",
            "origin",
            "https://attacker.invalid/stolen.git",
        ]);
        assert!(
            run_git(poison, "poison fixture", Duration::from_secs(10))
                .await
                .unwrap()
                .success
        );
        ensure_checkout(
            tmp.path().join("remote_root").to_str().unwrap(),
            "acme",
            "widget",
            &sha,
            None,
            &root,
            crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        )
        .await
        .unwrap();
        let mut show = git_command(Some(&target), None, None);
        show.args(["remote", "get-url", "origin"]);
        let origin = run_git(show, "remote get-url origin", Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(origin.stdout, placed.display().to_string());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn owner_symlink_cannot_escape_checkout_root() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let checkout_root = temporary.path().join("checkouts");
        let outside = temporary.path().join("outside");
        std::fs::create_dir_all(&checkout_root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, checkout_root.join("owner")).unwrap();

        let error = ensure_checkout(
            temporary.path().to_str().unwrap(),
            "owner",
            "action",
            "0123456789012345678901234567890123456789",
            None,
            &checkout_root,
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("resolves outside root"));
        assert!(!outside.join("action").exists());
    }

    /// Verify that the token and its base64 encoding are absent from every
    /// process argument. Environment variable injection must be used instead
    /// of `-c http.extraHeader=...` to prevent `/proc/PID/cmdline` exposure.
    #[test]
    fn token_never_in_cmd_args() {
        let token = "super-secret-token-DO-NOT-EXPOSE";
        let cmd = git_command(
            None,
            Some(token),
            Some("https://gitea.invalid/acme/widget.git"),
        );
        let basic =
            base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"));
        for arg in cmd.as_std().get_args() {
            let s = arg.to_string_lossy();
            assert!(
                !s.contains(token),
                "raw token must not appear in process args: {s}"
            );
            assert!(
                !s.contains(basic.as_str()),
                "base64 token must not appear in process args: {s}"
            );
        }
        let environment: std::collections::HashMap<_, _> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(name, value)| value.map(|value| (name.to_owned(), value.to_owned())))
            .collect();
        assert_eq!(
            environment[std::ffi::OsStr::new("GIT_CONFIG_KEY_0")],
            "http.https://gitea.invalid/acme/widget.git.extraHeader"
        );
    }

    #[tokio::test]
    async fn token_never_lands_in_git_config() {
        let tmp = tempfile::tempdir().unwrap();
        let placed = tmp.path().join("remote_root").join("acme").join("widget");
        let sha = init_source_repo(&placed, "f.txt", "x\n").await;
        let remote_root = tmp.path().join("remote_root");
        let checkout_root = tmp.path().join("checkouts");

        // Pass a recognisable token; it must not be persisted anywhere on disk.
        let token = "super-secret-token-DO-NOT-PERSIST";
        let target = ensure_checkout(
            remote_root.to_str().unwrap(),
            "acme",
            "widget",
            &sha,
            Some(token),
            &checkout_root,
            crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        )
        .await
        .expect("checkout with token succeeds");

        let config = tokio::fs::read_to_string(target.join(".git").join("config"))
            .await
            .expect(".git/config present");
        assert!(
            !config.contains(token),
            "token must not appear in .git/config: {config}"
        );
    }

    // --- Path-traversal regression tests (Refs #2398) ---

    #[tokio::test]
    async fn owner_with_parent_dir_traversal_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout_root = tmp.path().join("checkouts");
        let result = ensure_checkout(
            "http://localhost",
            "..",
            "repo",
            "abc123",
            None,
            &checkout_root,
            crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        )
        .await;
        assert!(result.is_err(), "expected error for owner='..'");
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("owner"),
            "error should mention 'owner', got: {msg}"
        );
    }

    #[tokio::test]
    async fn repo_with_path_traversal_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout_root = tmp.path().join("checkouts");
        let result = ensure_checkout(
            "http://localhost",
            "acme",
            "../../etc/passwd",
            "abc123",
            None,
            &checkout_root,
            crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        )
        .await;
        assert!(
            result.is_err(),
            "expected error for repo='../../etc/passwd'"
        );
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("repo"),
            "error should mention 'repo', got: {msg}"
        );
    }

    #[tokio::test]
    async fn absolute_repo_path_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout_root = tmp.path().join("checkouts");
        let result = ensure_checkout(
            "http://localhost",
            "acme",
            "/etc/passwd",
            "abc123",
            None,
            &checkout_root,
            crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        )
        .await;
        assert!(result.is_err(), "expected error for repo='/etc/passwd'");
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("repo"),
            "error should mention 'repo', got: {msg}"
        );
    }

    #[tokio::test]
    async fn empty_owner_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout_root = tmp.path().join("checkouts");
        let result = ensure_checkout(
            "http://localhost",
            "",
            "repo",
            "abc123",
            None,
            &checkout_root,
            crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        )
        .await;
        assert!(result.is_err(), "expected error for empty owner");
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("owner"),
            "error should mention 'owner', got: {msg}"
        );
    }
}
