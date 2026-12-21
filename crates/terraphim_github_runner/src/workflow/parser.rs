//! LLM-based workflow understanding and translation
//!
//! Converts GitHub Actions workflows into executable command sequences using LLM.

use crate::error::{GitHubRunnerError, Result};
#[cfg(feature = "github-runner")]
use crate::models::{GitHubEvent, GitHubEventType};
use serde::{Deserialize, Serialize};
#[cfg(feature = "github-runner")]
use std::sync::Arc;
#[cfg(feature = "github-runner")]
use terraphim_service::llm::{ChatOptions, LlmClient};

/// System prompt for workflow understanding
#[cfg(feature = "github-runner")]
const WORKFLOW_SYSTEM_PROMPT: &str = r#"You are an expert GitHub Actions workflow parser.
Your task is to analyze GitHub Actions workflows and translate them into executable shell commands.

When given a workflow YAML or event description:
1. Identify the trigger conditions (push, pull_request, workflow_dispatch)
2. Extract environment variables and secrets needed
3. List the steps in order as shell commands
4. Note any dependencies between steps
5. Identify caching opportunities

Output format (JSON):
{
    "name": "workflow name",
    "trigger": "push|pull_request|workflow_dispatch",
    "environment": {"VAR_NAME": "value or ${{ secrets.NAME }}"},
    "setup_commands": ["commands to run before main steps"],
    "steps": [
        {
            "name": "step name",
            "command": "shell command to execute",
            "working_dir": "/workspace or specific path",
            "continue_on_error": false,
            "timeout_seconds": 300
        }
    ],
    "cleanup_commands": ["commands to run after all steps"],
    "cache_paths": ["paths that should be cached between runs"]
}

Be precise and executable. Use standard shell commands. Do not include GitHub-specific actions syntax - translate them to shell equivalents."#;

/// A parsed workflow ready for execution
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedWorkflow {
    /// Workflow name
    pub name: String,
    /// Trigger type
    pub trigger: String,
    /// Environment variables to set
    pub environment: std::collections::HashMap<String, String>,
    /// Commands to run during setup
    pub setup_commands: Vec<String>,
    /// Main workflow steps
    pub steps: Vec<WorkflowStep>,
    /// Cleanup commands
    pub cleanup_commands: Vec<String>,
    /// Paths to cache
    pub cache_paths: Vec<String>,
    /// Number of step entries in the original YAML, including malformed or
    /// blank entries that do not become executable steps.
    ///
    /// Together with [`WorkflowStep::source_index`] this lets a caller account
    /// for every row the server can show: after a stop-on-failure the result is
    /// only a prefix, and the genuinely-unexecuted source tail is
    /// `total_source_steps - (last executed source_index + 1)`. Zero means
    /// "unknown" (a hand-built or legacy payload), in which case the caller
    /// must not attempt tail accounting.
    #[serde(default)]
    pub total_source_steps: usize,
    /// Runner-owned marker preventing preparation from being applied twice.
    #[serde(skip)]
    pub prepared: bool,
}

impl ParsedWorkflow {
    /// The source ordinals of the executable steps, in execution order.
    pub fn source_steps(&self) -> Vec<usize> {
        self.steps.iter().map(|s| s.source_index).collect()
    }

    /// Total step entries in the original YAML, including blank entries this
    /// parser dropped. Mirrors the
    /// [`Self::total_source_steps`] field; named for call-site readability.
    pub fn total_source_steps(&self) -> usize {
        self.total_source_steps
    }
}

impl Default for ParsedWorkflow {
    fn default() -> Self {
        Self {
            name: "default".to_string(),
            trigger: "push".to_string(),
            environment: std::collections::HashMap::new(),
            setup_commands: Vec::new(),
            steps: Vec::new(),
            cleanup_commands: Vec::new(),
            cache_paths: Vec::new(),
            // Zero means "unknown": a hand-built or legacy payload that did not
            // track the YAML ordinal. Callers must not attempt tail accounting
            // when this is zero.
            total_source_steps: 0,
            prepared: false,
        }
    }
}

/// A single step in the workflow
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowStep {
    /// Optional Actions step identifier used by later `steps.<id>.outputs.*`
    /// references.
    #[serde(default)]
    pub id: Option<String>,
    /// Step name/description
    pub name: String,
    /// Shell command to execute
    pub command: String,
    /// GitHub/Gitea action reference from `uses:`. This remains present after
    /// resolution so policy can distinguish trusted action runtimes from
    /// ordinary repo-authored commands.
    #[serde(default)]
    pub uses: Option<String>,
    /// Inputs declared under `with:` for an action step.
    #[serde(default)]
    pub inputs: std::collections::HashMap<String, String>,
    /// Working directory
    #[serde(default = "default_working_dir")]
    pub working_dir: String,
    /// Continue if this step fails
    #[serde(default)]
    pub continue_on_error: bool,
    /// Timeout in seconds
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    /// Environment variables declared on this step.
    #[serde(default)]
    pub environment: std::collections::HashMap<String, String>,
    /// Step-level Actions condition. Native runners must evaluate or reject it
    /// before execution; silently ignoring a condition is never permitted.
    #[serde(default)]
    pub condition: Option<String>,
    /// Job-level condition, kept separate so the native evaluator never has to
    /// parse a synthetic compound expression.
    #[serde(default)]
    pub job_condition: Option<String>,
    /// Explicit shell requested by a `run:` step.
    #[serde(default)]
    pub shell: Option<String>,
    /// Runtime provenance attached only by a trusted action resolver. It is
    /// deliberately excluded from serialization so an external plan payload
    /// cannot forge the authorization marker.
    #[serde(skip)]
    pub action_runtime: Option<ActionRuntime>,
    /// Original run command used for policy classification before shell
    /// wrapping. This runner-owned provenance cannot be supplied by payloads.
    #[serde(skip)]
    pub policy_command: Option<String>,
    /// Trusted action cleanup hook resolved from action metadata.
    #[serde(skip)]
    pub post_command: Option<String>,
    /// Ordinal of this step in the *original* YAML `steps:` array.
    ///
    /// Gitea numbers its log rows by the source ordinal, but the parser can drop
    /// blank step entries, so a step's position inside
    /// [`ParsedWorkflow::steps`] is not the server's index. This field carries
    /// the mapping explicitly; callers must never infer it from
    /// `steps.iter().enumerate()` (Refs #101, terraphim/gitea#96).
    #[serde(default)]
    pub source_index: usize,
}

/// Runtime selected from a trusted action's `action.yml`/`action.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionRuntime {
    /// JavaScript action executed by the configured Node.js binary.
    JavaScript,
    /// Runner-native checkout implementation; no downloaded code is run.
    Checkout,
    /// Repository-authored Node command permitted only after a trusted pinned
    /// `actions/setup-node` step resolved earlier in the same job.
    ProvisionedJavaScript,
}

fn default_working_dir() -> String {
    "/workspace".to_string()
}

/// Default per-step timeout (seconds) when a workflow does not specify one.
///
/// 30 minutes: Rust workspace `cargo build`/`test` steps on larger repos easily
/// exceed the old 5-minute default on a cold sccache. Four steps at this default
/// stay within the executor's 2-hour overall `max_execution_time` cap.
fn default_timeout() -> u64 {
    1800
}

/// Smallest `timeout-minutes` value this parser accepts.
///
/// Zero is excluded on purpose: `Duration::from_secs(0)` would cancel the step
/// the instant it started, which is never what a workflow means to declare.
const MIN_TIMEOUT_MINUTES: u64 = 1;

/// Largest `timeout-minutes` value this parser accepts.
///
/// GitHub Actions caps a job's `timeout-minutes` at 360 minutes, so a larger
/// declared value is a mistake rather than a real request. The bound also keeps
/// `minutes * 60` far away from a `u64` overflow, without which a quoted value
/// such as `"307445734561825860"` would parse into an effectively unbounded
/// timeout.
const MAX_TIMEOUT_MINUTES: u64 = 360;

/// Read a step's `timeout-minutes` as a whole number of minutes.
///
/// The Gitea server re-marshals the job it hands to the runner and types
/// `timeout-minutes` as a string, so the YAML arrives with the value quoted
/// (`timeout-minutes: "95"`). A quoted numeric scalar is therefore accepted
/// alongside a bare integer, otherwise the declared bound is discarded and the
/// step silently runs under the [`default_timeout`] fallback.
///
/// Anything that is not a whole number of minutes inside the accepted range
/// yields `None` so the caller falls back to [`default_timeout`] rather than
/// producing a zero or an absurd timeout.
fn timeout_minutes(value: &terraphim_yaml::Value) -> Option<u64> {
    let minutes = match value.untag_ref() {
        terraphim_yaml::Value::Number(number) => number.as_u64()?,
        terraphim_yaml::Value::String(text) => text.trim().parse::<u64>().ok()?,
        _ => return None,
    };
    if !(MIN_TIMEOUT_MINUTES..=MAX_TIMEOUT_MINUTES).contains(&minutes) {
        return None;
    }
    Some(minutes)
}

/// Parse a Gitea `WorkflowPayload` into a [`ParsedWorkflow`].
///
/// The payload is the SingleWorkflow YAML for one job (nektos/act format),
/// already base64-decoded; it may be gzip-compressed. Used by the native Gitea
/// runner (#1910). Returns an error if no `run:` steps are found.
pub fn parse_workflow_payload(payload: &[u8]) -> Result<ParsedWorkflow> {
    let yaml = if payload.len() >= 2 && payload[0] == 0x1f && payload[1] == 0x8b {
        use std::io::Read;
        let mut decoder = flate2::read::GzDecoder::new(payload);
        let mut s = String::new();
        decoder.read_to_string(&mut s).map_err(|e| {
            GitHubRunnerError::WorkflowParsing(format!("failed to gunzip workflow payload: {e}"))
        })?;
        s
    } else {
        String::from_utf8(payload.to_vec()).map_err(|e| {
            GitHubRunnerError::WorkflowParsing(format!("workflow payload is not valid UTF-8: {e}"))
        })?
    };
    parse_single_workflow_yaml(&yaml)
}

fn yaml_environment(
    value: Option<&terraphim_yaml::Value>,
) -> std::collections::HashMap<String, String> {
    let Some(terraphim_yaml::Value::Mapping(entries)) = value else {
        return std::collections::HashMap::new();
    };

    entries
        .iter()
        .filter_map(|(key, value)| {
            let key = key.as_str()?;
            let value = match value {
                terraphim_yaml::Value::String(value) => value.clone(),
                terraphim_yaml::Value::Bool(value) => value.to_string(),
                terraphim_yaml::Value::Number(value) => value.to_string(),
                terraphim_yaml::Value::Null => String::new(),
                _ => return None,
            };
            Some((key.to_string(), value))
        })
        .collect()
}

/// Deterministic parser for a single-job SingleWorkflow YAML.
///
/// Extracts `run:` and `uses:` steps from `jobs.<job>.steps[]`, preserving the
/// controls needed by the native runner to either execute them faithfully or
/// fail closed. The top-level `name:` becomes the workflow name.
pub fn parse_single_workflow_yaml(yaml: &str) -> Result<ParsedWorkflow> {
    let document: terraphim_yaml::Value = terraphim_yaml::from_str(yaml).map_err(|error| {
        GitHubRunnerError::WorkflowParsing(format!("workflow payload is not valid YAML: {error}"))
    })?;
    let mut workflow = ParsedWorkflow {
        trigger: "gitea".to_string(),
        ..ParsedWorkflow::default()
    };
    if let Some(name) = document.get("name").and_then(terraphim_yaml::Value::as_str) {
        workflow.name = name.to_string();
    }
    workflow.environment = yaml_environment(document.get("env"));

    let job = document
        .get("jobs")
        .and_then(terraphim_yaml::Value::as_mapping)
        .and_then(|jobs| jobs.values().next())
        .ok_or_else(|| {
            GitHubRunnerError::WorkflowParsing("workflow payload has no job".to_string())
        })?;
    if let Some(reference) = job.get("uses").and_then(terraphim_yaml::Value::as_str) {
        return Err(GitHubRunnerError::WorkflowParsing(format!(
            "reusable workflow job `uses: {reference}` is unsupported by the native runner"
        )));
    }
    workflow
        .environment
        .extend(yaml_environment(job.get("env")));

    let source_steps = job
        .get("steps")
        .and_then(terraphim_yaml::Value::as_sequence)
        .ok_or_else(|| {
            GitHubRunnerError::WorkflowParsing("workflow job has no steps".to_string())
        })?;
    workflow.total_source_steps = source_steps.len();

    let defaults = job.get("defaults").and_then(|value| value.get("run"));
    let default_shell = defaults
        .and_then(|value| value.get("shell"))
        .and_then(terraphim_yaml::Value::as_str);
    let default_working_directory = defaults
        .and_then(|value| value.get("working-directory"))
        .and_then(terraphim_yaml::Value::as_str);
    let job_condition = job
        .get("if")
        .and_then(terraphim_yaml::Value::as_str)
        .map(str::to_string);
    let mut step_ids = std::collections::HashSet::new();

    for (source_index, source_step) in source_steps.iter().enumerate() {
        let run = source_step
            .get("run")
            .and_then(terraphim_yaml::Value::as_str)
            .map(str::trim_end)
            .filter(|command| !command.trim().is_empty());
        let uses = source_step
            .get("uses")
            .and_then(terraphim_yaml::Value::as_str)
            .map(str::to_string);
        if run.is_some() && uses.is_some() {
            return Err(GitHubRunnerError::WorkflowParsing(format!(
                "step {source_index} declares both `run` and `uses`"
            )));
        }
        if run.is_none() && uses.is_none() {
            if source_step.get("run").is_some() {
                continue;
            }
            return Err(GitHubRunnerError::WorkflowParsing(format!(
                "step {source_index} declares neither `run` nor `uses`"
            )));
        }

        let command = run.unwrap_or_default().to_string();
        let fallback_name = uses
            .as_deref()
            .or_else(|| command.lines().next())
            .unwrap_or("step")
            .trim();
        let timeout_seconds = source_step
            .get("timeout-minutes")
            .and_then(timeout_minutes)
            .and_then(|minutes| minutes.checked_mul(60))
            .unwrap_or_else(default_timeout);
        let working_dir = source_step
            .get("working-directory")
            .and_then(terraphim_yaml::Value::as_str)
            .or(if run.is_some() {
                default_working_directory
            } else {
                None
            })
            .unwrap_or("/workspace")
            .to_string();

        let id = source_step
            .get("id")
            .and_then(terraphim_yaml::Value::as_str)
            .map(str::to_string);
        if let Some(id) = &id {
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            {
                return Err(GitHubRunnerError::WorkflowParsing(format!(
                    "step {source_index} has invalid `id`; native output references require ASCII letters, digits, `_`, or `-`"
                )));
            }
            if !step_ids.insert(id.clone()) {
                return Err(GitHubRunnerError::WorkflowParsing(format!(
                    "duplicate step `id` `{id}`"
                )));
            }
        }

        workflow.steps.push(WorkflowStep {
            id,
            name: source_step
                .get("name")
                .and_then(terraphim_yaml::Value::as_str)
                .unwrap_or(fallback_name)
                .to_string(),
            command,
            uses,
            inputs: yaml_environment(source_step.get("with")),
            working_dir,
            continue_on_error: source_step
                .get("continue-on-error")
                .and_then(terraphim_yaml::Value::as_bool)
                .unwrap_or(false),
            timeout_seconds,
            environment: yaml_environment(source_step.get("env")),
            condition: source_step
                .get("if")
                .and_then(terraphim_yaml::Value::as_str)
                .map(str::to_string),
            job_condition: job_condition.clone(),
            shell: source_step
                .get("shell")
                .and_then(terraphim_yaml::Value::as_str)
                .or(if run.is_some() { default_shell } else { None })
                .map(str::to_string),
            action_runtime: None,
            policy_command: run.map(str::to_string),
            post_command: None,
            source_index,
        });
    }

    if workflow.steps.is_empty() {
        return Err(GitHubRunnerError::WorkflowParsing(
            "no executable `run` or `uses` steps found in workflow payload".to_string(),
        ));
    }
    Ok(workflow)
}

#[cfg(test)]
mod payload_tests {
    use super::*;

    #[test]
    fn parses_inline_and_block_run_steps() {
        let yaml = "name: CI\njobs:\n  build:\n    runs-on: terraphim-native\n    steps:\n      - name: Fmt\n        run: cargo fmt --all -- --check\n      - name: Build and test\n        run: |\n          cargo build --workspace\n          cargo test --workspace\n      - uses: actions/checkout@v4\n";
        let wf = parse_single_workflow_yaml(yaml).unwrap();
        assert_eq!(wf.name, "CI");
        assert_eq!(wf.steps.len(), 3, "uses: step must be represented");
        assert_eq!(wf.steps[0].command, "cargo fmt --all -- --check");
        assert_eq!(wf.steps[0].name, "Fmt");
        assert_eq!(
            wf.steps[1].command,
            "cargo build --workspace\ncargo test --workspace"
        );
        assert_eq!(wf.steps[2].uses.as_deref(), Some("actions/checkout@v4"));
    }

    #[test]
    fn parses_environment_precedence_and_scalar_values() {
        let yaml = r#"name: CI
env:
  SHARED: workflow
  BOOL_VALUE: true
  NUMBER_VALUE: 42
  EMPTY_VALUE:
jobs:
  build:
    env:
      SHARED: job
      JOB_ONLY: present
    steps:
      - uses: actions/checkout@v4
      - name: Test
        env:
          SHARED: step
          STEP_ONLY: present
        run: echo test
"#;
        let wf = parse_single_workflow_yaml(yaml).unwrap();

        assert_eq!(wf.environment["SHARED"], "job");
        assert_eq!(wf.environment["JOB_ONLY"], "present");
        assert_eq!(wf.environment["BOOL_VALUE"], "true");
        assert_eq!(wf.environment["NUMBER_VALUE"], "42");
        assert_eq!(wf.environment["EMPTY_VALUE"], "");
        assert_eq!(wf.steps[1].source_index, 1);
        assert_eq!(wf.steps[1].environment["SHARED"], "step");
        assert_eq!(wf.steps[1].environment["STEP_ONLY"], "present");
    }

    #[test]
    fn plain_payload_bytes_parse() {
        let wf =
            parse_workflow_payload(b"jobs:\n  j:\n    steps:\n      - run: echo hi\n").unwrap();
        assert_eq!(wf.steps.len(), 1);
        assert_eq!(wf.steps[0].command, "echo hi");
    }

    #[test]
    fn empty_workflow_errors() {
        assert!(parse_single_workflow_yaml("name: empty\njobs: {}\n").is_err());
    }

    /// Regression for terraphim/terraphim-ai#3427: Gitea legitimately sends a
    /// SingleWorkflow payload whose only step is a pinned JavaScript action.
    /// Dropping `uses:` rows turns that job into a parse error before policy can
    /// decide whether the action is trusted and executable.
    #[test]
    fn action_only_workflow_is_represented_instead_of_rejected() {
        let yaml = r#"name: giteabot
jobs:
  giteabot:
    if: github.repository == 'go-gitea/gitea'
    runs-on: ubuntu-latest
    steps:
      - uses: go-gitea/giteabot@912675d47455ac93be82d8bda4667a02b20a6fe4
        with:
          github_token: ${{ secrets.GITEABOT_TOKEN || github.token }}
          checks: labels,merge_queue
"#;

        let result = parse_single_workflow_yaml(yaml);
        assert!(
            result.is_ok(),
            "action-only workflow must reach action policy: {result:?}"
        );
        let workflow = result.unwrap();
        assert_eq!(workflow.steps.len(), 1);
        assert_eq!(
            workflow.steps[0].uses.as_deref(),
            Some("go-gitea/giteabot@912675d47455ac93be82d8bda4667a02b20a6fe4")
        );
        assert_eq!(
            workflow.steps[0].inputs["github_token"],
            "${{ secrets.GITEABOT_TOKEN || github.token }}"
        );
        assert_eq!(workflow.steps[0].condition, None);
        assert_eq!(
            workflow.steps[0].job_condition.as_deref(),
            Some("github.repository == 'go-gitea/gitea'")
        );
    }

    #[test]
    fn step_id_is_preserved_for_later_output_references() {
        let workflow = parse_single_workflow_yaml(
            "jobs:\n  guard:\n    steps:\n      - id: pin\n        run: echo guard-dir=/tmp/guard >> \"$GITHUB_OUTPUT\"\n",
        )
        .unwrap();
        let serialized = serde_json::to_value(&workflow.steps[0]).unwrap();
        assert_eq!(serialized["id"], "pin");
    }

    #[test]
    fn parses_run_step_controls_without_executing_them_as_yaml_text() {
        let yaml = r#"jobs:
  check:
    defaults:
      run:
        shell: bash
        working-directory: tools
    steps:
      - name: guarded
        if: ${{ !contains(github.event.pull_request.labels.*.name, 'sync-owner') }}
        env:
          HEAD_SHA: ${{ github.event.pull_request.head.sha }}
        continue-on-error: true
        timeout-minutes: 2
        run: echo "$HEAD_SHA"
      - name: server remarshalled
        timeout-minutes: "95"
        run: echo quoted
"#;
        let workflow = parse_single_workflow_yaml(yaml).unwrap();
        let step = &workflow.steps[0];
        assert_eq!(step.command, "echo \"$HEAD_SHA\"");
        assert_eq!(
            step.environment["HEAD_SHA"],
            "${{ github.event.pull_request.head.sha }}"
        );
        assert_eq!(
            step.condition.as_deref(),
            Some("${{ !contains(github.event.pull_request.labels.*.name, 'sync-owner') }}")
        );
        assert_eq!(step.shell.as_deref(), Some("bash"));
        assert_eq!(step.working_dir, "tools");
        assert!(step.continue_on_error);
        assert_eq!(step.timeout_seconds, 120);
        // The Gitea server re-marshals the job it hands to the runner and types
        // `timeout-minutes` as a string, so the value arrives quoted. The
        // declared bound must survive that quoting instead of being discarded
        // in favour of the default timeout (Refs #3742).
        let quoted = &workflow.steps[1];
        assert_eq!(quoted.command, "echo quoted");
        assert_eq!(quoted.timeout_seconds, 5700);
    }

    #[test]
    fn job_and_step_conditions_remain_independently_evaluable() {
        let workflow = parse_single_workflow_yaml(
            "jobs:\n  check:\n    if: github.repository == 'terraphim/gitea'\n    steps:\n      - if: github.event.pull_request.draft == false\n        run: echo ok\n",
        )
        .unwrap();
        assert_eq!(
            workflow.steps[0].job_condition.as_deref(),
            Some("github.repository == 'terraphim/gitea'")
        );
        assert_eq!(
            workflow.steps[0].condition.as_deref(),
            Some("github.event.pull_request.draft == false")
        );
    }

    #[test]
    fn defaults_run_are_not_attached_to_action_steps() {
        let workflow = parse_single_workflow_yaml(
            "jobs:\n  check:\n    defaults:\n      run:\n        shell: bash\n        working-directory: tools\n    steps:\n      - uses: actions/checkout@0123456789012345678901234567890123456789\n      - run: echo ok\n",
        )
        .unwrap();
        assert_eq!(workflow.steps[0].shell, None);
        assert_eq!(workflow.steps[0].working_dir, "/workspace");
        assert_eq!(workflow.steps[1].shell.as_deref(), Some("bash"));
        assert_eq!(workflow.steps[1].working_dir, "tools");
    }

    // --- Source-index preservation (Refs #101, terraphim/gitea#96) ---------
    //
    // Gitea numbers log rows by the *original* YAML step ordinal. The parser
    // can drop blank `run:` steps, so enumerating the filtered
    // vector yields indices that no longer match the server. These fixtures
    // demonstrate that defect and pin the mapping contract S3 relies on.

    /// `[uses: actions/checkout, run: A, run: B]` must retain all three source
    /// indices so the action row cannot disappear from Gitea's log model.
    #[test]
    fn uses_step_shifts_source_indices_of_executable_steps() {
        let yaml = "jobs:\n  j:\n    steps:\n      - uses: actions/checkout@v4\n      - name: A\n        run: echo A\n      - name: B\n        run: echo B\n";
        let wf = parse_single_workflow_yaml(yaml).unwrap();
        assert_eq!(wf.steps.len(), 3, "uses: step remains represented");
        assert_eq!(
            wf.source_steps(),
            vec![0, 1, 2],
            "executable steps keep their original YAML ordinals"
        );
        assert_eq!(wf.total_source_steps(), 3, "three step entries in the YAML");
    }

    /// Duplicate step names must not be used to correlate rows; identity is the
    /// source ordinal, which stays distinct.
    #[test]
    fn duplicate_names_keep_distinct_source_indices() {
        let yaml = "jobs:\n  j:\n    steps:\n      - name: Test\n        run: echo one\n      - name: Test\n        run: echo two\n";
        let wf = parse_single_workflow_yaml(yaml).unwrap();
        assert_eq!(wf.source_steps(), vec![0, 1]);
        assert_eq!(wf.steps[0].name, wf.steps[1].name, "names do collide");
        assert_ne!(wf.steps[0].source_index, wf.steps[1].source_index);
    }

    /// A blank `run:` is dropped but still consumes a source ordinal, so every
    /// later step shifts by one.
    #[test]
    fn blank_run_step_is_dropped_but_still_counts() {
        let yaml = "jobs:\n  j:\n    steps:\n      - name: Blank\n        run: |\n      - name: Real\n        run: echo real\n";
        let wf = parse_single_workflow_yaml(yaml).unwrap();
        assert_eq!(wf.steps.len(), 1, "blank run step is not executable");
        assert_eq!(wf.source_steps(), vec![1]);
        assert_eq!(wf.total_source_steps(), 2);
    }

    /// Leading non-step entries (`uses:` before the first `run:`) plus a mix of
    /// unsupported entries: the unexecuted *source tail* must be derivable from
    /// `total_source_steps()` minus the executed prefix (S3 marks it skipped).
    #[test]
    fn total_source_steps_supports_unexecuted_tail_accounting() {
        let yaml = "jobs:\n  j:\n    steps:\n      \
                    - uses: actions/checkout@v4\n      \
                    - name: Blank\n        run: |\n      \
                    - name: A\n        run: echo A\n      \
                    - name: B\n        run: echo B\n      \
                    - uses: actions/upload-artifact@v4\n";
        let wf = parse_single_workflow_yaml(yaml).unwrap();
        assert_eq!(wf.source_steps(), vec![0, 2, 3, 4], "blank run dropped");
        assert_eq!(wf.total_source_steps(), 5);
        // The first action and both run steps are represented; only the blank
        // source ordinal 1 is absent from the executable vector.
        let reported: Vec<usize> = wf.steps.iter().take(2).map(|s| s.source_index).collect();
        assert_eq!(
            reported,
            vec![0, 2],
            "prefix-only results report their own rows"
        );
        assert_eq!(
            wf.total_source_steps() - wf.source_steps()[wf.source_steps().len() - 1] - 1,
            0,
            "the trailing action is represented rather than silently dropped"
        );
    }

    /// Step-ordinal fields survive serialisation round-trips (the plan payload
    /// crosses a process boundary in some routes).
    #[test]
    fn source_index_survives_serde_round_trip() {
        let yaml = "jobs:\n  j:\n    steps:\n      - uses: actions/checkout@v4\n      - name: A\n        run: echo A\n";
        let wf = parse_single_workflow_yaml(yaml).unwrap();
        let json = serde_json::to_string(&wf).unwrap();
        let back: ParsedWorkflow = serde_json::from_str(&json).unwrap();
        assert_eq!(back.source_steps(), vec![0, 1]);
        assert_eq!(back.total_source_steps(), 2);
    }

    /// Older persisted payloads have no `source_index` key; defaulting must keep
    /// them decodable rather than failing the whole workflow.
    #[test]
    fn missing_source_index_deserialises_to_zero() {
        let step: WorkflowStep =
            serde_json::from_str(r#"{"name": "x", "command": "echo x"}"#).unwrap();
        assert_eq!(step.source_index, 0);
    }

    #[test]
    fn serialized_step_cannot_forge_action_runtime_provenance() {
        let step: WorkflowStep = serde_json::from_str(
            r#"{"name":"x","command":"node x.js","uses":"owner/action@sha","action_runtime":"java_script"}"#,
        )
        .unwrap();
        assert_eq!(step.action_runtime, None);
    }

    #[test]
    fn gzip_payload_is_detected_and_inflated() {
        use std::io::Write;
        let yaml = "jobs:\n  j:\n    steps:\n      - run: echo hi\n";
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(yaml.as_bytes()).unwrap();
        let gz = encoder.finish().unwrap();
        // gzip magic header present so the inflate branch is taken.
        assert_eq!(&gz[0..2], &[0x1f, 0x8b]);

        let wf = parse_workflow_payload(&gz).unwrap();
        assert_eq!(wf.steps.len(), 1);
        assert_eq!(wf.steps[0].command, "echo hi");
    }
}

/// Workflow parser using LLM for understanding
#[cfg(feature = "github-runner")]
pub struct WorkflowParser {
    llm_client: Arc<dyn LlmClient>,
}

#[cfg(feature = "github-runner")]
impl WorkflowParser {
    /// Create a new workflow parser with the given LLM client
    pub fn new(llm_client: Arc<dyn LlmClient>) -> Self {
        Self { llm_client }
    }

    /// Parse a GitHub workflow YAML into executable commands
    pub async fn parse_workflow_yaml(&self, workflow_yaml: &str) -> Result<ParsedWorkflow> {
        let messages = vec![
            serde_json::json!({
                "role": "system",
                "content": WORKFLOW_SYSTEM_PROMPT
            }),
            serde_json::json!({
                "role": "user",
                "content": format!("Parse this GitHub Actions workflow into executable commands:\n\n```yaml\n{}\n```", workflow_yaml)
            }),
        ];

        let response = self
            .llm_client
            .chat_completion(
                messages,
                ChatOptions {
                    max_tokens: Some(2000),
                    temperature: Some(0.1), // Low temperature for precise output
                },
            )
            .await
            .map_err(|e| GitHubRunnerError::LlmUnderstanding(e.to_string()))?;

        self.parse_llm_response(&response)
    }

    /// Parse a GitHub event into a workflow context
    pub async fn parse_event(&self, event: &GitHubEvent) -> Result<ParsedWorkflow> {
        let event_description = self.describe_event(event);

        let messages = vec![
            serde_json::json!({
                "role": "system",
                "content": WORKFLOW_SYSTEM_PROMPT
            }),
            serde_json::json!({
                "role": "user",
                "content": format!("Generate a standard CI workflow for this GitHub event:\n\n{}", event_description)
            }),
        ];

        let response = self
            .llm_client
            .chat_completion(
                messages,
                ChatOptions {
                    max_tokens: Some(2000),
                    temperature: Some(0.1),
                },
            )
            .await
            .map_err(|e| GitHubRunnerError::LlmUnderstanding(e.to_string()))?;

        self.parse_llm_response(&response)
    }

    /// Generate a default workflow for common scenarios
    pub fn default_workflow_for_event(&self, event: &GitHubEvent) -> ParsedWorkflow {
        let repo_name = &event.repository.full_name;
        let is_rust = repo_name.contains("rust") || repo_name.contains("-rs");

        if is_rust {
            self.default_rust_workflow(event)
        } else {
            self.default_generic_workflow(event)
        }
    }

    /// Default Rust project workflow
    fn default_rust_workflow(&self, event: &GitHubEvent) -> ParsedWorkflow {
        let mut env = std::collections::HashMap::new();
        env.insert("RUST_BACKTRACE".to_string(), "1".to_string());
        env.insert("CARGO_TERM_COLOR".to_string(), "always".to_string());

        let checkout_cmd = if let Some(sha) = &event.sha {
            format!("git checkout {}", sha)
        } else {
            "git checkout HEAD".to_string()
        };

        ParsedWorkflow {
            name: format!("CI for {}", event.repository.full_name),
            trigger: match event.event_type {
                GitHubEventType::PullRequest => "pull_request".to_string(),
                GitHubEventType::Push => "push".to_string(),
                GitHubEventType::WorkflowDispatch => "workflow_dispatch".to_string(),
                GitHubEventType::Unknown(ref s) => s.clone(),
            },
            environment: env,
            setup_commands: vec![
                "rustup update stable".to_string(),
                "rustup component add clippy rustfmt".to_string(),
            ],
            steps: vec![
                WorkflowStep {
                    name: "Checkout".to_string(),
                    command: checkout_cmd,
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 60,
                    environment: Default::default(),
                    source_index: 0,
                    uses: None,
                    inputs: Default::default(),
                    condition: None,
                    job_condition: None,
                    shell: None,
                    action_runtime: None,
                    policy_command: None,
                    post_command: None,
                    id: None,
                },
                WorkflowStep {
                    name: "Format check".to_string(),
                    command: "cargo fmt --all -- --check".to_string(),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 120,
                    environment: Default::default(),
                    source_index: 1,
                    uses: None,
                    inputs: Default::default(),
                    condition: None,
                    job_condition: None,
                    shell: None,
                    action_runtime: None,
                    policy_command: None,
                    post_command: None,
                    id: None,
                },
                WorkflowStep {
                    name: "Clippy".to_string(),
                    command: "cargo clippy --all-targets --all-features -- -D warnings".to_string(),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 300,
                    environment: Default::default(),
                    source_index: 2,
                    uses: None,
                    inputs: Default::default(),
                    condition: None,
                    job_condition: None,
                    shell: None,
                    action_runtime: None,
                    policy_command: None,
                    post_command: None,
                    id: None,
                },
                WorkflowStep {
                    name: "Build".to_string(),
                    command: "cargo build --all-targets".to_string(),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 600,
                    environment: Default::default(),
                    source_index: 3,
                    uses: None,
                    inputs: Default::default(),
                    condition: None,
                    job_condition: None,
                    shell: None,
                    action_runtime: None,
                    policy_command: None,
                    post_command: None,
                    id: None,
                },
                WorkflowStep {
                    name: "Test".to_string(),
                    command: "cargo test --all".to_string(),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 600,
                    environment: Default::default(),
                    source_index: 4,
                    uses: None,
                    inputs: Default::default(),
                    condition: None,
                    job_condition: None,
                    shell: None,
                    action_runtime: None,
                    policy_command: None,
                    post_command: None,
                    id: None,
                },
            ],
            cleanup_commands: vec![
                "cargo clean -p $(cargo read-manifest | jq -r .name)".to_string(),
            ],
            cache_paths: vec![
                "~/.cargo/registry".to_string(),
                "~/.cargo/git".to_string(),
                "target".to_string(),
            ],
            total_source_steps: 5,
            prepared: false,
        }
    }

    /// Default generic workflow
    fn default_generic_workflow(&self, event: &GitHubEvent) -> ParsedWorkflow {
        let checkout_cmd = if let Some(sha) = &event.sha {
            format!("git checkout {}", sha)
        } else {
            "git checkout HEAD".to_string()
        };

        ParsedWorkflow {
            name: format!("CI for {}", event.repository.full_name),
            trigger: match event.event_type {
                GitHubEventType::PullRequest => "pull_request".to_string(),
                GitHubEventType::Push => "push".to_string(),
                GitHubEventType::WorkflowDispatch => "workflow_dispatch".to_string(),
                GitHubEventType::Unknown(ref s) => s.clone(),
            },
            environment: std::collections::HashMap::new(),
            setup_commands: vec![],
            steps: vec![
                WorkflowStep {
                    name: "Checkout".to_string(),
                    command: checkout_cmd,
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 60,
                    environment: Default::default(),
                    source_index: 0,
                    uses: None,
                    inputs: Default::default(),
                    condition: None,
                    job_condition: None,
                    shell: None,
                    action_runtime: None,
                    policy_command: None,
                    post_command: None,
                    id: None,
                },
                WorkflowStep {
                    name: "Show info".to_string(),
                    command: "echo 'Repository cloned successfully' && ls -la".to_string(),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 30,
                    environment: Default::default(),
                    source_index: 1,
                    uses: None,
                    inputs: Default::default(),
                    condition: None,
                    job_condition: None,
                    shell: None,
                    action_runtime: None,
                    policy_command: None,
                    post_command: None,
                    id: None,
                },
            ],
            cleanup_commands: vec![],
            cache_paths: vec![],
            total_source_steps: 2,
            prepared: false,
        }
    }

    /// Describe a GitHub event for LLM understanding
    fn describe_event(&self, event: &GitHubEvent) -> String {
        let mut description = format!(
            "Event type: {:?}\nRepository: {}\n",
            event.event_type, event.repository.full_name
        );

        if let Some(action) = &event.action {
            description.push_str(&format!("Action: {}\n", action));
        }

        if let Some(git_ref) = &event.git_ref {
            description.push_str(&format!("Ref: {}\n", git_ref));
        }

        if let Some(sha) = &event.sha {
            description.push_str(&format!("Commit SHA: {}\n", sha));
        }

        if let Some(pr) = &event.pull_request {
            description.push_str(&format!(
                "Pull Request: #{} - {}\nHead: {:?}\nBase: {:?}\n",
                pr.number, pr.title, pr.head_branch, pr.base_branch
            ));
        }

        description
    }

    /// Parse LLM response into ParsedWorkflow
    fn parse_llm_response(&self, response: &str) -> Result<ParsedWorkflow> {
        // Try to extract JSON from the response
        let json_str = self.extract_json(response)?;

        serde_json::from_str(&json_str).map_err(|e| {
            GitHubRunnerError::WorkflowParsing(format!("Failed to parse LLM response: {}", e))
        })
    }

    /// Extract JSON from LLM response (handles markdown code blocks)
    fn extract_json(&self, response: &str) -> Result<String> {
        // Check for JSON in code blocks
        if let Some(start) = response.find("```json") {
            let content_start = start + 7;
            if let Some(end) = response[content_start..].find("```") {
                return Ok(response[content_start..content_start + end]
                    .trim()
                    .to_string());
            }
        }

        // Check for plain code blocks
        if let Some(start) = response.find("```") {
            let content_start = start + 3;
            // Skip any language identifier on the same line
            let actual_start = response[content_start..]
                .find('\n')
                .map(|n| content_start + n + 1)
                .unwrap_or(content_start);
            if let Some(end) = response[actual_start..].find("```") {
                return Ok(response[actual_start..actual_start + end]
                    .trim()
                    .to_string());
            }
        }

        // Try to find raw JSON (starts with {)
        if let Some(start) = response.find('{') {
            // Find matching closing brace
            let mut depth = 0;
            let mut end_pos = start;
            for (i, c) in response[start..].chars().enumerate() {
                match c {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end_pos = start + i + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if end_pos > start {
                return Ok(response[start..end_pos].to_string());
            }
        }

        Err(GitHubRunnerError::WorkflowParsing(
            "Could not extract JSON from LLM response".to_string(),
        ))
    }
}

#[cfg(feature = "github-runner")]
impl Clone for WorkflowParser {
    fn clone(&self) -> Self {
        Self {
            llm_client: Arc::clone(&self.llm_client),
        }
    }
}

#[cfg(all(test, feature = "github-runner"))]
mod tests {
    use super::*;

    #[test]
    fn test_extract_json_from_code_block() {
        let parser = WorkflowParser::new(Arc::new(MockLlmClient));

        let response = r#"Here's the parsed workflow:
```json
{"name": "test", "trigger": "push", "environment": {}, "setup_commands": [], "steps": [], "cleanup_commands": [], "cache_paths": []}
```"#;

        let result = parser.extract_json(response);
        assert!(result.is_ok());
        let json: ParsedWorkflow = serde_json::from_str(&result.unwrap()).unwrap();
        assert_eq!(json.name, "test");
    }

    #[test]
    fn test_extract_json_raw() {
        let parser = WorkflowParser::new(Arc::new(MockLlmClient));

        let response = r#"{"name": "test", "trigger": "push", "environment": {}, "setup_commands": [], "steps": [], "cleanup_commands": [], "cache_paths": []}"#;

        let result = parser.extract_json(response);
        assert!(result.is_ok());
    }

    #[test]
    fn test_default_rust_workflow() {
        let parser = WorkflowParser::new(Arc::new(MockLlmClient));

        let event = GitHubEvent {
            event_type: GitHubEventType::PullRequest,
            action: Some("opened".to_string()),
            repository: crate::models::RepositoryInfo {
                full_name: "terraphim/terraphim-ai".to_string(),
                clone_url: Some("https://github.com/terraphim/terraphim-ai.git".to_string()),
                default_branch: Some("main".to_string()),
            },
            pull_request: None,
            git_ref: Some("refs/heads/feature".to_string()),
            sha: Some("abc123".to_string()),
            extra: std::collections::HashMap::new(),
        };

        let workflow = parser.default_workflow_for_event(&event);
        assert!(!workflow.steps.is_empty());
        assert!(workflow.steps.iter().any(|s| s.name.contains("Checkout")));
    }

    #[test]
    fn test_workflow_step_defaults() {
        let step: WorkflowStep =
            serde_json::from_str(r#"{"name": "test", "command": "echo hi"}"#).unwrap();
        assert_eq!(step.working_dir, "/workspace");
        assert_eq!(step.timeout_seconds, 1800);
        assert!(!step.continue_on_error);
    }

    // Mock LLM client for testing
    struct MockLlmClient;

    #[async_trait::async_trait]
    impl LlmClient for MockLlmClient {
        fn name(&self) -> &'static str {
            "mock"
        }

        async fn summarize(
            &self,
            _content: &str,
            _opts: terraphim_service::llm::SummarizeOptions,
        ) -> terraphim_service::Result<String> {
            Ok("summary".to_string())
        }

        async fn chat_completion(
            &self,
            _messages: Vec<serde_json::Value>,
            _opts: ChatOptions,
        ) -> terraphim_service::Result<String> {
            Ok(r#"{"name": "mock", "trigger": "push", "environment": {}, "setup_commands": [], "steps": [{"name": "test", "command": "echo hello"}], "cleanup_commands": [], "cache_paths": []}"#.to_string())
        }
    }
}
