//! Validate a live SingleWorkflow assignment. No task data goes into the execution plan.
use std::io::Read;

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::bufread::GzDecoder;
use serde_json::Value;
use terraphim_gitea_runner::types::Task;

const REPO: &str = "terraphim/terraphim-kg-agents";
const REF: &str = "refs/heads/task/kg-firecracker-smoke";
const WORKSPACE_REF: &str = "refs/heads/task/kg-workspace-ci";
const SHADOW_REF: &str = "refs/heads/task/kg-workspace-shadow";
const WORKSPACE_LABEL: &str = "terraphim-fc-workspace";
const WORKSPACE_COMMANDS: [&str; 4] = [
    "cargo fmt --all -- --check",
    "cargo clippy --workspace --all-targets -- -D warnings",
    "cargo build --workspace",
    "cargo test --workspace --lib --no-fail-fast",
];
const LIMIT: usize = 64 * 1024;
const COMMANDS: [&str; 2] = ["bash kg-step build", "bash kg-step test"];

/// Check the operator's commit pin and the assignment from the authenticated runner service.
/// Return only static diagnostics: context and payload may contain credentials.
pub fn admit(task: &Task, sha: &str) -> Result<(), &'static str> {
    if task.id <= 0 || sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid task id or operator pin");
    }
    if !matches_context(&task.context, sha, REF, &["push"]) {
        return Err("unexpected canary push context");
    }
    let yaml = unpack_workflow(&task.workflow_payload)?;
    check_workflow(&yaml)
}

/// Admit only the pinned, four-step native workspace CI assignment. No task-supplied
/// command, environment, or credential is returned to the caller.
pub fn admit_workspace(task: &Task, sha: &str) -> Result<(), &'static str> {
    if task.id <= 0 || sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid task id or operator pin");
    }
    if !matches_context(
        &task.context,
        sha,
        WORKSPACE_REF,
        &["push", "workflow_dispatch"],
    ) {
        return Err("unexpected workspace context");
    }
    check_workspace(&unpack_workflow(&task.workflow_payload)?, "build")
}

/// Return only an operator-provided pin, never a revision taken from the task.
/// The shadow branch cannot fall back to the pilot's job or push policy.
pub fn workspace_pin<'a>(
    task: &Task,
    pilot: &'a str,
    shadow: Option<&'a str>,
) -> Result<&'a str, &'static str> {
    if let Some(pin) = shadow
        && matches_context(&task.context, pin, SHADOW_REF, &["workflow_dispatch"])
    {
        if task.id <= 0 || pin.len() != 40 || !pin.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid task id or shadow pin");
        }
        check_workspace(&unpack_workflow(&task.workflow_payload)?, "shadow")?;
        return Ok(pin);
    }
    admit_workspace(task, pilot)?;
    Ok(pilot)
}

fn matches_context(context: &Value, sha: &str, wanted_ref: &str, events: &[&str]) -> bool {
    // Require every supplied alias to agree. In particular, never default a missing
    // event name to push; Gitea's `event` object is just the webhook payload.
    let (mut repo, mut branch, mut commit) = (false, false, false);
    let mut event = None;
    for ctx in std::iter::once(context).chain(context.get("github")) {
        let Some(fields) = ctx.as_object() else {
            return false;
        };
        for (key, value) in fields {
            let (seen, matches) = match key.as_str() {
                "repository" => {
                    let name = value.as_str().or_else(|| value.get("full_name")?.as_str());
                    (&mut repo, name == Some(REPO))
                }
                "ref" => (&mut branch, value == wanted_ref),
                "sha" | "head_sha" | "headSha" => (
                    &mut commit,
                    value.as_str().is_some_and(|s| s.eq_ignore_ascii_case(sha)),
                ),
                "event" if value.is_object() => continue,
                "event_name" | "eventName" | "event" => {
                    let Some(name) = value.as_str() else {
                        return false;
                    };
                    if !events.contains(&name) || event.is_some_and(|other| other != name) {
                        return false;
                    }
                    event = Some(name);
                    continue;
                }
                _ => continue,
            };
            if !matches {
                return false;
            }
            *seen = true;
        }
    }
    repo && branch && commit && event.is_some()
}

fn unpack_workflow(payload: &str) -> Result<Vec<u8>, &'static str> {
    if payload.len() > LIMIT.div_ceil(3) * 4 {
        return Err("encoded workflow too large");
    }
    let mut bytes = Vec::new();
    STANDARD
        .decode_vec(payload, &mut bytes)
        .map_err(|_| "invalid workflow encoding")?;
    if bytes.len() > LIMIT {
        return Err("workflow too large");
    }
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return Ok(bytes);
    }
    let mut gzip = GzDecoder::new(bytes.as_slice());
    let mut yaml = Vec::new();
    gzip.by_ref()
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut yaml)
        .map_err(|_| "invalid gzip workflow")?;
    if yaml.len() > LIMIT || !gzip.into_inner().is_empty() {
        return Err("oversized or trailing gzip workflow");
    }
    Ok(yaml)
}

// Gitea re-serializes the pinned workflow. Check the actual YAML structure, not
// byte equality or the line parser (which silently drops action steps).
fn check_workflow(yaml: &[u8]) -> Result<(), &'static str> {
    let workflow: serde_yaml::Value =
        serde_yaml::from_slice(yaml).map_err(|_| "invalid workflow YAML")?;
    let jobs = workflow["jobs"].as_mapping().ok_or("missing jobs")?;
    let job = jobs
        .get("canary")
        .filter(|_| jobs.len() == 1)
        .ok_or("expected only canary job")?;
    let label = &job["runs-on"];
    if label.as_str() != Some(super::LABEL)
        && !matches!(label.as_sequence().map(Vec::as_slice), Some([one]) if one.as_str() == Some(super::LABEL))
    {
        return Err("unexpected canary label");
    }
    let steps = job["steps"].as_sequence().ok_or("missing canary steps")?;
    if steps.len() != COMMANDS.len()
        || steps.iter().zip(COMMANDS).any(|(step, command)| {
            step.get("uses").is_some() || step["run"].as_str() != Some(command)
        })
    {
        return Err("unexpected canary steps");
    }
    Ok(())
}

// A normalized SingleWorkflow can omit trigger metadata and the timeout, and
// serialize runs-on as a singleton list. Never silently discard execution directives.
fn check_workspace(yaml: &[u8], job_id: &str) -> Result<(), &'static str> {
    use serde_yaml::Value as Yaml;
    fn only(value: &Yaml, keys: &[&str]) -> bool {
        value.as_mapping().is_some_and(|map| {
            map.keys()
                .all(|k| k.as_str().is_some_and(|s| keys.contains(&s)))
        })
    }
    fn dispatch_only(trigger: &Yaml) -> bool {
        match trigger {
            Yaml::String(event) => event == "workflow_dispatch",
            Yaml::Sequence(events) => {
                matches!(events.as_slice(), [one] if one.as_str() == Some("workflow_dispatch"))
            }
            Yaml::Mapping(events) if events.len() == 1 => events
                .get("workflow_dispatch")
                .is_some_and(|v| v.is_null() || only(v, &[])),
            _ => false,
        }
    }
    let workflow: Yaml = serde_yaml::from_slice(yaml).map_err(|_| "invalid workflow YAML")?;
    if !only(&workflow, &["name", "on", "jobs"]) || !only(&workflow["jobs"], &[job_id]) {
        return Err("unexpected workspace workflow");
    }
    if job_id == "shadow"
        && (workflow
            .get("name")
            .is_some_and(|v| v.as_str() != Some("kg-fc-shadow"))
            || workflow.get("on").is_some_and(|v| !dispatch_only(v)))
    {
        return Err("unexpected shadow workflow metadata");
    }
    let job = &workflow["jobs"][job_id];
    if !only(job, &["name", "runs-on", "timeout-minutes", "steps"])
        || job
            .get("timeout-minutes")
            .is_some_and(|v| v.as_u64() != Some(15) && v.as_str() != Some("15"))
    {
        return Err("unexpected workspace job directives");
    }
    let label = &job["runs-on"];
    if label.as_str() != Some(WORKSPACE_LABEL)
        && !matches!(label.as_sequence().map(Vec::as_slice), Some([one]) if one.as_str() == Some(WORKSPACE_LABEL))
    {
        return Err("unexpected workspace label");
    }
    let steps = job["steps"]
        .as_sequence()
        .ok_or("missing workspace steps")?;
    if steps.len() != WORKSPACE_COMMANDS.len()
        || steps.iter().zip(WORKSPACE_COMMANDS).any(|(step, command)| {
            !only(step, &["name", "run"]) || step["run"].as_str() != Some(command)
        })
    {
        return Err("unexpected workspace steps");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use serde_json::json;
    use std::io::Write;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    // Copy the pinned source shape so the runner builds without a sibling checkout.
    const SOURCE: &str = "name: kg-firecracker-smoke
on:
  push:
    branches: [task/kg-firecracker-smoke]
jobs:
  canary:
    runs-on: terraphim-fc-canary
    timeout-minutes: 10
    steps:
      - name: Build
        run: bash kg-step build
      - name: Verify recovery
        run: bash kg-step test
";

    fn task() -> Task {
        Task {
            id: 42,
            context: json!({"repository": REPO, "sha": SHA, "ref": REF,
                "event_name": "push", "event": {"after": SHA}, "token": "unused"}),
            workflow_payload: STANDARD.encode(SOURCE),
            ..Task::default()
        }
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn fixed_plan_compiles_to_admitted_commands() {
        let plan = terraphim_github_runner::parse_single_workflow_yaml(super::super::PLAN).unwrap();
        assert!(plan.steps.iter().map(|s| s.command.as_str()).eq(COMMANDS));
    }

    #[test]
    fn accepts_source_and_normalized_single_workflow() {
        let mut task = task();
        task.secrets.insert("GITHUB_TOKEN".into(), "unused".into());
        assert_eq!(admit(&task, SHA), Ok(()));
        task.context = json!({"github": {"repository": {"full_name": REPO},
            "headSha": SHA, "ref": REF, "eventName": "push"}});
        task.workflow_payload = STANDARD.encode(gzip(
            b"jobs:
    canary:
        runs-on: [terraphim-fc-canary]
        steps:
            - run: 'bash kg-step build'
            - run: |-
                bash kg-step test
",
        ));
        assert_eq!(admit(&task, SHA), Ok(()));
    }

    #[test]
    fn requires_explicit_unambiguous_identity_and_operator_pin() {
        for key in ["repository", "ref", "event_name", "sha"] {
            let mut task = task();
            task.context.as_object_mut().unwrap().remove(key);
            assert!(admit(&task, SHA).is_err());
            task.context[key] = json!("other");
            assert!(admit(&task, SHA).is_err());
        }
        for pin in ["", "abcd", &"z".repeat(40), &"a".repeat(41)] {
            let mut task = task();
            task.context["sha"] = json!(pin);
            assert!(admit(&task, pin).is_err());
        }
        assert!(admit(&task(), &"a".repeat(40)).is_err());
        let mut task = task();
        task.context["github"] = json!({"repository": "fork/terraphim-kg-agents"});
        assert!(admit(&task, SHA).is_err());
    }

    #[test]
    fn rejects_other_jobs_labels_actions_and_commands() {
        for yaml in [
            SOURCE.replace("  canary:", "  other:"),
            format!("{SOURCE}  other: {{}}"),
            format!("{SOURCE}  canary: {{}}"),
            SOURCE.replace("terraphim-fc-canary", "[terraphim-fc-canary, other]"),
            SOURCE.replace("kg-step build", "kg-step test"),
            SOURCE.replace("kg-step test", "kg-step test; echo extra"),
            SOURCE.replace("kg-step test", "kg-step ${{ inputs.phase }}"),
            format!("{SOURCE}      - uses: actions/checkout@v4"),
            format!("{SOURCE}      - run: echo extra"),
        ] {
            let mut task = task();
            task.workflow_payload = STANDARD.encode(yaml);
            assert!(admit(&task, SHA).is_err());
        }
    }

    const WORKSPACE: &str = "name: native-ci
on:
  push:
    branches: [task/kg-workspace-ci]
  workflow_dispatch:
jobs:
  build:
    runs-on: terraphim-fc-workspace
    timeout-minutes: 15
    steps:
      - run: cargo fmt --all -- --check
      - run: cargo clippy --workspace --all-targets -- -D warnings
      - run: cargo build --workspace
      - run: cargo test --workspace --lib --no-fail-fast
";

    const SHADOW_SHA: &str = "abcdef0123456789abcdef0123456789abcdef01";

    fn shadow_source() -> String {
        let (_, steps) = WORKSPACE.split_once("  build:\n").unwrap();
        format!("name: kg-fc-shadow\non:\n  workflow_dispatch:\njobs:\n  shadow:\n{steps}")
    }

    fn shadow_task() -> Task {
        Task {
            context: json!({"repository": REPO, "ref": SHADOW_REF, "sha": SHADOW_SHA,
                "event_name": "workflow_dispatch"}),
            workflow_payload: STANDARD.encode(shadow_source()),
            ..task()
        }
    }

    #[test]
    fn shadow_returns_only_the_selected_operator_pin() {
        let mut t = shadow_task();
        assert_eq!(workspace_pin(&t, SHA, Some(SHADOW_SHA)), Ok(SHADOW_SHA));
        assert!(admit_workspace(&t, SHADOW_SHA).is_err());
        assert!(workspace_pin(&t, SHA, None).is_err());
        assert!(workspace_pin(&t, SHA, Some(SHA)).is_err());
        t.context = json!({"github": {"repository": {"full_name": REPO}, "ref": SHADOW_REF,
            "headSha": SHADOW_SHA.to_uppercase(), "eventName": "workflow_dispatch"}});
        let normalized = shadow_source()
            .replace("name: kg-fc-shadow\non:\n  workflow_dispatch:\n", "")
            .replace(WORKSPACE_LABEL, &format!("[{WORKSPACE_LABEL}]"))
            .replace("timeout-minutes: 15", "timeout-minutes: '15'");
        t.workflow_payload = STANDARD.encode(gzip(normalized.as_bytes()));
        assert_eq!(workspace_pin(&t, SHA, Some(SHADOW_SHA)), Ok(SHADOW_SHA));
        t.context["event_name"] = json!("push");
        assert!(workspace_pin(&t, SHA, Some(SHADOW_SHA)).is_err());
    }

    #[test]
    fn shadow_rejects_crossed_or_modified_policies() {
        for (field, value) in [
            ("event_name", "push"),
            ("ref", WORKSPACE_REF),
            ("sha", SHA),
            ("repository", "fork/terraphim-kg-agents"),
        ] {
            let mut t = shadow_task();
            t.context[field] = json!(value);
            assert!(workspace_pin(&t, SHA, Some(SHADOW_SHA)).is_err());
        }
        let mut t = shadow_task();
        let source = shadow_source();
        for yaml in [
            WORKSPACE.to_owned(),
            source.replace("kg-fc-shadow", "native-ci"),
            source.replace("workflow_dispatch:", "workflow_dispatch:\n  push:"),
            source.replace("  shadow:", "  build:"),
            source.replace("  shadow:", "  build: {}\n  shadow:"),
            source.replace(WORKSPACE_LABEL, "terraphim-native"),
            source.replace("timeout-minutes: 15", "timeout-minutes: 16"),
            source.replace("cargo build --workspace", "cargo build"),
            source.replace("- run:", "- uses: other\n        run:"),
        ] {
            t.workflow_payload = STANDARD.encode(yaml);
            assert!(workspace_pin(&t, SHA, Some(SHADOW_SHA)).is_err());
        }
        let mut t = shadow_task();
        t.context["sha"] = json!("invalid");
        assert!(workspace_pin(&t, SHA, Some("invalid")).is_err());
        t.context["sha"] = json!(SHADOW_SHA);
        t.id = 0;
        assert!(workspace_pin(&t, SHA, Some(SHADOW_SHA)).is_err());
    }

    #[test]
    fn workspace_accepts_source_and_normalized_dispatch() {
        let mut t = task();
        t.context["ref"] = json!(WORKSPACE_REF);
        t.workflow_payload = STANDARD.encode(WORKSPACE);
        assert_eq!(admit_workspace(&t, SHA), Ok(()));
        assert_eq!(workspace_pin(&t, SHA, None), Ok(SHA));
        assert_eq!(workspace_pin(&t, SHA, Some(SHADOW_SHA)), Ok(SHA));
        assert!(admit(&t, SHA).is_err());
        t.context = json!({"github": {"repository": {"full_name": REPO}, "ref": WORKSPACE_REF,
            "headSha": SHA.to_uppercase(), "eventName": "workflow_dispatch"}});
        let normalized = format!("jobs:{}", WORKSPACE.split_once("jobs:").unwrap().1)
            .replace(WORKSPACE_LABEL, &format!("[{WORKSPACE_LABEL}]"))
            .replace("    timeout-minutes: 15\n", "")
            .replace(
                "run: cargo build --workspace",
                "name: Build\n        run: |-\n          cargo build --workspace",
            );
        t.workflow_payload = STANDARD.encode(gzip(normalized.as_bytes()));
        assert_eq!(admit_workspace(&t, SHA), Ok(()));
        assert_eq!(workspace_pin(&t, SHA, Some(SHADOW_SHA)), Ok(SHA));
        t.workflow_payload = STANDARD.encode(shadow_source());
        assert!(workspace_pin(&t, SHA, Some(SHADOW_SHA)).is_err());
        t.workflow_payload = STANDARD.encode(gzip(normalized.as_bytes()));
        t.context["event_name"] = json!("push");
        assert!(admit_workspace(&t, SHA).is_err());
    }

    #[test]
    fn workspace_rejects_unpinned_or_modified_execution() {
        let mut t = task();
        t.workflow_payload = STANDARD.encode(WORKSPACE);
        assert!(admit_workspace(&t, SHA).is_err());
        t.context["ref"] = json!(WORKSPACE_REF);
        assert!(admit_workspace(&t, &"f".repeat(40)).is_err());
        for yaml in [
            WORKSPACE.replace(WORKSPACE_LABEL, "[terraphim-fc-workspace, other]"),
            WORKSPACE.replace("  build:", "  other: {}\n  build:"),
            WORKSPACE.replace("jobs:", "env: {RUSTFLAGS: other}\njobs:"),
            WORKSPACE.replace("    steps:", "    if: false\n    steps:"),
            WORKSPACE.replace("timeout-minutes: 15", "timeout-minutes: 1"),
            WORKSPACE.replace("- run:", "- shell: other\n        run:"),
            WORKSPACE.replace("- run:", "- uses: extra\n        run:"),
            WORKSPACE.replace("cargo build --workspace", "cargo test --workspace"),
            format!("{WORKSPACE}      - run: extra"),
        ] {
            t.workflow_payload = STANDARD.encode(yaml);
            assert!(admit_workspace(&t, SHA).is_err());
        }
    }

    #[test]
    fn rejects_malformed_or_oversize_payloads() {
        let at_limit = format!("{SOURCE}#{}", "x".repeat(LIMIT - SOURCE.len() - 1));
        let oversized = format!("{at_limit}x");
        for payload in [
            STANDARD.encode(&at_limit),
            STANDARD.encode(gzip(at_limit.as_bytes())),
        ] {
            let mut task = task();
            task.workflow_payload = payload;
            assert_eq!(admit(&task, SHA), Ok(()));
        }
        for payload in [
            "not base64".into(),
            STANDARD.encode("jobs: ["),
            STANDARD.encode("{}"),
            STANDARD.encode(vec![0xff; LIMIT + 3]),
            STANDARD.encode([0x1f, 0x8b]),
            STANDARD.encode(oversized.as_bytes()),
            STANDARD.encode(gzip(oversized.as_bytes())),
            STANDARD.encode([gzip(SOURCE.as_bytes()), gzip(b"other")].concat()),
        ] {
            let mut task = task();
            task.workflow_payload = payload;
            assert!(admit(&task, SHA).is_err());
        }
    }
}
