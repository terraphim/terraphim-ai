//! Decode a Gitea `WorkflowPayload` into a [`ParsedWorkflow`], and extract the
//! repository name from the task context (for the coexistence guard).

use crate::types::Task;
use crate::{Result, RunnerError};
use base64::Engine;
use std::collections::BTreeMap;
use terraphim_github_runner::{ParsedWorkflow, parse_workflow_payload};

const MAX_EVENT_CONTEXT_BYTES: usize = 1024 * 1024;

/// Decode `task.workflow_payload` (base64 SingleWorkflow YAML, maybe gzip) into a
/// [`ParsedWorkflow`] using the shared parser.
pub fn compile_task(task: &Task) -> Result<ParsedWorkflow> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(task.workflow_payload.trim())
        .map_err(|e| RunnerError::Compile(format!("workflow_payload is not valid base64: {e}")))?;
    parse_workflow_payload(&bytes).map_err(|e| RunnerError::Compile(e.to_string()))
}

/// Read a string field from the task context, tolerating both shapes Gitea
/// uses: the whole context Struct mirrors the GitHub `github` context, so the
/// value is normally top-level (`context.<key>`), but some fixtures/older
/// payloads nest it under a `github` object (`context.github.<key>`). We try
/// the nested form first, then the top-level form, for each candidate key.
fn scalar(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(value) => Some(value.clone()),
        serde_json::Value::Bool(value) => Some(value.to_string()),
        serde_json::Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

pub(crate) fn context_scalar(task: &Task, path: &str) -> Result<Option<String>> {
    if let Some(event_path) = path.strip_prefix("event.") {
        let Some(event) = event_payload(task)? else {
            return Ok(None);
        };
        let Some(value) = event_path
            .split('.')
            .try_fold(&event, |value, segment| value.get(segment))
        else {
            return Ok(None);
        };
        return scalar(value).map(Some).ok_or_else(|| {
            RunnerError::Compile(format!(
                "github context path `{path}` is not a scalar value"
            ))
        });
    }
    let mut non_scalar = false;
    for root in [task.context.get("github"), Some(&task.context)]
        .into_iter()
        .flatten()
    {
        let Some(value) = path
            .split('.')
            .try_fold(root, |value, segment| value.get(segment))
        else {
            continue;
        };
        if let Some(value) = scalar(value) {
            return Ok(Some(value));
        }
        if path == "repository"
            && let Some(value) = value.get("full_name").and_then(serde_json::Value::as_str)
        {
            return Ok(Some(value.to_string()));
        }
        non_scalar = true;
    }
    if non_scalar {
        Err(RunnerError::Compile(format!(
            "github context path `{path}` is not a scalar value"
        )))
    } else {
        Ok(None)
    }
}

fn context_str(task: &Task, keys: &[&str]) -> Result<Option<String>> {
    let mut first_error = None;
    for key in keys {
        match context_scalar(task, key) {
            Ok(Some(value)) => return Ok(Some(value)),
            Ok(None) => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        };
    }
    first_error.map_or(Ok(None), Err)
}

/// Extract the repository (`owner/name`) from the task context. Live Gitea sends
/// it as a top-level string; an object form (`{ "full_name": "owner/name" }`)
/// is also tolerated.
pub fn repository(task: &Task) -> Result<Option<String>> {
    let Some(repository) = context_str(task, &["repository"])? else {
        return Ok(None);
    };
    let mut components = repository.split('/');
    let owner = components.next().unwrap_or_default();
    let name = components.next().unwrap_or_default();
    let valid = !owner.is_empty()
        && !name.is_empty()
        && components.next().is_none()
        && [owner, name].into_iter().all(|component| {
            component != "."
                && component != ".."
                && component
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        });
    if !valid {
        return Err(RunnerError::Compile(
            "github context `repository` must be a safe `owner/name` string".to_string(),
        ));
    }
    Ok(Some(repository))
}

/// Extract the commit SHA from the task context. Live Gitea sends `sha` at the
/// top level; `head_sha`/`headSha` are tolerated as alternates.
pub fn head_sha(task: &Task) -> Result<Option<String>> {
    let Some(sha) = context_str(task, &["sha", "head_sha", "headSha"])? else {
        return Ok(None);
    };
    if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(RunnerError::Compile(
            "github context commit SHA must be a full 40-character hexadecimal object id"
                .to_string(),
        ));
    }
    Ok(Some(sha))
}

/// Build the standard Actions context environment inherited by every step.
///
/// The SHA aliases are emitted together whenever the task provides its head
/// commit. Other values are included only when present in the payload.
pub fn step_environment(task: &Task) -> Result<BTreeMap<String, String>> {
    let mut environment = BTreeMap::new();
    if let Some(sha) = head_sha(task)? {
        environment.insert("GITHUB_SHA".to_string(), sha.clone());
        environment.insert("GITEA_SHA".to_string(), sha);
    }
    if let Some(value) = context_str(task, &["ref", "git_ref"])? {
        environment.insert("GITHUB_REF".to_string(), value);
    }
    environment.insert("GITHUB_EVENT_NAME".to_string(), event_name(task)?);
    if let Some(repository) = repository(task)? {
        environment.insert("GITHUB_REPOSITORY".to_string(), repository);
    }
    if let Some(api_url) = context_str(task, &["api_url"])? {
        environment.insert("GITHUB_API_URL".to_string(), api_url.clone());
        if context_str(task, &["server_url"])?.is_none()
            && let Some(server_url) = api_url.strip_suffix("/api/v1")
        {
            environment.insert("GITHUB_SERVER_URL".to_string(), server_url.to_string());
        }
    }
    for (name, key) in [
        ("GITHUB_SERVER_URL", "server_url"),
        ("GITHUB_GRAPHQL_URL", "graphql_url"),
    ] {
        if let Some(value) = context_str(task, &[key])? {
            environment.insert(name.to_string(), value);
        }
    }
    Ok(environment)
}

/// Event object exposed to JavaScript actions through `GITHUB_EVENT_PATH`.
pub fn event_payload(task: &Task) -> Result<Option<serde_json::Value>> {
    let mut first_error = None;
    for event in [task.context.get("github"), Some(&task.context)]
        .into_iter()
        .flatten()
        .filter_map(|root| root.get("event"))
    {
        if event.is_object() {
            let encoded = serde_json::to_vec(event).map_err(|error| {
                RunnerError::Compile(format!(
                    "github event object cannot be canonicalized: {error}"
                ))
            })?;
            if encoded.len() > MAX_EVENT_CONTEXT_BYTES {
                first_error.get_or_insert_with(|| {
                    RunnerError::Compile(format!(
                        "github event object exceeds the {MAX_EVENT_CONTEXT_BYTES}-byte native runner limit"
                    ))
                });
                continue;
            }
            return Ok(Some(event.clone()));
        }
        if let Some(encoded) = event.as_str() {
            if encoded.len() > MAX_EVENT_CONTEXT_BYTES {
                first_error.get_or_insert_with(|| {
                    RunnerError::Compile(format!(
                        "github event JSON exceeds the {MAX_EVENT_CONTEXT_BYTES}-byte native runner limit"
                    ))
                });
                continue;
            }
            if encoded.trim_start().starts_with('{') {
                match serde_json::from_str::<serde_json::Value>(encoded) {
                    Ok(value) if value.is_object() => return Ok(Some(value)),
                    Ok(_) => {
                        first_error.get_or_insert_with(|| {
                            RunnerError::Compile(
                                "github event JSON must decode to an object".to_string(),
                            )
                        });
                    }
                    Err(error) => {
                        first_error.get_or_insert_with(|| {
                            RunnerError::Compile(format!("github event JSON is malformed: {error}"))
                        });
                    }
                }
            }
        } else if !event.is_null() {
            first_error.get_or_insert_with(|| {
                RunnerError::Compile(
                    "github event must be an object or a JSON-encoded object string".to_string(),
                )
            });
        }
    }
    first_error.map_or(Ok(None), Err)
}

pub fn workflow_git_auth_environment(
    origin_url: &str,
    token: &str,
) -> Result<BTreeMap<String, String>> {
    if token.is_empty()
        || origin_url.contains(['\r', '\n'])
        || !(origin_url.starts_with("https://") || origin_url.starts_with("http://"))
    {
        return Err(RunnerError::Checkout(
            "workflow git authentication requires a non-empty token and an HTTP(S) origin"
                .to_string(),
        ));
    }
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"));
    Ok(BTreeMap::from([
        ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
        (
            "GIT_CONFIG_KEY_0".to_string(),
            format!("http.{origin_url}.extraHeader"),
        ),
        (
            "GIT_CONFIG_VALUE_0".to_string(),
            format!("Authorization: Basic {basic}"),
        ),
        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
        ("GIT_ASKPASS".to_string(), String::new()),
        ("GCM_INTERACTIVE".to_string(), "never".to_string()),
    ]))
}

/// Extract the per-job repository token used to authenticate the checkout.
///
/// Gitea generates an automatic token for each workflow run, exposed as
/// `${{ github.token }}` (context `token`) and `${{ secrets.GITHUB_TOKEN }}`.
/// This token -- not the runner's registration token -- grants git read access
/// to the repository for the duration of the job. Prefer the context value,
/// then the secret.
pub fn job_token(task: &Task) -> Result<Option<String>> {
    Ok(context_str(task, &["token"])?.or_else(|| task.secrets.get("GITHUB_TOKEN").cloned()))
}

/// Workflow trigger name for commit-status context (e.g. `push`, `workflow_dispatch`).
pub fn event_name(task: &Task) -> Result<String> {
    if let Some(name) = context_str(task, &["event_name"])? {
        return Ok(name);
    }
    for root in [task.context.get("github"), Some(&task.context)]
        .into_iter()
        .flatten()
    {
        if let Some(name) = root.get("event").and_then(serde_json::Value::as_str)
            && !name.trim_start().starts_with('{')
        {
            return Ok(name.to_string());
        }
    }
    Ok("push".to_string())
}

/// First job id under `jobs:` in the SingleWorkflow YAML (e.g. `build`).
pub fn first_job_id(task: &Task) -> Option<String> {
    decoded_workflow_yaml(task).and_then(|yaml| parse_first_job_id(&yaml))
}

/// First job's `runs-on` labels from the decoded SingleWorkflow YAML.
pub fn job_runs_on(task: &Task) -> Vec<String> {
    let Some(yaml) = decoded_workflow_yaml(task) else {
        return Vec::new();
    };
    let Ok(doc) = terraphim_yaml::from_str::<terraphim_yaml::Value>(&yaml) else {
        return Vec::new();
    };
    let Some(job_id) = parse_first_job_id(&yaml) else {
        return Vec::new();
    };
    let Some(runs_on) = doc
        .get("jobs")
        .and_then(|jobs| jobs.get(job_id.as_str()))
        .and_then(|job| job.get("runs-on"))
    else {
        return Vec::new();
    };
    if let Some(single) = runs_on.as_str() {
        return vec![single.to_string()];
    }
    runs_on
        .as_sequence()
        .map(|seq| {
            seq.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// First job's `timeout-minutes` value from the decoded SingleWorkflow YAML, if present.
pub fn job_timeout_minutes(task: &Task) -> Option<u64> {
    let yaml = decoded_workflow_yaml(task)?;
    let doc = terraphim_yaml::from_str::<terraphim_yaml::Value>(&yaml).ok()?;
    let job_id = parse_first_job_id(&yaml)?;
    let value = doc
        .get("jobs")?
        .get(job_id.as_str())?
        .get("timeout-minutes")?;
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.parse::<u64>().ok()))
        .filter(|m| *m > 0)
}

fn decoded_workflow_yaml(task: &Task) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(task.workflow_payload.trim())
        .ok()?;
    let yaml = if bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        use std::io::Read;
        let mut decoder = flate2::read::GzDecoder::new(bytes.as_slice());
        let mut s = String::new();
        decoder.read_to_string(&mut s).ok()?;
        s
    } else {
        String::from_utf8(bytes).ok()?
    };
    Some(yaml)
}

fn raw_workflow_name(task: &Task) -> Option<String> {
    let yaml = decoded_workflow_yaml(task)?;
    terraphim_yaml::from_str::<terraphim_yaml::Value>(&yaml)
        .ok()?
        .get("name")?
        .as_str()
        .map(str::to_string)
}

fn parse_first_job_id(yaml: &str) -> Option<String> {
    let mut in_jobs = false;
    for line in yaml.lines() {
        if line.trim() == "jobs:" {
            in_jobs = true;
            continue;
        }
        if !in_jobs {
            continue;
        }
        // Top-level job key: exactly two leading spaces, no third.
        if line.starts_with("  ") && !line.starts_with("   ") {
            let key = line.trim().trim_end_matches(':').trim();
            if !key.is_empty()
                && key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return Some(key.to_string());
            }
        }
    }
    None
}

/// Gitea branch-protection context for native-ci (e.g. `native-ci / build (push)`).
pub fn commit_status_context(task: &Task, workflow: &ParsedWorkflow) -> Result<String> {
    let wf_name = if workflow.name.is_empty() || workflow.name == "default" {
        raw_workflow_name(task).unwrap_or_else(|| "native-ci".to_string())
    } else {
        workflow.name.clone()
    };
    let job = first_job_id(task).unwrap_or_else(|| "build".to_string());
    let event = event_name(task)?;
    Ok(format!("{wf_name} / {job} ({event})"))
}

/// Validate the load-bearing context contract of the exact PR #230 workflows.
///
/// No captured live task payload is available in this worktree. This is a
/// deployment preflight contract for the documented object and JSON-string
/// encodings; a live rollout must still confirm the target instance emits it.
pub fn validate_pr230_context(task: &Task, workflow: &ParsedWorkflow) -> Result<()> {
    if !matches!(workflow.name.as_str(), "Blast radius guard" | "labeler") {
        return Ok(());
    }
    let repository = repository(task)?.ok_or_else(|| {
        RunnerError::Compile("PR #230 context is missing github.repository".to_string())
    })?;
    let sha = head_sha(task)?.ok_or_else(|| {
        RunnerError::Compile("PR #230 context is missing the runner-owned github.sha".to_string())
    })?;
    let api_url = context_str(task, &["api_url"])?.ok_or_else(|| {
        RunnerError::Compile("PR #230 context is missing github.api_url".to_string())
    })?;
    if !(api_url.starts_with("https://") || api_url.starts_with("http://")) {
        return Err(RunnerError::Compile(
            "PR #230 github.api_url must be HTTP(S)".to_string(),
        ));
    }
    if job_token(task)?.is_none() {
        return Err(RunnerError::Compile(
            "PR #230 context is missing the per-job github.token".to_string(),
        ));
    }
    let event = event_payload(task)?.ok_or_else(|| {
        RunnerError::Compile("PR #230 context is missing the github.event object".to_string())
    })?;
    let pull_request = event
        .get("pull_request")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            RunnerError::Compile("PR #230 github.event.pull_request must be an object".to_string())
        })?;
    let number = pull_request
        .get("number")
        .and_then(serde_json::Value::as_u64)
        .filter(|number| *number > 0)
        .ok_or_else(|| {
            RunnerError::Compile(
                "PR #230 github.event.pull_request.number must be a positive integer".to_string(),
            )
        })?;
    let _ = number;
    pull_request
        .get("title")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            RunnerError::Compile(
                "PR #230 github.event.pull_request.title must be a string".to_string(),
            )
        })?;
    pull_request
        .get("draft")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| {
            RunnerError::Compile(
                "PR #230 github.event.pull_request.draft must be boolean".to_string(),
            )
        })?;
    let labels = pull_request
        .get("labels")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            RunnerError::Compile(
                "PR #230 github.event.pull_request.labels must be an array".to_string(),
            )
        })?;
    if labels.iter().any(|label| {
        label
            .get("name")
            .and_then(serde_json::Value::as_str)
            .is_none()
    }) {
        return Err(RunnerError::Compile(
            "PR #230 pull-request labels must contain string names".to_string(),
        ));
    }
    let base = pull_request
        .get("base")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| RunnerError::Compile("PR #230 pull-request base is missing".to_string()))?;
    let head = pull_request
        .get("head")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| RunnerError::Compile("PR #230 pull-request head is missing".to_string()))?;
    let base_sha = required_event_sha(base, "base.sha")?;
    required_event_sha(head, "head.sha")?;
    if base_sha != sha {
        return Err(RunnerError::Compile(
            "PR #230 requires github.sha to equal github.event.pull_request.base.sha".to_string(),
        ));
    }
    let base_ref = base
        .get("ref")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            RunnerError::Compile(
                "PR #230 github.event.pull_request.base.ref must be a non-empty string".to_string(),
            )
        })?;
    let task_ref = context_str(task, &["ref", "git_ref"])?
        .ok_or_else(|| RunnerError::Compile("PR #230 context is missing github.ref".to_string()))?;
    if task_ref != format!("refs/heads/{base_ref}") {
        return Err(RunnerError::Compile(
            "PR #230 requires github.ref to identify pull_request.base.ref".to_string(),
        ));
    }
    if repository.split_once('/').is_none() {
        return Err(RunnerError::Compile(
            "PR #230 repository identity is malformed".to_string(),
        ));
    }
    Ok(())
}

fn required_event_sha<'a>(
    object: &'a serde_json::Map<String, serde_json::Value>,
    label: &str,
) -> Result<&'a str> {
    let sha = object
        .get("sha")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| RunnerError::Compile(format!("PR #230 {label} must be a string")))?;
    if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(RunnerError::Compile(format!(
            "PR #230 {label} must be a full 40-character hexadecimal object id"
        )));
    }
    Ok(sha)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn decodes_payload_and_context() {
        let yaml = "jobs:\n  j:\n    steps:\n      - run: echo hi\n";
        let task = Task {
            id: 1,
            workflow_payload: base64::engine::general_purpose::STANDARD.encode(yaml),
            context: serde_json::json!({"github": {"repository": "terraphim/terraphim-core", "sha": "0123456789abcdef0123456789abcdef01234567"}}),
            ..Task::default()
        };
        let wf = compile_task(&task).unwrap();
        assert_eq!(wf.steps.len(), 1);
        assert_eq!(
            repository(&task).unwrap().as_deref(),
            Some("terraphim/terraphim-core")
        );
        assert_eq!(
            head_sha(&task).unwrap().as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
    }

    #[test]
    fn action_context_exports_gitea_api_and_event_payload() {
        let task = Task {
            context: serde_json::json!({
                "api_url": "https://gitea.invalid/api/v1",
                "github": {"event": {"pull_request": {"number": 230}}}
            }),
            ..Task::default()
        };
        let environment = step_environment(&task).unwrap();
        assert_eq!(
            environment["GITHUB_API_URL"],
            "https://gitea.invalid/api/v1"
        );
        assert_eq!(environment["GITHUB_SERVER_URL"], "https://gitea.invalid");
        assert_eq!(
            event_payload(&task).unwrap().unwrap()["pull_request"]["number"],
            230
        );
    }

    #[test]
    fn context_accessors_use_valid_fallbacks_and_canonical_event_objects() {
        let task = Task {
            context: serde_json::json!({
                "github": {
                    "repository": {"full_name": "terraphim/gitea"},
                    "event": "pull_request"
                },
                "repository": "fallback/repository",
                "event": {"pull_request": {"number": 230}}
            }),
            ..Task::default()
        };
        assert_eq!(
            repository(&task).unwrap().as_deref(),
            Some("terraphim/gitea")
        );
        assert_eq!(
            event_payload(&task).unwrap().unwrap()["pull_request"]["number"],
            230
        );
    }

    #[test]
    fn repository_and_sha_distinguish_absent_malformed_and_valid_fallback() {
        let absent = Task::default();
        assert_eq!(repository(&absent).unwrap(), None);
        assert_eq!(head_sha(&absent).unwrap(), None);

        let malformed = Task {
            context: serde_json::json!({
                "repository": {"owner": "terraphim", "name": "gitea"},
                "sha": "not-a-full-commit"
            }),
            ..Task::default()
        };
        assert!(repository(&malformed).is_err());
        assert!(head_sha(&malformed).is_err());

        let fallback = Task {
            context: serde_json::json!({
                "github": {
                    "repository": {"owner": "invalid"},
                    "sha": {"invalid": true}
                },
                "repository": "terraphim/gitea",
                "sha": "0123456789abcdef0123456789abcdef01234567"
            }),
            ..Task::default()
        };
        assert_eq!(
            repository(&fallback).unwrap().as_deref(),
            Some("terraphim/gitea")
        );
        assert_eq!(
            head_sha(&fallback).unwrap().as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
    }

    #[test]
    fn json_encoded_event_object_is_canonical_for_context_and_actions() {
        let task = Task {
            context: serde_json::json!({
                "event": r#"{"pull_request":{"number":230,"draft":false}}"#
            }),
            ..Task::default()
        };
        assert_eq!(
            context_scalar(&task, "event.pull_request.number").unwrap(),
            Some("230".to_string())
        );
        assert_eq!(
            event_payload(&task).unwrap().unwrap()["pull_request"]["draft"],
            false
        );
    }

    fn pr230_context(event: serde_json::Value) -> Task {
        Task {
            context: serde_json::json!({
                "repository": "terraphim/gitea",
                "sha": "0123456789abcdef0123456789abcdef01234567",
                "ref": "refs/heads/main",
                "api_url": "https://gitea.invalid/api/v1",
                "token": "synthetic-job-token",
                "event_name": "pull_request_target",
                "event": event
            }),
            ..Task::default()
        }
    }

    fn pr230_event() -> serde_json::Value {
        serde_json::json!({
            "pull_request": {
                "number": 230,
                "title": "ci: native runner",
                "draft": false,
                "labels": [{"name": "sync-owner"}],
                "base": {
                    "sha": "0123456789abcdef0123456789abcdef01234567",
                    "ref": "main"
                },
                "head": {"sha": "89abcdef0123456789abcdef0123456789abcdef"}
            }
        })
    }

    #[test]
    fn synthetic_pr230_deployment_preflight_accepts_object_and_json_string_shapes() {
        for event in [
            pr230_event(),
            serde_json::Value::String(serde_json::to_string(&pr230_event()).unwrap()),
        ] {
            let task = pr230_context(event);
            for name in ["Blast radius guard", "labeler"] {
                let workflow = ParsedWorkflow {
                    name: name.to_string(),
                    ..ParsedWorkflow::default()
                };
                validate_pr230_context(&task, &workflow).unwrap();
            }
        }
    }

    #[test]
    fn pr230_deployment_preflight_rejects_sha_and_ref_mismatch() {
        let mut task = pr230_context(pr230_event());
        task.context["sha"] = serde_json::json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let workflow = ParsedWorkflow {
            name: "labeler".to_string(),
            ..ParsedWorkflow::default()
        };
        assert!(validate_pr230_context(&task, &workflow).is_err());

        let mut task = pr230_context(pr230_event());
        task.context["ref"] = serde_json::json!("refs/heads/release");
        assert!(validate_pr230_context(&task, &workflow).is_err());
    }

    #[test]
    fn oversized_json_event_fails_closed_without_parsing() {
        let task = Task {
            context: serde_json::json!({
                "event": format!("{{\"padding\":\"{}\"}}", "x".repeat(MAX_EVENT_CONTEXT_BYTES))
            }),
            ..Task::default()
        };
        let error = event_payload(&task).unwrap_err();
        assert!(error.to_string().contains("exceeds"));
    }

    #[test]
    fn oversized_object_event_fails_closed_before_canonicalization() {
        let task = Task {
            context: serde_json::json!({
                "event": {"padding": "x".repeat(MAX_EVENT_CONTEXT_BYTES)}
            }),
            ..Task::default()
        };
        let error = event_payload(&task).unwrap_err();
        assert!(error.to_string().contains("exceeds"));
    }

    #[test]
    fn workflow_git_auth_is_url_scoped_and_keeps_token_out_of_arguments() {
        let environment = workflow_git_auth_environment(
            "https://gitea.invalid/terraphim/private.git",
            "private-job-token",
        )
        .unwrap();
        assert_eq!(environment["GIT_CONFIG_COUNT"], "1");
        assert_eq!(
            environment["GIT_CONFIG_KEY_0"],
            "http.https://gitea.invalid/terraphim/private.git.extraHeader"
        );
        assert!(environment["GIT_CONFIG_VALUE_0"].starts_with("Authorization: Basic "));
        assert!(
            environment
                .values()
                .all(|value| !value.contains("private-job-token"))
        );
    }

    #[test]
    fn commit_status_context_matches_gitea_format() {
        let yaml = "name: native-ci\njobs:\n  build:\n    runs-on: terraphim-native\n    steps:\n      - run: cargo fmt --all -- --check\n";
        let task = Task {
            id: 2,
            workflow_payload: base64::engine::general_purpose::STANDARD.encode(yaml),
            context: serde_json::json!({"event_name": "workflow_dispatch"}),
            ..Task::default()
        };
        let wf = compile_task(&task).unwrap();
        assert_eq!(
            commit_status_context(&task, &wf).unwrap(),
            "native-ci / build (workflow_dispatch)"
        );
    }

    #[test]
    fn malformed_workflow_uses_raw_identity_for_failure_status() {
        let yaml = "name: labeler\njobs:\n  pr-title:\n    steps: malformed\n";
        let task = Task {
            workflow_payload: base64::engine::general_purpose::STANDARD.encode(yaml),
            context: serde_json::json!({"event_name": "pull_request_target"}),
            ..Task::default()
        };
        assert!(compile_task(&task).is_err());
        assert_eq!(
            commit_status_context(&task, &ParsedWorkflow::default()).unwrap(),
            "labeler / pr-title (pull_request_target)"
        );
    }

    #[test]
    fn extracts_job_runs_on_and_timeout_minutes() {
        let yaml_str = "name: ci\njobs:\n  build:\n    runs-on: terraphim-fc-browser\n    timeout-minutes: 45\n    steps:\n      - run: echo ok\n";
        let task = Task {
            workflow_payload: base64::engine::general_purpose::STANDARD.encode(yaml_str),
            ..Task::default()
        };
        assert_eq!(job_runs_on(&task), vec!["terraphim-fc-browser"]);
        assert_eq!(job_timeout_minutes(&task), Some(45));

        let yaml_seq = "name: ci\njobs:\n  build:\n    runs-on: [self-hosted, terraphim-fc-wasi]\n    steps:\n      - run: echo ok\n";
        let task_seq = Task {
            workflow_payload: base64::engine::general_purpose::STANDARD.encode(yaml_seq),
            ..Task::default()
        };
        assert_eq!(
            job_runs_on(&task_seq),
            vec!["self-hosted", "terraphim-fc-wasi"]
        );
        assert_eq!(job_timeout_minutes(&task_seq), None);
    }
}
