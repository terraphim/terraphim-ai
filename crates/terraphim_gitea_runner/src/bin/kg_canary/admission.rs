//! Validate a live SingleWorkflow assignment. No task data goes into the execution plan.
use std::io::Read;

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::bufread::GzDecoder;
use serde_json::Value;
use terraphim_gitea_runner::types::Task;

const REPO: &str = "terraphim/terraphim-kg-agents";
const REF: &str = "refs/heads/task/kg-firecracker-smoke";
const LIMIT: usize = 64 * 1024;
const COMMANDS: [&str; 2] = ["bash kg-step build", "bash kg-step test"];

/// Check the operator's commit pin and the assignment from the authenticated runner service.
/// Return only static diagnostics: context and payload may contain credentials.
pub fn admit(task: &Task, sha: &str) -> Result<(), &'static str> {
    if task.id <= 0 || sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid task id or operator pin");
    }
    if !matches_context(&task.context, sha) {
        return Err("unexpected canary push context");
    }
    let yaml = unpack_workflow(&task.workflow_payload)?;
    check_workflow(&yaml)
}

fn matches_context(context: &Value, sha: &str) -> bool {
    // Require every supplied alias to agree. In particular, never default a missing
    // event name to push; Gitea's `event` object is just the webhook payload.
    let (mut repo, mut branch, mut commit, mut push) = (false, false, false, false);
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
                "ref" => (&mut branch, value == REF),
                "sha" | "head_sha" | "headSha" => (
                    &mut commit,
                    value.as_str().is_some_and(|s| s.eq_ignore_ascii_case(sha)),
                ),
                "event" if value.is_object() => continue,
                "event_name" | "eventName" | "event" => (&mut push, value == "push"),
                _ => continue,
            };
            if !matches {
                return false;
            }
            *seen = true;
        }
    }
    repo && branch && commit && push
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
