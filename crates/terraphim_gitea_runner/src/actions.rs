//! Secure resolution of GitHub/Gitea `uses:` steps for the native runner.

use crate::checkout;
use crate::types::Task;
use crate::{Result, RunnerError, workflow_payload};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use terraphim_github_runner::{ActionRuntime, ParsedWorkflow, WorkflowStep};

/// Runtime configuration for action resolution.
#[derive(Debug, Clone)]
pub struct ActionResolverConfig {
    /// Exact remote or local action references permitted to execute.
    pub trusted_actions: HashSet<String>,
    /// Base URL containing remote action repositories.
    pub remote_base_url: String,
    /// Isolated checkout root for pinned remote actions.
    pub cache_dir: PathBuf,
    /// Node.js program used only for trusted JavaScript actions.
    pub node_program: String,
    /// Interpreter major promised by `RUNNER_ACTION_NODE`; action metadata
    /// must match it exactly.
    pub node_major: u16,
    /// Bound for each Git operation used to materialize an action.
    pub git_timeout: Duration,
}

impl Default for ActionResolverConfig {
    fn default() -> Self {
        Self {
            trusted_actions: HashSet::new(),
            remote_base_url: "https://github.com".to_string(),
            cache_dir: PathBuf::from("/var/lib/terraphim-runner/actions"),
            node_program: "/usr/bin/node".to_string(),
            node_major: 24,
            git_timeout: crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
        }
    }
}

/// Verify that the configured trusted-action interpreter exists and reports
/// the major version promised by runner configuration.
pub async fn validate_action_node(program: &str, expected_major: u16) -> Result<()> {
    if !Path::new(program).is_absolute() {
        return Err(RunnerError::Compile(
            "RUNNER_ACTION_NODE must be an absolute runner-owned path".to_string(),
        ));
    }
    let program = std::fs::canonicalize(program).map_err(|error| {
        RunnerError::Compile(format!("resolve RUNNER_ACTION_NODE `{program}`: {error}"))
    })?;
    if !program.is_file() {
        return Err(RunnerError::Compile(
            "RUNNER_ACTION_NODE must resolve to a file".to_string(),
        ));
    }
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(&program)
            .arg("--version")
            .output(),
    )
    .await
    .map_err(|_| RunnerError::Compile("RUNNER_ACTION_NODE --version timed out".to_string()))?
    .map_err(|error| {
        RunnerError::Compile(format!(
            "start RUNNER_ACTION_NODE `{}`: {error}",
            program.display()
        ))
    })?;
    if !output.status.success() {
        return Err(RunnerError::Compile(format!(
            "RUNNER_ACTION_NODE `{}` --version failed",
            program.display()
        )));
    }
    let version = std::str::from_utf8(&output.stdout)
        .map_err(|_| RunnerError::Compile("RUNNER_ACTION_NODE version is not UTF-8".to_string()))?
        .trim();
    let actual_major = version
        .strip_prefix('v')
        .unwrap_or(version)
        .split('.')
        .next()
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| {
            RunnerError::Compile(
                "RUNNER_ACTION_NODE --version did not return a semantic version".to_string(),
            )
        })?;
    if actual_major != expected_major {
        return Err(RunnerError::Compile(format!(
            "RUNNER_ACTION_NODE `{}` reports major {actual_major}, expected RUNNER_ACTION_NODE_MAJOR={expected_major}",
            program.display()
        )));
    }
    Ok(())
}

#[derive(Debug, Deserialize, PartialEq)]
struct ActionMetadata {
    #[serde(default)]
    inputs: HashMap<String, ActionInput>,
    runs: ActionRuns,
}

#[derive(Debug, Deserialize, PartialEq)]
struct ActionInput {
    #[serde(default)]
    default: Option<terraphim_yaml::Value>,
    #[serde(default)]
    required: bool,
}

#[derive(Debug, Deserialize, PartialEq)]
struct ActionRuns {
    using: String,
    main: Option<String>,
    pre: Option<String>,
    post: Option<String>,
    #[serde(rename = "post-if")]
    post_if: Option<String>,
}

struct RemoteAction {
    owner: String,
    repository: String,
    subpath: Vec<String>,
    revision: String,
}

struct PinnedAction {
    repository: PathBuf,
    revision: String,
}

/// Resolve all workflow steps before policy compilation.
pub async fn resolve_workflow_actions(
    workflow: ParsedWorkflow,
    task: &Task,
    work_dir: &Path,
    config: &ActionResolverConfig,
) -> Result<ParsedWorkflow> {
    resolve_workflow_actions_with_materialized(workflow, task, work_dir, config, None).await
}

async fn resolve_workflow_actions_with_materialized(
    mut workflow: ParsedWorkflow,
    task: &Task,
    work_dir: &Path,
    config: &ActionResolverConfig,
    materialized: Option<&HashMap<String, PathBuf>>,
) -> Result<ParsedWorkflow> {
    workflow = prepare_workflow_steps(workflow, task)?;
    let work_root = canonical_directory(work_dir, "workflow checkout")?;
    let mut trusted_node_is_ready = false;

    for step in &mut workflow.steps {
        let Some(reference) = step.uses.clone() else {
            let policy_command = step.policy_command.as_deref().unwrap_or(&step.command);
            if trusted_node_is_ready && is_node_command(policy_command) {
                step.action_runtime = Some(ActionRuntime::ProvisionedJavaScript);
            }
            continue;
        };
        if reference.starts_with("actions/checkout@") {
            resolve_checkout(step, task, &work_root, config.git_timeout).await?;
            continue;
        }
        if !config.trusted_actions.contains(&reference) {
            return Err(RunnerError::PolicyRejected(format!(
                "action `{reference}` is not in RUNNER_TRUSTED_ACTIONS"
            )));
        }
        if reference.starts_with("actions/setup-node@") && step.continue_on_error {
            return Err(RunnerError::Compile(format!(
                "action `{reference}` uses continue-on-error, so the native runner cannot safely treat it as provisioning Node for later run steps"
            )));
        }

        let (action_dir, pinned) = if reference.starts_with("./") {
            (resolve_local_action(&work_root, &reference)?, None)
        } else if let Some(materialized) = materialized {
            (
                materialized.get(&reference).cloned().ok_or_else(|| {
                    RunnerError::Compile(format!(
                        "test materializer was asked to resolve unexpected action `{reference}`"
                    ))
                })?,
                None,
            )
        } else {
            resolve_remote_action(config, &reference).await?
        };
        resolve_javascript_action(step, task, &reference, &action_dir, pinned.as_ref(), config)?;
        if reference.starts_with("actions/setup-node@") {
            trusted_node_is_ready = true;
        }
    }

    Ok(workflow)
}

pub(crate) fn has_trusted_setup_node(
    workflow: &ParsedWorkflow,
    config: &ActionResolverConfig,
) -> bool {
    workflow.steps.iter().any(|step| {
        step.uses.as_deref().is_some_and(|reference| {
            reference.starts_with("actions/setup-node@")
                && config.trusted_actions.contains(reference)
        })
    })
}

pub(crate) fn is_node_command(command: &str) -> bool {
    command
        .split_ascii_whitespace()
        .next()
        .is_some_and(|program| program == "node")
}

/// Resolve run-step controls that do not require a repository checkout.
///
/// Calling this before checkout preserves the original fail-fast policy order
/// for ordinary commands while ensuring `if`, environment, shell, and working
/// directory fields are never silently ignored.
pub fn prepare_workflow_steps(mut workflow: ParsedWorkflow, task: &Task) -> Result<ParsedWorkflow> {
    if workflow.prepared {
        return Ok(workflow);
    }
    resolve_environment(&mut workflow.environment, task)?;
    reject_runner_git_environment(&workflow.environment)?;

    for step in &mut workflow.steps {
        let job_condition = step.job_condition.take();
        let job_runs = resolve_condition_value(job_condition, step, task)?;
        if job_runs {
            let step_condition = step.condition.take();
            resolve_condition_value(step_condition, step, task)?;
        } else {
            step.condition = None;
        }
        resolve_environment(&mut step.environment, task)?;
        reject_runner_git_environment(&step.environment)?;
        if step.uses.is_some() && step.environment.contains_key("NODE_OPTIONS") {
            return Err(RunnerError::PolicyRejected(format!(
                "action step `{}` cannot set reserved NODE_OPTIONS",
                step.name
            )));
        }
        resolve_environment(&mut step.inputs, task)?;
        validate_working_directory(&step.working_dir)?;
        if step.uses.is_some() && step.working_dir != "/workspace" {
            return Err(RunnerError::Compile(format!(
                "action step `{}` declares `working-directory`, which is only supported for run steps",
                step.name
            )));
        }
        apply_shell(step)?;
    }
    workflow.prepared = true;
    Ok(workflow)
}

fn reject_runner_git_environment(values: &HashMap<String, String>) -> Result<()> {
    if let Some(name) = values.keys().find(|name| {
        name.starts_with("TERRAPHIM_INTERNAL_")
            || name.starts_with("GIT_CONFIG_")
            || matches!(
                name.as_str(),
                "GIT_TERMINAL_PROMPT" | "GIT_ASKPASS" | "GCM_INTERACTIVE"
            )
    }) {
        return Err(RunnerError::PolicyRejected(format!(
            "workflow environment variable `{name}` is reserved by the native runner"
        )));
    }
    Ok(())
}

fn resolve_environment(values: &mut HashMap<String, String>, task: &Task) -> Result<()> {
    for value in values.values_mut() {
        *value = resolve_value(value, task)?;
    }
    Ok(())
}

fn resolve_value(value: &str, task: &Task) -> Result<String> {
    if !value.contains("${{") {
        return Ok(value.to_string());
    }
    let expression = value
        .strip_prefix("${{")
        .and_then(|value| value.strip_suffix("}}"))
        .map(str::trim)
        .ok_or_else(|| {
            RunnerError::Compile(format!(
                "embedded Actions expression `{value}` is unsupported; only a whole-value expression is accepted"
            ))
        })?;

    if is_step_output_expression(expression) {
        return Ok(value.to_string());
    }

    let mut empty_fallback = None;
    for candidate in expression.split("||").map(str::trim) {
        if let Some(value) = resolve_atom(candidate, task)? {
            if !value.is_empty() {
                return Ok(value);
            }
            empty_fallback = Some(value);
        }
    }
    empty_fallback.ok_or_else(|| {
        RunnerError::Compile(format!(
            "Actions expression `{expression}` references a missing value"
        ))
    })
}

fn is_step_output_expression(expression: &str) -> bool {
    let segments: Vec<&str> = expression.split('.').collect();
    segments.len() == 4
        && segments[0] == "steps"
        && segments[2] == "outputs"
        && segments[1]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        && !segments[1].is_empty()
        && segments[3]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        && !segments[3].is_empty()
}

fn resolve_atom(atom: &str, task: &Task) -> Result<Option<String>> {
    if let Some(literal) = atom
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .or_else(|| {
            atom.strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
        })
    {
        return Ok(Some(literal.to_string()));
    }
    if atom == "github.token" {
        return workflow_payload::job_token(task);
    }
    if let Some(name) = atom.strip_prefix("secrets.") {
        return Ok(task.secrets.get(name).cloned());
    }
    if let Some(path) = atom.strip_prefix("github.") {
        return context_value(task, path);
    }
    Err(RunnerError::Compile(format!(
        "unsupported Actions expression atom `{atom}`; native runner supports literals, secrets.*, github.token, and scalar github.* values"
    )))
}

fn context_value(task: &Task, path: &str) -> Result<Option<String>> {
    workflow_payload::context_scalar(task, path)
}

fn resolve_condition_value(
    condition: Option<String>,
    step: &mut WorkflowStep,
    task: &Task,
) -> Result<bool> {
    let Some(raw) = condition else {
        return Ok(true);
    };
    let mut expression = raw.trim();
    if let Some(inner) = expression
        .strip_prefix("${{")
        .and_then(|value| value.strip_suffix("}}"))
    {
        expression = inner.trim();
    }
    let (negated, expression) = expression
        .strip_prefix('!')
        .map(|inner| (true, inner.trim()))
        .unwrap_or((false, expression));
    let result = match expression {
        "true" => true,
        "false" => false,
        _ => evaluate_contains_label(expression, task)?
            .or(evaluate_scalar_comparison(expression, task)?)
            .ok_or_else(|| {
                RunnerError::Compile(format!(
                    "unsupported step `if` expression `{raw}`; refusing to execute it unconditionally"
                ))
            })?,
    };
    if result ^ negated {
        Ok(true)
    } else {
        step.command = "true".to_string();
        step.policy_command = Some("true".to_string());
        step.uses = None;
        step.inputs.clear();
        step.environment.clear();
        step.working_dir = "/workspace".to_string();
        step.shell = None;
        step.action_runtime = None;
        step.post_command = None;
        step.name = format!("{} (condition false)", step.name);
        Ok(false)
    }
}

fn evaluate_scalar_comparison(expression: &str, task: &Task) -> Result<Option<bool>> {
    let (left, operator, right) = if let Some((left, right)) = expression.split_once("==") {
        (left, "==", right)
    } else if let Some((left, right)) = expression.split_once("!=") {
        (left, "!=", right)
    } else {
        return Ok(None);
    };
    let Some(left) = left.trim().strip_prefix("github.") else {
        return Ok(None);
    };
    let actual = context_value(task, left)?
        .ok_or_else(|| RunnerError::Compile(format!("github context path `{left}` is missing")))?;
    let expected = right
        .trim()
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .or_else(|| match right.trim() {
            "true" => Some("true"),
            "false" => Some("false"),
            _ => None,
        });
    let Some(expected) = expected else {
        return Ok(None);
    };
    Ok(Some(if operator == "==" {
        actual == expected
    } else {
        actual != expected
    }))
}

fn evaluate_contains_label(expression: &str, task: &Task) -> Result<Option<bool>> {
    let Some(args) = expression
        .strip_prefix("contains(")
        .and_then(|v| v.strip_suffix(')'))
    else {
        return Ok(None);
    };
    let Some((collection, needle)) = args.split_once(',') else {
        return Ok(None);
    };
    if collection.trim() != "github.event.pull_request.labels.*.name" {
        return Ok(None);
    }
    let Some(needle) = needle
        .trim()
        .strip_prefix('\'')
        .and_then(|v| v.strip_suffix('\''))
    else {
        return Ok(None);
    };
    let event = workflow_payload::event_payload(task)?.ok_or_else(|| {
        RunnerError::Compile("github context path `event` is missing".to_string())
    })?;
    let labels = event
        .get("pull_request")
        .and_then(|pull_request| pull_request.get("labels"))
        .ok_or_else(|| {
            RunnerError::Compile(
                "github context path `event.pull_request.labels` is missing".to_string(),
            )
        })?
        .as_array()
        .ok_or_else(|| {
            RunnerError::Compile(
                "github context path `event.pull_request.labels` is not an array".to_string(),
            )
        })?;
    Ok(Some(labels.iter().any(|label| {
        label
            .get("name")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|name| name == needle)
    })))
}

fn validate_working_directory(working_dir: &str) -> Result<()> {
    if working_dir.is_empty() || working_dir == "/workspace" {
        return Ok(());
    }
    let path = Path::new(working_dir);
    if path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(RunnerError::PolicyRejected(format!(
            "step working-directory `{working_dir}` must stay inside the repository checkout"
        )));
    }
    Ok(())
}

/// Shell invocation `apply_shell` puts in front of a quoted `sh` run step.
pub(crate) const SH_WRAPPER_PREFIX: &str = "sh -e -c ";
/// Shell invocation `apply_shell` puts in front of a quoted `bash` run step.
pub(crate) const BASH_WRAPPER_PREFIX: &str = "bash --noprofile --norc -eo pipefail -c ";

/// Backoff delays between rch 103 retries.
///
/// rchd polls worker telemetry every 60 s, so the final 60 s delay covers one
/// full poll cycle; total worst-case wait is about 2 minutes.
pub(crate) const RCH_REFUSAL_RETRY_DELAYS_SECS: [u32; 3] = [20, 40, 60];

/// Build a POSIX sh fragment that runs `script` repeatedly, retrying only when
/// an attempt exits 103.
///
/// The returned fragment:
/// - runs `script` up to `delays_secs.len() + 1` times;
/// - retries only when an attempt exits exactly 103, sleeping
///   `delays_secs[i]` seconds before retry `i + 1`;
/// - writes exactly one line to stderr per retry;
/// - exits immediately with any other code, including 0;
/// - exits 103 when every attempt exits 103.
///
/// Shell semantics are preserved by running each attempt inside a subshell
/// with `set -e` (or the caller's equivalent, such as bash `pipefail`) while
/// the surrounding fragment temporarily disables `-e` only to capture the
/// attempt's exit code.
pub(crate) fn retry_on_rch_refusal(script: &str, delays_secs: &[u32]) -> String {
    let mut fragment = String::from("{\n");
    for attempt in 0..=delays_secs.len() {
        if attempt > 0 {
            let delay = delays_secs[attempt - 1];
            let retry_number = attempt;
            let total_retries = delays_secs.len();
            fragment.push_str(&format!(
                "echo '[terraphim-runner] rch refused with exit 103 (retryable); retry {retry_number}/{total_retries} in {delay}s' >&2\n"
            ));
            fragment.push_str(&format!("sleep {delay}\n"));
        }
        fragment.push_str("set +e\n");
        fragment.push_str("( set -e\n");
        for line in script.lines() {
            fragment.push_str(line);
            fragment.push('\n');
        }
        fragment.push_str(")\n");
        fragment.push_str("_rch_rc=$?\n");
        fragment.push_str("set -e\n");
        fragment.push_str("if [ $_rch_rc -ne 103 ]; then exit $_rch_rc; fi\n");
    }
    fragment.push_str("exit 103\n");
    fragment.push_str("}\n");
    fragment
}

/// Route a step through `rch` by putting `rch exec --` INSIDE its shell wrapper.
///
/// `rch` refuses (RCH-E301) a command whose program is a shell with cargo
/// hidden inside it, so `rch exec -- sh -e -c 'cargo ...'` fails while
/// `sh -e -c 'rch exec -- cargo ...'` runs. `command` is the step command as
/// `apply_shell` left it and `policy_command` the original it wrapped. The
/// wrapper is rebuilt with the same prefix and `shell_quote`, so the step keeps
/// its shell semantics (`-e`, or `pipefail` for bash). `apply_shell` runs in
/// `prepare_workflow_steps`, strictly before the planner's `compile`, so
/// `command` is normally already wrapped here. Returns `None` for a command
/// that is neither unwrapped nor a known wrapper around `policy_command`.
pub(crate) fn route_through_rch(command: &str, policy_command: &str) -> Option<String> {
    let routed = retry_on_rch_refusal(
        &format!("rch exec -- {}", policy_command.trim()),
        &RCH_REFUSAL_RETRY_DELAYS_SECS,
    );
    if command == policy_command {
        return Some(routed);
    }
    [SH_WRAPPER_PREFIX, BASH_WRAPPER_PREFIX]
        .into_iter()
        .find(|prefix| command == format!("{prefix}{}", shell_quote(policy_command)))
        .map(|prefix| format!("{prefix}{}", shell_quote(&routed)))
}

fn apply_shell(step: &mut WorkflowStep) -> Result<()> {
    if step.uses.is_some() && step.shell.is_none() {
        return Ok(());
    }
    let original = step
        .policy_command
        .get_or_insert_with(|| step.command.clone())
        .clone();
    if step.shell.is_none() && step.command != original {
        return Ok(());
    }
    let shell = step.shell.take().unwrap_or_else(|| "sh".to_string());
    if step.uses.is_some() {
        return Err(RunnerError::Compile(format!(
            "action step `{}` declares `shell`, which is only supported for run steps",
            step.name
        )));
    }
    match shell.as_str() {
        "sh" => {
            step.command = format!("{SH_WRAPPER_PREFIX}{}", shell_quote(&step.command));
            Ok(())
        }
        "bash" => {
            step.command = format!("{BASH_WRAPPER_PREFIX}{}", shell_quote(&step.command));
            Ok(())
        }
        _ => Err(RunnerError::Compile(format!(
            "unsupported shell `{shell}`; native runner currently supports only `sh` and `bash`"
        ))),
    }
}

async fn resolve_checkout(
    step: &mut WorkflowStep,
    task: &Task,
    work_dir: &Path,
    timeout: Duration,
) -> Result<()> {
    if !work_dir.join(".git").is_dir() {
        return Err(RunnerError::Checkout(
            "actions/checkout requires repository and SHA context; no runner-owned checkout is available"
                .to_string(),
        ));
    }
    for input in step.inputs.keys() {
        if input != "fetch-depth" && input != "ref" {
            return Err(RunnerError::Compile(format!(
                "actions/checkout input `{input}` is unsupported by the native checkout implementation"
            )));
        }
    }
    if let Some(requested) = step.inputs.get("ref") {
        validate_exact_checkout_ref(requested, task, work_dir, timeout).await?;
    }
    if let Some(depth) = step.inputs.get("fetch-depth") {
        match depth.as_str() {
            "0" => {
                checkout::fetch_full_history(
                    work_dir,
                    workflow_payload::job_token(task)?.as_deref(),
                    timeout,
                )
                .await?;
            }
            "1" => {}
            _ => {
                return Err(RunnerError::Compile(format!(
                    "actions/checkout fetch-depth `{depth}` is unsupported; native checkout supports only 1 or 0"
                )));
            }
        }
    }
    step.command = "true".to_string();
    step.action_runtime = Some(ActionRuntime::Checkout);
    Ok(())
}

async fn validate_exact_checkout_ref(
    requested: &str,
    task: &Task,
    work_dir: &Path,
    timeout: Duration,
) -> Result<()> {
    if requested.len() != 40 || !requested.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(RunnerError::PolicyRejected(
            "actions/checkout `ref` must resolve to a full 40-hex commit SHA".to_string(),
        ));
    }
    let expected = workflow_payload::head_sha(task)?.ok_or_else(|| {
        RunnerError::Checkout(
            "actions/checkout `ref` requires the runner-owned task commit SHA".to_string(),
        )
    })?;
    if expected.len() != 40
        || !expected.bytes().all(|byte| byte.is_ascii_hexdigit())
        || !requested.eq_ignore_ascii_case(&expected)
    {
        return Err(RunnerError::PolicyRejected(
            "actions/checkout `ref` does not match the runner-owned task commit".to_string(),
        ));
    }
    let output = tokio::time::timeout(
        timeout,
        tokio::process::Command::new("git")
            .arg("-C")
            .arg(work_dir)
            .args(["rev-parse", "HEAD"])
            .output(),
    )
    .await
    .map_err(|_| RunnerError::Checkout("git rev-parse HEAD timed out".to_string()))?
    .map_err(|error| RunnerError::Checkout(format!("run git rev-parse HEAD: {error}")))?;
    if !output.status.success() {
        return Err(RunnerError::Checkout(
            "cannot verify the runner-owned checkout HEAD".to_string(),
        ));
    }
    let actual = std::str::from_utf8(&output.stdout)
        .map_err(|_| RunnerError::Checkout("checkout HEAD is not valid UTF-8".to_string()))?
        .trim();
    if !actual.eq_ignore_ascii_case(requested) {
        return Err(RunnerError::PolicyRejected(
            "actions/checkout `ref` does not match the already checked-out commit".to_string(),
        ));
    }
    Ok(())
}

fn resolve_local_action(work_root: &Path, reference: &str) -> Result<PathBuf> {
    let relative = reference.strip_prefix("./").unwrap_or(reference);
    validate_relative_path(relative, "local action")?;
    let action_dir = canonical_directory(&work_root.join(relative), "local action")?;
    if !action_dir.starts_with(work_root) {
        return Err(RunnerError::PolicyRejected(format!(
            "local action `{reference}` resolves outside the repository checkout"
        )));
    }
    Ok(action_dir)
}

async fn resolve_remote_action(
    config: &ActionResolverConfig,
    reference: &str,
) -> Result<(PathBuf, Option<PinnedAction>)> {
    let remote = parse_remote_action(reference)?;
    let revision_root = config.cache_dir.join("by-sha").join(&remote.revision);
    let checkout = checkout::ensure_checkout(
        &config.remote_base_url,
        &remote.owner,
        &remote.repository,
        &remote.revision,
        None,
        &revision_root,
        config.git_timeout,
    )
    .await
    .map_err(|error| RunnerError::Compile(format!("materialize action `{reference}`: {error}")))?;
    let checkout = canonical_directory(&checkout, "remote action checkout")?;
    let action_dir = remote
        .subpath
        .iter()
        .fold(checkout.clone(), |path, segment| path.join(segment));
    let action_dir = canonical_directory(&action_dir, "remote action directory")?;
    if !action_dir.starts_with(&checkout) {
        return Err(RunnerError::PolicyRejected(format!(
            "action `{reference}` resolves outside its pinned checkout"
        )));
    }
    Ok((
        action_dir,
        Some(PinnedAction {
            repository: checkout,
            revision: remote.revision,
        }),
    ))
}

fn parse_remote_action(reference: &str) -> Result<RemoteAction> {
    let (path, revision) = reference.rsplit_once('@').ok_or_else(|| {
        RunnerError::Compile(format!("remote action `{reference}` has no `@revision`"))
    })?;
    if revision.len() != 40 || !revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(RunnerError::PolicyRejected(format!(
            "remote action `{reference}` must pin a full 40-hex commit"
        )));
    }
    let mut segments = path.split('/');
    let owner = segments.next().ok_or_else(|| {
        RunnerError::Compile(format!(
            "remote action `{reference}` must have owner/repository@revision"
        ))
    })?;
    let repository = segments.next().ok_or_else(|| {
        RunnerError::Compile(format!(
            "remote action `{reference}` must have owner/repository@revision"
        ))
    })?;
    let subpath: Vec<String> = segments.map(str::to_string).collect();
    for segment in std::iter::once(owner)
        .chain(std::iter::once(repository))
        .chain(subpath.iter().map(String::as_str))
    {
        validate_component(segment, "remote action path")?;
    }
    Ok(RemoteAction {
        owner: owner.to_string(),
        repository: repository.to_string(),
        subpath,
        revision: revision.to_string(),
    })
}

fn resolve_javascript_action(
    step: &mut WorkflowStep,
    task: &Task,
    reference: &str,
    action_dir: &Path,
    pinned: Option<&PinnedAction>,
    config: &ActionResolverConfig,
) -> Result<()> {
    let action_root = canonical_directory(action_dir, "action directory")?;
    let (metadata_path, contents) = read_action_metadata(&action_root)?;
    let metadata: ActionMetadata = terraphim_yaml::from_str(&contents).map_err(|error| {
        RunnerError::Compile(format!(
            "parse {} for `{reference}`: {error}",
            metadata_path.display()
        ))
    })?;
    if metadata.runs.pre.is_some() {
        return Err(RunnerError::Compile(format!(
            "action `{reference}` declares a pre hook, which the native runner does not support"
        )));
    }
    if !matches!(metadata.runs.using.as_str(), "node16" | "node20" | "node24") {
        return Err(RunnerError::Compile(format!(
            "action `{reference}` uses unsupported runtime `{}`; supported action kind: node16/node20/node24 (optional post-if success())",
            metadata.runs.using
        )));
    }
    let metadata_major = metadata
        .runs
        .using
        .strip_prefix("node")
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| {
            RunnerError::Compile(format!(
                "action `{reference}` has invalid JavaScript runtime `{}`",
                metadata.runs.using
            ))
        })?;
    if metadata_major != config.node_major {
        return Err(RunnerError::Compile(format!(
            "action `{reference}` requires node{metadata_major}, but RUNNER_ACTION_NODE_MAJOR is {}; configure RUNNER_ACTION_NODE to the matching interpreter",
            config.node_major
        )));
    }
    let main = metadata.runs.main.ok_or_else(|| {
        RunnerError::Compile(format!(
            "JavaScript action `{reference}` has no `runs.main`"
        ))
    })?;
    validate_relative_path(&main, "runs.main")?;
    let entrypoint = std::fs::canonicalize(action_root.join(&main)).map_err(|error| {
        RunnerError::Compile(format!(
            "resolve runs.main `{main}` for action `{reference}`: {error}"
        ))
    })?;
    if !entrypoint.starts_with(&action_root) || !entrypoint.is_file() {
        return Err(RunnerError::PolicyRejected(format!(
            "runs.main `{main}` for action `{reference}` escapes the action checkout or is not a file"
        )));
    }
    if let Some(pinned) = pinned {
        attach_pinned_entrypoint(step, pinned, &entrypoint, false)?;
    }
    if reference.starts_with("actions/setup-node@") {
        let explicit_cache = step
            .inputs
            .get("cache")
            .is_some_and(|value| !value.trim().is_empty());
        let explicit_cache_path = step
            .inputs
            .get("cache-dependency-path")
            .is_some_and(|value| !value.trim().is_empty());
        let explicit_package_cache = step
            .inputs
            .get("package-manager-cache")
            .map(|value| value.trim())
            .is_some_and(|value| !value.eq_ignore_ascii_case("false"));
        if explicit_cache || explicit_cache_path || explicit_package_cache {
            return Err(RunnerError::Compile(format!(
                "action `{reference}` explicitly requests caching, but the native runner cache service is unsupported"
            )));
        }
        if !step.inputs.contains_key("package-manager-cache") {
            log::warn!(
                "action `{reference}`: native runner has no Actions cache service; forcing implicit package-manager-cache default to false"
            );
            step.inputs
                .insert("package-manager-cache".to_string(), "false".to_string());
        }
    }
    for (name, input) in &metadata.inputs {
        if !step.inputs.contains_key(name) {
            if let Some(default) = input.default.as_ref() {
                step.inputs
                    .insert(name.clone(), resolve_action_input_default(default, task)?);
            } else if input.required {
                return Err(RunnerError::Compile(format!(
                    "action `{reference}` requires input `{name}`"
                )));
            }
        }
    }
    for (name, value) in step.inputs.clone() {
        if name.is_empty() || name.contains('\0') || name.contains('=') {
            return Err(RunnerError::Compile(format!(
                "action `{reference}` has invalid input name `{name}`"
            )));
        }
        let env_name = format!("INPUT_{}", name.replace(' ', "_").to_ascii_uppercase());
        step.environment
            .insert(env_name, resolve_value(&value, task)?);
    }
    step.environment.insert(
        "GITHUB_ACTION_PATH".to_string(),
        action_root.to_string_lossy().into_owned(),
    );
    step.environment.insert(
        "TERRAPHIM_INTERNAL_ACTION_PROGRAM".to_string(),
        config.node_program.clone(),
    );
    step.environment.insert(
        "TERRAPHIM_INTERNAL_ACTION_MAIN_ENTRYPOINT".to_string(),
        entrypoint.to_string_lossy().into_owned(),
    );
    step.command = format!(
        "{} {}",
        shell_quote(&config.node_program),
        shell_quote(&entrypoint.to_string_lossy())
    );
    if let Some(post) = metadata.runs.post {
        if metadata.runs.post_if.as_deref() != Some("success()") {
            return Err(RunnerError::Compile(format!(
                "action `{reference}` uses unsupported post-if; native runner supports only success()"
            )));
        }
        validate_relative_path(&post, "runs.post")?;
        let post_entrypoint = std::fs::canonicalize(action_root.join(&post)).map_err(|error| {
            RunnerError::Compile(format!(
                "resolve runs.post `{post}` for action `{reference}`: {error}"
            ))
        })?;
        if !post_entrypoint.starts_with(&action_root) || !post_entrypoint.is_file() {
            return Err(RunnerError::PolicyRejected(format!(
                "runs.post `{post}` for action `{reference}` escapes the action checkout or is not a file"
            )));
        }
        if let Some(pinned) = pinned {
            attach_pinned_entrypoint(step, pinned, &post_entrypoint, true)?;
        }
        step.post_command = Some(format!(
            "{} {}",
            shell_quote(&config.node_program),
            shell_quote(&post_entrypoint.to_string_lossy())
        ));
        step.environment.insert(
            "TERRAPHIM_INTERNAL_ACTION_POST_ENTRYPOINT".to_string(),
            post_entrypoint.to_string_lossy().into_owned(),
        );
    } else if metadata.runs.post_if.is_some() {
        return Err(RunnerError::Compile(format!(
            "action `{reference}` declares post-if without runs.post"
        )));
    }
    step.action_runtime = Some(ActionRuntime::JavaScript);
    Ok(())
}

fn attach_pinned_entrypoint(
    step: &mut WorkflowStep,
    pinned: &PinnedAction,
    entrypoint: &Path,
    post: bool,
) -> Result<()> {
    let relative = entrypoint.strip_prefix(&pinned.repository).map_err(|_| {
        RunnerError::PolicyRejected("action entrypoint escapes its pinned checkout".to_string())
    })?;
    let relative = relative.to_string_lossy().replace('\\', "/");
    let spec = format!("{}:{relative}", pinned.revision);
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(&pinned.repository)
        .args(["rev-parse", &spec])
        .output()
        .map_err(|error| RunnerError::Compile(format!("resolve pinned action object: {error}")))?;
    if !output.status.success() {
        return Err(RunnerError::Compile(
            "action entrypoint is absent from the pinned commit".to_string(),
        ));
    }
    let object = std::str::from_utf8(&output.stdout)
        .map_err(|_| RunnerError::Compile("pinned action object id is not UTF-8".to_string()))?
        .trim()
        .to_string();
    let blob = std::process::Command::new("git")
        .arg("-C")
        .arg(&pinned.repository)
        .args(["cat-file", "blob", &object])
        .output()
        .map_err(|error| RunnerError::Compile(format!("read pinned action object: {error}")))?;
    let bytes = std::fs::read(entrypoint)
        .map_err(|error| RunnerError::Compile(format!("read action entrypoint: {error}")))?;
    if !blob.status.success() || blob.stdout != bytes {
        return Err(RunnerError::PolicyRejected(
            "action entrypoint differs from its pinned git object".to_string(),
        ));
    }
    step.environment.insert(
        "TERRAPHIM_INTERNAL_ACTION_REPOSITORY".to_string(),
        pinned.repository.to_string_lossy().into_owned(),
    );
    step.environment.insert(
        "TERRAPHIM_INTERNAL_ACTION_REVISION".to_string(),
        pinned.revision.clone(),
    );
    let (path_name, object_name) = if post {
        (
            "TERRAPHIM_INTERNAL_ACTION_POST_PATH",
            "TERRAPHIM_INTERNAL_ACTION_POST_OBJECT",
        )
    } else {
        (
            "TERRAPHIM_INTERNAL_ACTION_MAIN_PATH",
            "TERRAPHIM_INTERNAL_ACTION_MAIN_OBJECT",
        )
    };
    step.environment.insert(path_name.to_string(), relative);
    step.environment.insert(object_name.to_string(), object);
    Ok(())
}

fn resolve_action_input_default(value: &terraphim_yaml::Value, task: &Task) -> Result<String> {
    match value {
        terraphim_yaml::Value::String(value)
            if value.trim()
                == "${{ github.server_url == 'https://github.com' && github.token || '' }}" =>
        {
            let server_url = context_value(task, "server_url")?;
            if server_url.as_deref() == Some("https://github.com") {
                workflow_payload::job_token(task)?.ok_or_else(|| {
                    RunnerError::Compile(
                        "action input default requires github.token, but the task has no token"
                            .to_string(),
                    )
                })
            } else {
                Ok(String::new())
            }
        }
        terraphim_yaml::Value::String(value) => resolve_value(value, task),
        terraphim_yaml::Value::Bool(value) => Ok(value.to_string()),
        terraphim_yaml::Value::Number(value) => Ok(value.to_string()),
        terraphim_yaml::Value::Null => Ok(String::new()),
        _ => Err(RunnerError::Compile(
            "action input default must be a scalar value".to_string(),
        )),
    }
}

fn read_action_metadata(action_dir: &Path) -> Result<(PathBuf, String)> {
    for name in ["action.yml", "action.yaml"] {
        let path = action_dir.join(name);
        let canonical = match std::fs::canonicalize(&path) {
            Ok(canonical) => canonical,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(RunnerError::Compile(format!(
                    "resolve {}: {error}",
                    path.display()
                )));
            }
        };
        if !canonical.starts_with(action_dir) || !canonical.is_file() {
            return Err(RunnerError::PolicyRejected(format!(
                "action metadata {} escapes its action checkout or is not a file",
                path.display()
            )));
        }
        let contents = std::fs::read_to_string(&canonical).map_err(|error| {
            RunnerError::Compile(format!("read {}: {error}", canonical.display()))
        })?;
        return Ok((canonical, contents));
    }
    Err(RunnerError::Compile(format!(
        "action directory {} contains neither action.yml nor action.yaml",
        action_dir.display()
    )))
}

fn canonical_directory(path: &Path, label: &str) -> Result<PathBuf> {
    let canonical = std::fs::canonicalize(path).map_err(|error| {
        RunnerError::Compile(format!("resolve {label} {}: {error}", path.display()))
    })?;
    if !canonical.is_dir() {
        return Err(RunnerError::Compile(format!(
            "{label} {} is not a directory",
            canonical.display()
        )));
    }
    Ok(canonical)
}

fn validate_relative_path(value: &str, label: &str) -> Result<()> {
    let path = Path::new(value);
    if value.is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(RunnerError::PolicyRejected(format!(
            "{label} `{value}` must be a non-empty relative path without traversal"
        )));
    }
    Ok(())
}

fn validate_component(value: &str, label: &str) -> Result<()> {
    if value.is_empty()
        || Path::new(value).components().count() != 1
        || !matches!(
            Path::new(value).components().next(),
            Some(Component::Normal(_))
        )
    {
        return Err(RunnerError::PolicyRejected(format!(
            "invalid {label} component `{value}`"
        )));
    }
    Ok(())
}

pub(crate) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::PolicyPlanner;
    use crate::taxonomy_policy::TaxonomyPlanner;
    use terraphim_github_runner::parse_single_workflow_yaml;

    async fn git(directory: &Path, arguments: &[&str]) -> String {
        let output = tokio::process::Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(arguments)
            .env("GIT_AUTHOR_NAME", "Action Test")
            .env("GIT_AUTHOR_EMAIL", "action@example.invalid")
            .env("GIT_COMMITTER_NAME", "Action Test")
            .env("GIT_COMMITTER_EMAIL", "action@example.invalid")
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Action metadata must read the same with terraphim_yaml as it did with
    /// serde_yaml: both libraries deserialise the captured PR #230 action
    /// files, and defaults that YAML resolves differently by type, into the
    /// same `ActionMetadata` (#3678).
    #[test]
    fn action_metadata_reads_the_same_as_serde_yaml() {
        let actions = pr230_fixture_root().join("actions");
        let mut compared = 0;
        for entry in std::fs::read_dir(&actions).unwrap() {
            let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            let ours: ActionMetadata = terraphim_yaml::from_str(&text).unwrap();
            let reference: ActionMetadata = serde_yaml::from_str(&text).unwrap();
            assert_eq!(ours, reference);
            compared += 1;
        }
        assert_eq!(compared, 3, "PR #230 action fixtures");

        for default in [
            "0755",
            "yes",
            "on",
            "true",
            "\"true\"",
            "1.50",
            "10",
            "0x1A",
            "~",
            "",
            "!custom x",
            "'${{ github.token }}'",
            "[a, b]",
            "{k: v}",
        ] {
            let text = format!(
                "inputs:\n  v:\n    default: {default}\n    required: false\nruns:\n  using: node20\n  main: index.js\n"
            );
            let ours: ActionMetadata = terraphim_yaml::from_str(&text).unwrap();
            let reference: ActionMetadata = serde_yaml::from_str(&text).unwrap();
            assert_eq!(ours, reference, "default: {default}");
        }
    }

    fn pr230_fixture_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pr230")
    }

    fn pr230_metadata_root() -> PathBuf {
        std::env::var_os("TERRAPHIM_PR230_METADATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| pr230_fixture_root().join("actions"))
    }

    #[test]
    fn remote_actions_require_full_commit_pins() {
        let error = parse_remote_action("owner/action@v4").err().unwrap();
        assert!(error.to_string().contains("full 40-hex commit"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn action_node_preflight_validates_interpreter_major() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let temporary = tempfile::tempdir().unwrap();
        let node = temporary.path().join("node24");
        let staged_node = temporary.path().join(".node24.tmp");
        let mut staged_file = std::fs::File::create(&staged_node).unwrap();
        staged_file
            .write_all(b"#!/bin/sh\nprintf 'v24.7.0\\n'\n")
            .unwrap();
        staged_file.sync_all().unwrap();
        drop(staged_file);
        std::fs::set_permissions(&staged_node, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::rename(&staged_node, &node).unwrap();
        std::fs::File::open(temporary.path())
            .unwrap()
            .sync_all()
            .unwrap();

        validate_action_node(node.to_str().unwrap(), 24)
            .await
            .unwrap();
        let error = validate_action_node(node.to_str().unwrap(), 20)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("reports major 24"));
        let error = validate_action_node("node", 24).await.unwrap_err();
        assert!(error.to_string().contains("absolute runner-owned path"));
    }

    #[test]
    fn remote_action_paths_reject_traversal() {
        let reference = "owner/repo/../escape@0123456789012345678901234567890123456789";
        let error = parse_remote_action(reference).err().unwrap();
        assert!(error.to_string().contains("invalid remote action path"));
    }

    #[cfg(unix)]
    #[test]
    fn action_metadata_symlink_cannot_escape_action_checkout() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let action = temporary.path().join("action");
        let outside = temporary.path().join("outside.yml");
        std::fs::create_dir(&action).unwrap();
        std::fs::write(
            &outside,
            "name: escaped\nruns:\n  using: node20\n  main: index.js\n",
        )
        .unwrap();
        symlink(&outside, action.join("action.yml")).unwrap();

        let error = read_action_metadata(&action).unwrap_err();
        assert!(error.to_string().contains("escapes its action checkout"));
    }

    #[test]
    fn unsupported_conditions_fail_closed() {
        let mut step = WorkflowStep {
            name: "conditional".to_string(),
            command: "echo unsafe".to_string(),
            uses: None,
            inputs: HashMap::new(),
            working_dir: "/workspace".to_string(),
            continue_on_error: false,
            timeout_seconds: 60,
            environment: HashMap::new(),
            condition: Some("needs.build.outputs.ok == 'true'".to_string()),
            job_condition: None,
            shell: None,
            action_runtime: None,
            policy_command: Some("echo unsafe".to_string()),
            post_command: None,
            id: None,
            source_index: 0,
        };
        let condition = step.condition.take();
        let error = resolve_condition_value(condition, &mut step, &Task::default()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("refusing to execute it unconditionally")
        );
    }

    #[test]
    fn exact_giteabot_job_condition_is_evaluated_from_task_context() {
        let workflow = parse_single_workflow_yaml(
            "jobs:\n  giteabot:\n    if: github.repository == 'go-gitea/gitea'\n    steps:\n      - uses: owner/action@0123456789012345678901234567890123456789\n",
        )
        .unwrap();
        let task = Task {
            context: serde_json::json!({"repository": "go-gitea/gitea"}),
            ..Task::default()
        };
        let prepared = prepare_workflow_steps(workflow, &task).unwrap();
        assert_eq!(prepared.steps[0].condition, None);
        assert!(prepared.steps[0].uses.is_some());
    }

    #[test]
    fn boolean_scalar_job_condition_is_evaluated_from_task_context() {
        let workflow = parse_single_workflow_yaml(
            "jobs:\n  title:\n    if: github.event.pull_request.draft == false\n    steps:\n      - run: echo lint\n",
        )
        .unwrap();
        let task = Task {
            context: serde_json::json!({"event": {"pull_request": {"draft": false}}}),
            ..Task::default()
        };
        let prepared = prepare_workflow_steps(workflow, &task).unwrap();
        assert_eq!(prepared.steps[0].condition, None);
        assert_eq!(
            prepared.steps[0].policy_command.as_deref(),
            Some("echo lint")
        );
        assert!(prepared.steps[0].command.starts_with("sh -e -c "));
    }

    #[test]
    fn missing_or_non_scalar_context_fails_closed() {
        for context in [
            serde_json::json!({"github": {}, "repository": "terraphim/gitea"}),
            serde_json::json!({"github": {"event": {"pull_request": {"draft": {}}}}}),
        ] {
            let workflow = parse_single_workflow_yaml(
                "jobs:\n  title:\n    if: github.event.pull_request.draft == false\n    steps:\n      - run: echo lint\n",
            )
            .unwrap();
            let task = Task {
                context,
                ..Task::default()
            };
            assert!(prepare_workflow_steps(workflow, &task).is_err());
        }
    }

    #[test]
    fn context_lookup_uses_scalar_fallback_and_repository_full_name() {
        let task = Task {
            context: serde_json::json!({
                "github": {
                    "repository": {"full_name": "terraphim/gitea"},
                    "event": "pull_request"
                },
                "repository": "terraphim/gitea",
                "event": {"pull_request": {"draft": false}}
            }),
            ..Task::default()
        };
        assert_eq!(
            context_value(&task, "repository").unwrap().as_deref(),
            Some("terraphim/gitea")
        );
        assert_eq!(
            context_value(&task, "event.pull_request.draft")
                .unwrap()
                .as_deref(),
            Some("false")
        );
    }

    #[test]
    fn preparation_is_idempotent_for_shells_and_skipped_jobs() {
        let workflow = parse_single_workflow_yaml(
            "jobs:\n  j:\n    if: ${{ false }}\n    steps:\n      - if: needs.unsupported == 'true'\n        shell: bash\n        run: echo must-not-run\n",
        )
        .unwrap();
        let once = prepare_workflow_steps(workflow, &Task::default()).unwrap();
        let twice = prepare_workflow_steps(once.clone(), &Task::default()).unwrap();
        assert_eq!(twice.steps[0].command, once.steps[0].command);
        assert_eq!(twice.steps[0].name, once.steps[0].name);

        let workflow = parse_single_workflow_yaml(
            "jobs:\n  j:\n    steps:\n      - shell: bash\n        run: echo once\n",
        )
        .unwrap();
        let once = prepare_workflow_steps(workflow, &Task::default()).unwrap();
        let twice = prepare_workflow_steps(once.clone(), &Task::default()).unwrap();
        assert_eq!(twice.steps[0].command, once.steps[0].command);
        assert_eq!(
            twice.steps[0].command.matches("bash --noprofile").count(),
            1
        );

        let workflow = parse_single_workflow_yaml(
            "jobs:\n  j:\n    steps:\n      - env:\n          VALUE: ${{ secrets.LITERAL }}\n        run: test -n \"$VALUE\"\n",
        )
        .unwrap();
        let task = Task {
            secrets: std::collections::BTreeMap::from([(
                "LITERAL".to_string(),
                "literal ${{ not-an-expression }}".to_string(),
            )]),
            ..Task::default()
        };
        let once = prepare_workflow_steps(workflow, &task).unwrap();
        let twice = prepare_workflow_steps(once.clone(), &task).unwrap();
        assert_eq!(twice.steps[0].environment, once.steps[0].environment);
    }

    #[tokio::test]
    async fn false_conditions_neutralize_denied_commands_and_unsupported_shells() {
        for controls in ["run: python3 denied.py", "shell: pwsh\n        run: denied"] {
            let workflow = parse_single_workflow_yaml(&format!(
                "jobs:\n  j:\n    if: ${{{{ false }}}}\n    steps:\n      - {controls}\n"
            ))
            .unwrap();
            let prepared = prepare_workflow_steps(workflow, &Task::default()).unwrap();
            assert_eq!(prepared.steps[0].policy_command.as_deref(), Some("true"));
            TaxonomyPlanner::default_policy(false)
                .compile(prepared)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn shell_rewrite_cannot_hide_denied_program_or_node_provenance() {
        let task = Task::default();
        for command in ["python3 payload.py", "node attacker.js"] {
            let workflow = parse_single_workflow_yaml(&format!(
                "jobs:\n  check:\n    steps:\n      - shell: bash\n        run: {command}\n"
            ))
            .unwrap();
            let prepared = prepare_workflow_steps(workflow, &task).unwrap();
            let error = TaxonomyPlanner::default_policy(false)
                .compile(prepared)
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(command.split_whitespace().next().unwrap()),
                "policy diagnostic must classify the original command: {error}"
            );
        }
    }

    #[test]
    fn unsupported_shell_is_an_intentional_fail_closed_boundary() {
        let workflow = parse_single_workflow_yaml(
            "jobs:\n  check:\n    steps:\n      - shell: pwsh\n        run: Write-Output unsafe\n",
        )
        .unwrap();
        let error = prepare_workflow_steps(workflow, &Task::default()).unwrap_err();
        assert!(error.to_string().contains("supports only `sh` and `bash`"));
    }

    #[tokio::test]
    async fn checkout_ref_accepts_only_the_runner_owned_exact_commit() {
        let temporary = tempfile::tempdir().unwrap();
        let work_dir = temporary.path().join("work");
        std::fs::create_dir(&work_dir).unwrap();
        git(&work_dir, &["init", "-q"]).await;
        std::fs::write(work_dir.join("README"), "fixture\n").unwrap();
        git(&work_dir, &["add", "."]).await;
        git(
            &work_dir,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        )
        .await;
        let revision = git(&work_dir, &["rev-parse", "HEAD"]).await;
        let yaml = "jobs:\n  checkout:\n    steps:\n      - uses: actions/checkout@v7\n        with:\n          ref: ${{ github.event.pull_request.base.sha }}\n";
        let workflow = parse_single_workflow_yaml(yaml).unwrap();
        let task = Task {
            context: serde_json::json!({
                "sha": revision,
                "event": {"pull_request": {"base": {"sha": revision}}}
            }),
            ..Task::default()
        };

        let resolved =
            resolve_workflow_actions(workflow, &task, &work_dir, &ActionResolverConfig::default())
                .await
                .unwrap();
        assert_eq!(
            resolved.steps[0].action_runtime,
            Some(ActionRuntime::Checkout)
        );
    }

    #[tokio::test]
    async fn checkout_ref_rejects_mismatch_and_non_sha_values() {
        let temporary = tempfile::tempdir().unwrap();
        let work_dir = temporary.path().join("work");
        std::fs::create_dir(&work_dir).unwrap();
        git(&work_dir, &["init", "-q"]).await;
        std::fs::write(work_dir.join("README"), "fixture\n").unwrap();
        git(&work_dir, &["add", "."]).await;
        git(
            &work_dir,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        )
        .await;
        let revision = git(&work_dir, &["rev-parse", "HEAD"]).await;
        let task = Task {
            context: serde_json::json!({"sha": revision}),
            ..Task::default()
        };

        let mismatch = "0123456789012345678901234567890123456789";
        let error =
            validate_exact_checkout_ref(mismatch, &task, &work_dir, Duration::from_secs(10))
                .await
                .unwrap_err();
        assert!(error.to_string().contains("runner-owned task commit"));

        let error = validate_exact_checkout_ref("main", &task, &work_dir, Duration::from_secs(10))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("full 40-hex"));
    }

    #[tokio::test]
    async fn trusted_setup_node_provisions_only_later_node_run_steps() {
        let temporary = tempfile::tempdir().unwrap();
        let remote = temporary
            .path()
            .join("remote")
            .join("actions")
            .join("setup-node");
        std::fs::create_dir_all(remote.join("dist")).unwrap();
        git(&remote, &["init", "-q"]).await;
        std::fs::write(
            remote.join("action.yml"),
            "name: setup-node\nruns:\n  using: node24\n  main: dist/index.js\n  post: dist/post.js\n  post-if: success()\n",
        )
        .unwrap();
        std::fs::write(remote.join("dist/index.js"), "process.exit(0);\n").unwrap();
        std::fs::write(remote.join("dist/post.js"), "process.exit(0);\n").unwrap();
        git(&remote, &["add", "."]).await;
        git(
            &remote,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        )
        .await;
        let revision = git(&remote, &["rev-parse", "HEAD"]).await;
        let reference = format!("actions/setup-node@{revision}");
        let workflow = parse_single_workflow_yaml(&format!(
            "jobs:\n  title:\n    steps:\n      - uses: {reference}\n        with:\n          node-version: 24\n      - run: node ./tools/ci-tools.ts lint-pr-title\n"
        ))
        .unwrap();
        let work_dir = temporary.path().join("work");
        std::fs::create_dir(&work_dir).unwrap();
        let config = ActionResolverConfig {
            trusted_actions: [reference].into_iter().collect(),
            remote_base_url: temporary.path().join("remote").display().to_string(),
            cache_dir: temporary.path().join("cache"),
            ..ActionResolverConfig::default()
        };

        let resolved = resolve_workflow_actions(workflow, &Task::default(), &work_dir, &config)
            .await
            .unwrap();
        assert_eq!(
            resolved.steps[0].environment["INPUT_PACKAGE-MANAGER-CACHE"],
            "false"
        );
        assert_eq!(
            resolved.steps[1].action_runtime,
            Some(ActionRuntime::ProvisionedJavaScript)
        );
        assert!(
            resolved.steps[0]
                .post_command
                .as_deref()
                .is_some_and(|command| command.contains("dist/post.js"))
        );
        assert!(
            resolved.steps[0]
                .command
                .contains(&format!("by-sha/{revision}")),
            "resolved entrypoint must live in the immutable per-SHA cache"
        );
        TaxonomyPlanner::default_policy(false)
            .compile(resolved)
            .await
            .expect("trusted setup-node provenance permits the later Node run");
    }

    #[tokio::test]
    async fn setup_node_explicit_cache_requests_fail_closed() {
        let temporary = tempfile::tempdir().unwrap();
        let action_dir = temporary.path().join("setup-node");
        std::fs::create_dir_all(action_dir.join("dist")).unwrap();
        std::fs::copy(
            pr230_metadata_root().join("setup-node.yml"),
            action_dir.join("action.yml"),
        )
        .unwrap();
        std::fs::create_dir_all(action_dir.join("dist/setup")).unwrap();
        std::fs::create_dir_all(action_dir.join("dist/cache-save")).unwrap();
        std::fs::write(action_dir.join("dist/setup/index.js"), "process.exit(0)\n").unwrap();
        std::fs::write(
            action_dir.join("dist/cache-save/index.js"),
            "process.exit(0)\n",
        )
        .unwrap();
        let reference = "actions/setup-node@48b55a011bda9f5d6aeb4c2d9c7362e8dae4041e".to_string();
        let work_dir = temporary.path().join("work");
        std::fs::create_dir(&work_dir).unwrap();
        let config = ActionResolverConfig {
            trusted_actions: [reference.clone()].into_iter().collect(),
            ..ActionResolverConfig::default()
        };
        let materialized = [(reference.clone(), action_dir)].into_iter().collect();
        for input in ["cache: npm", "package-manager-cache: true"] {
            let workflow = parse_single_workflow_yaml(&format!(
                "jobs:\n  j:\n    steps:\n      - uses: {reference}\n        with:\n          {input}\n"
            ))
            .unwrap();
            let error = resolve_workflow_actions_with_materialized(
                workflow,
                &Task::default(),
                &work_dir,
                &config,
                Some(&materialized),
            )
            .await
            .unwrap_err();
            assert!(error.to_string().contains("cache service is unsupported"));
        }
    }

    #[tokio::test]
    async fn setup_node_continue_on_error_cannot_grant_node_provenance() {
        let temporary = tempfile::tempdir().unwrap();
        let action_dir = temporary.path().join("setup-node");
        std::fs::create_dir_all(action_dir.join("dist/setup")).unwrap();
        std::fs::create_dir_all(action_dir.join("dist/cache-save")).unwrap();
        std::fs::copy(
            pr230_metadata_root().join("setup-node.yml"),
            action_dir.join("action.yml"),
        )
        .unwrap();
        std::fs::write(action_dir.join("dist/setup/index.js"), "process.exit(1)\n").unwrap();
        std::fs::write(
            action_dir.join("dist/cache-save/index.js"),
            "process.exit(0)\n",
        )
        .unwrap();
        let reference = "actions/setup-node@48b55a011bda9f5d6aeb4c2d9c7362e8dae4041e".to_string();
        let workflow = parse_single_workflow_yaml(&format!(
            "jobs:\n  j:\n    steps:\n      - uses: {reference}\n        continue-on-error: true\n      - run: node denied.js\n"
        ))
        .unwrap();
        let config = ActionResolverConfig {
            trusted_actions: [reference.clone()].into_iter().collect(),
            ..ActionResolverConfig::default()
        };
        let materialized = [(reference, action_dir)].into_iter().collect();
        let work_dir = temporary.path().join("work");
        std::fs::create_dir(&work_dir).unwrap();
        let error = resolve_workflow_actions_with_materialized(
            workflow,
            &Task::default(),
            &work_dir,
            &config,
            Some(&materialized),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("continue-on-error"));
    }

    #[test]
    fn action_step_rejects_declared_node_options_before_resolution() {
        let workflow = parse_single_workflow_yaml(
            "jobs:\n  j:\n    steps:\n      - uses: actions/labeler@f27b608878404679385c85cfa523b85ccb86e213\n        env:\n          NODE_OPTIONS: --require=/tmp/injected.js\n",
        )
        .unwrap();
        let error = prepare_workflow_steps(workflow, &Task::default()).unwrap_err();
        assert!(error.to_string().contains("NODE_OPTIONS"));
    }

    #[test]
    fn workflow_authored_internal_action_environment_is_rejected() {
        for yaml in [
            "env:\n  TERRAPHIM_INTERNAL_ACTION_REVISION: forged\njobs:\n  j:\n    steps:\n      - run: echo ok\n",
            "jobs:\n  j:\n    steps:\n      - uses: actions/labeler@f27b608878404679385c85cfa523b85ccb86e213\n        env:\n          TERRAPHIM_INTERNAL_ACTION_MAIN_OBJECT: forged\n",
        ] {
            let workflow = parse_single_workflow_yaml(yaml).unwrap();
            let error = prepare_workflow_steps(workflow, &Task::default()).unwrap_err();
            assert!(error.to_string().contains("TERRAPHIM_INTERNAL_"));
            assert!(error.to_string().contains("reserved"));
        }
    }

    fn exact_fixture(name: &str) -> String {
        let root = std::env::var_os("TERRAPHIM_PR230_FIXTURE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| pr230_fixture_root().join("workflows"));
        std::fs::read_to_string(root.join(name))
            .unwrap_or_else(|error| panic!("read exact PR #230 fixture {name}: {error}"))
    }

    fn single_job_payloads(yaml: &str) -> Vec<(String, String)> {
        let document: terraphim_yaml::Value = terraphim_yaml::from_str(yaml).unwrap();
        let jobs = document["jobs"].as_mapping().unwrap();
        jobs.iter()
            .map(|(name, job)| {
                let name = name.as_str().unwrap().to_string();
                let mut single = document.clone();
                let mut one_job = terraphim_yaml::Mapping::new();
                one_job.insert(terraphim_yaml::Value::String(name.clone()), job.clone());
                single.as_mapping_mut().unwrap().insert(
                    terraphim_yaml::Value::String("jobs".to_string()),
                    terraphim_yaml::Value::Mapping(one_job),
                );
                (name, terraphim_yaml::to_string(&single).unwrap())
            })
            .collect()
    }

    #[tokio::test]
    async fn exact_pr230_jobs_resolve_and_compile_from_captured_action_metadata() {
        let check = exact_fixture("check-blast-radius.yml");
        let giteabot = exact_fixture("giteabot.yml");
        let labeler = exact_fixture("pull-labeler.yml");
        let trusted: HashSet<String> = [
            "actions/labeler@f27b608878404679385c85cfa523b85ccb86e213",
            "actions/setup-node@48b55a011bda9f5d6aeb4c2d9c7362e8dae4041e",
            "go-gitea/giteabot@912675d47455ac93be82d8bda4667a02b20a6fe4",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let temporary = tempfile::tempdir().unwrap();
        let work_dir = temporary.path().join("work");
        std::fs::create_dir(&work_dir).unwrap();
        git(&work_dir, &["init", "-q"]).await;
        std::fs::write(work_dir.join("README"), "fixture\n").unwrap();
        git(&work_dir, &["add", "."]).await;
        git(
            &work_dir,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        )
        .await;
        let sha = git(&work_dir, &["rev-parse", "HEAD"]).await;
        git(
            &work_dir,
            &["remote", "add", "origin", work_dir.to_str().unwrap()],
        )
        .await;
        let task = Task {
            context: serde_json::json!({
                "repository": "terraphim/gitea",
                "sha": sha,
                "ref": "refs/heads/main",
                "token": "fixture-token",
                "api_url": "https://example.invalid/api/v1",
                "event_name": "pull_request_target",
                "github": {"event": {"pull_request": {
                    "draft": false, "number": 230, "title": "fix: native runner",
                    "labels": [], "base": {"sha": sha, "ref": "main"},
                    "head": {"sha": "0123456789012345678901234567890123456789"}
                }}}
            }),
            ..Task::default()
        };
        let metadata_root = pr230_metadata_root();
        let mut materialized = HashMap::new();
        for (name, reference) in [
            (
                "labeler",
                "actions/labeler@f27b608878404679385c85cfa523b85ccb86e213",
            ),
            (
                "setup-node",
                "actions/setup-node@48b55a011bda9f5d6aeb4c2d9c7362e8dae4041e",
            ),
        ] {
            let action_dir = temporary.path().join("actions").join(name);
            std::fs::create_dir_all(&action_dir).unwrap();
            let metadata_text =
                std::fs::read_to_string(metadata_root.join(format!("{name}.yml"))).unwrap();
            std::fs::write(action_dir.join("action.yml"), &metadata_text).unwrap();
            let metadata: ActionMetadata = terraphim_yaml::from_str(&metadata_text).unwrap();
            for entrypoint in [metadata.runs.main, metadata.runs.post]
                .into_iter()
                .flatten()
            {
                let path = action_dir.join(entrypoint);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, "process.exit(0);\n").unwrap();
            }
            materialized.insert(reference.to_string(), action_dir);
        }
        let config = ActionResolverConfig {
            trusted_actions: trusted.clone(),
            cache_dir: temporary.path().join("cache"),
            ..ActionResolverConfig::default()
        };
        let mut jobs = 0;
        for fixture in [&check, &giteabot, &labeler] {
            for (job_name, payload) in single_job_payloads(fixture) {
                jobs += 1;
                let workflow = parse_single_workflow_yaml(&payload).unwrap();
                workflow_payload::validate_pr230_context(&task, &workflow).unwrap();
                let resolved = resolve_workflow_actions_with_materialized(
                    workflow,
                    &task,
                    &work_dir,
                    &config,
                    Some(&materialized),
                )
                .await
                .unwrap();
                if job_name == "giteabot" {
                    assert!(
                        resolved
                            .steps
                            .iter()
                            .all(|step| { step.uses.is_none() && step.command.contains("true") })
                    );
                }
                for step in &resolved.steps {
                    match step.uses.as_deref() {
                        Some(reference) if reference.starts_with("actions/labeler@") => {
                            assert_eq!(step.environment["INPUT_REPO-TOKEN"], "fixture-token");
                            assert!(!step.command.contains("fixture-token"));
                        }
                        Some(reference) if reference.starts_with("actions/setup-node@") => {
                            assert_eq!(step.environment["INPUT_TOKEN"], "");
                            assert_eq!(step.environment["INPUT_PACKAGE-MANAGER-CACHE"], "false");
                            assert!(step.post_command.is_some());
                        }
                        _ => {}
                    }
                }
                TaxonomyPlanner::default_policy(false)
                    .compile(resolved)
                    .await
                    .unwrap();
            }
        }
        assert_eq!(jobs, 4, "three workflows contain four job payloads");
    }

    #[tokio::test]
    async fn exact_giteabot_composite_fails_closed_when_its_condition_is_true() {
        let temporary = tempfile::tempdir().unwrap();
        let work_dir = temporary.path().join("work");
        std::fs::create_dir(&work_dir).unwrap();
        let action_dir = temporary.path().join("giteabot");
        std::fs::create_dir(&action_dir).unwrap();
        std::fs::copy(
            pr230_metadata_root().join("giteabot.yml"),
            action_dir.join("action.yml"),
        )
        .unwrap();
        let reference = "go-gitea/giteabot@912675d47455ac93be82d8bda4667a02b20a6fe4".to_string();
        let workflow = parse_single_workflow_yaml(&format!(
            "jobs:\n  giteabot:\n    if: github.repository == 'go-gitea/gitea'\n    steps:\n      - uses: {reference}\n        with:\n          github_token: ${{{{ github.token }}}}\n"
        ))
        .unwrap();
        let task = Task {
            context: serde_json::json!({
                "repository": "go-gitea/gitea",
                "token": "fixture-token"
            }),
            ..Task::default()
        };
        let config = ActionResolverConfig {
            trusted_actions: [reference.clone()].into_iter().collect(),
            ..ActionResolverConfig::default()
        };
        let materialized = [(reference, action_dir)].into_iter().collect();
        let error = resolve_workflow_actions_with_materialized(
            workflow,
            &task,
            &work_dir,
            &config,
            Some(&materialized),
        )
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("unsupported runtime `composite`")
        );
    }

    #[tokio::test]
    async fn pinned_trusted_javascript_action_resolves_without_globally_allowing_node() {
        let temporary = tempfile::tempdir().unwrap();
        let remote = temporary.path().join("remote").join("owner").join("action");
        std::fs::create_dir_all(remote.join("dist")).unwrap();
        git(&remote, &["init", "-q"]).await;
        git(&remote, &["checkout", "-q", "-b", "main"]).await;
        std::fs::write(
            remote.join("action.yml"),
            "name: fixture\nruns:\n  using: node20\n  main: dist/index.js\n",
        )
        .unwrap();
        std::fs::write(remote.join("dist/index.js"), "process.exit(0);\n").unwrap();
        git(&remote, &["add", "."]).await;
        git(
            &remote,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        )
        .await;
        let revision = git(&remote, &["rev-parse", "HEAD"]).await;
        let reference = format!("owner/action@{revision}");
        let yaml = format!(
            "jobs:\n  action:\n    steps:\n      - uses: {reference}\n        with:\n          token: ${{{{ secrets.ACTION_TOKEN || github.token }}}}\n"
        );
        let workflow = parse_single_workflow_yaml(&yaml).unwrap();
        let work_dir = temporary.path().join("work");
        std::fs::create_dir(&work_dir).unwrap();
        let mut task = Task::default();
        task.secrets
            .insert("ACTION_TOKEN".to_string(), "not-logged-secret".to_string());
        let config = ActionResolverConfig {
            trusted_actions: [reference.clone()].into_iter().collect(),
            remote_base_url: temporary.path().join("remote").display().to_string(),
            cache_dir: temporary.path().join("cache"),
            node_program: "node".to_string(),
            node_major: 20,
            git_timeout: Duration::from_secs(10),
        };

        let resolved = resolve_workflow_actions(workflow, &task, &work_dir, &config)
            .await
            .unwrap();
        let step = &resolved.steps[0];
        assert_eq!(step.uses.as_deref(), Some(reference.as_str()));
        assert_eq!(step.action_runtime, Some(ActionRuntime::JavaScript));
        assert_eq!(step.environment["INPUT_TOKEN"], "not-logged-secret");
        assert!(step.command.contains("dist/index.js"));
        assert!(!step.command.contains("not-logged-secret"));

        TaxonomyPlanner::default_policy(false)
            .compile(resolved)
            .await
            .expect("trusted action provenance permits its Node runtime");
        let raw_node = parse_single_workflow_yaml(
            "jobs:\n  raw:\n    steps:\n      - run: node attacker.js\n",
        )
        .unwrap();
        let error = TaxonomyPlanner::default_policy(false)
            .compile(raw_node)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("node` is not on the allowlist"));
    }

    #[tokio::test]
    async fn unsupported_action_kind_fails_closed_with_runtime_name() {
        let temporary = tempfile::tempdir().unwrap();
        let work_dir = temporary.path().join("work");
        let action_dir = work_dir.join(".github/actions/container");
        std::fs::create_dir_all(&action_dir).unwrap();
        std::fs::write(
            action_dir.join("action.yml"),
            "name: container\nruns:\n  using: docker\n  image: Dockerfile\n",
        )
        .unwrap();
        let reference = "./.github/actions/container";
        let workflow = parse_single_workflow_yaml(&format!(
            "jobs:\n  action:\n    steps:\n      - uses: {reference}\n"
        ))
        .unwrap();
        let config = ActionResolverConfig {
            trusted_actions: [reference.to_string()].into_iter().collect(),
            ..ActionResolverConfig::default()
        };
        let error = resolve_workflow_actions(workflow, &Task::default(), &work_dir, &config)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("unsupported runtime `docker`"));
    }
}
