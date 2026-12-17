//! Admission for the single loopback KG fixture, not a general workflow policy.
use crate::config::{VmMode, kg_fcctl_endpoint, kg_labels, kg_loopback_endpoint};
use crate::types::Task;
use crate::{Result, RunnerError};
use base64::{Engine, engine::general_purpose::STANDARD};

// The base parser drops unsupported fields and `uses:` steps. Match the raw
// fixture before invoking it; a matching compiled command list is not sufficient.
const WORKFLOW: &str = concat!(
    "name: KG\njobs:\n  canary:\n    runs-on: terraphim-fc-canary\n    steps:\n",
    "      - name: Step 1\n        run: bash kg-step build\n",
    "      - name: Step 2\n        run: bash kg-step test\n",
);

pub(crate) fn admit(
    task: &Task,
    labels: &[String],
    mode: VmMode,
    vm_type: &str,
    gitea: &str,
    fcctl: &str,
) -> Result<()> {
    if mode != VmMode::Firecracker
        || vm_type != "kg-canary"
        || !kg_labels(labels)
        || !kg_loopback_endpoint(gitea)
        || !kg_fcctl_endpoint(fcctl)
        || gitea == fcctl
        || task.id <= 0
        || !task.vars.is_empty()
        || !task.secrets.is_empty()
        || task.needs != serde_json::json!({})
        || task.context
            != serde_json::json!({"github": {"repository": "terraphim/terraphim-kg-agents"}})
        || task.workflow_payload != STANDARD.encode(WORKFLOW)
    {
        return Err(RunnerError::PolicyRejected(
            "not the isolated KG checkpoint fixture".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn task() -> Task {
        Task {
            id: 1,
            context: serde_json::json!({"github": {"repository": "terraphim/terraphim-kg-agents"}}),
            needs: serde_json::json!({}),
            workflow_payload: STANDARD.encode(WORKFLOW),
            ..Default::default()
        }
    }
    fn gate(task: &Task, mode: VmMode) -> bool {
        admit(
            task,
            &["terraphim-fc-canary".into()],
            mode,
            "kg-canary",
            "http://127.0.0.1:9000/gitea",
            "http://127.0.0.1:9001",
        )
        .is_ok()
    }
    #[test]
    fn exact_fixture_only() {
        let fixture = task();
        assert!(gate(&fixture, VmMode::Firecracker));
        assert!(!gate(&fixture, VmMode::Host));
        let parsed = crate::workflow_payload::compile_task(&fixture).unwrap();
        assert_eq!(
            parsed
                .steps
                .iter()
                .map(|s| s.command.as_str())
                .collect::<Vec<_>>(),
            ["bash kg-step build", "bash kg-step test"]
        );
        for yaml in [
            format!("{WORKFLOW}      - uses: actions/checkout@v4\n"),
            WORKFLOW.replace("bash kg-step test", "bash kg-step inject"),
        ] {
            assert!(!gate(
                &Task {
                    workflow_payload: STANDARD.encode(yaml),
                    ..task()
                },
                VmMode::Firecracker
            ));
        }
    }
    #[test]
    fn rejects_untrusted_context_or_inputs() {
        for context in [
            serde_json::json!({"github":{"repository":"other/terraphim-kg-agents"}}),
            serde_json::json!({"github":{"repository":"terraphim/terraphim-kg-agents", "sha":"abc"}}),
            serde_json::json!({"github":{"repository":"terraphim/terraphim-kg-agents"},"token":"unused"}),
        ] {
            assert!(!gate(&Task { context, ..task() }, VmMode::Firecracker));
        }
        let mut fixture = task();
        fixture.secrets.insert("x".into(), "unused".into());
        assert!(!gate(&fixture, VmMode::Firecracker));
        fixture.secrets.clear();
        fixture.vars.insert("x".into(), "unused".into());
        assert!(!gate(&fixture, VmMode::Firecracker));
    }
}
