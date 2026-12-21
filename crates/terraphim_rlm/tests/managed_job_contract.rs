#![cfg(feature = "managed-remote")]

use std::collections::BTreeMap;
use terraphim_rlm::managed_job::{
    BindingInput, CONTRACT, OutputDeclaration, WORKER_JOB_SPEC_CONTRACT, WorkerJobSpec,
};

fn spec(binding_sha256: &str) -> WorkerJobSpec {
    WorkerJobSpec {
        contract: WORKER_JOB_SPEC_CONTRACT.into(),
        job_id: "cargo-test".into(),
        data: BTreeMap::from([
            ("package".into(), "terraphim_rlm".into()),
            ("profile".into(), "test".into()),
        ]),
        outputs: vec![OutputDeclaration {
            name: "report".into(),
            relative_path: "reports/result.json".into(),
            required_on_success: true,
            max_bytes: 65_536,
        }],
        binding_sha256: binding_sha256.into(),
    }
}

fn binding(job_spec_sha256: String) -> BindingInput {
    BindingInput {
        contract: CONTRACT.into(),
        acora_session_id: "session-01".into(),
        request_key: "request-01".into(),
        run_id: "01JTEST0000000000000000000".into(),
        executor_id: "worker-a".into(),
        host_identity_sha256: "11".repeat(32),
        endpoint_revision: "rev-endpoint".into(),
        endpoint_sha256: "22".repeat(32),
        remote_config_sha256: "33".repeat(32),
        worker_contract: WORKER_JOB_SPEC_CONTRACT.into(),
        worker_revision: "rev-worker".into(),
        worker_sha256: "44".repeat(32),
        source_revision: "rev-source".into(),
        source_bytes: 4096,
        source_sha256: "55".repeat(32),
        job_spec_sha256,
        cancellation_grace_ms: 2_000,
        artifact_bytes_limit: 1_048_576,
    }
}

#[test]
fn job_spec_and_binding_digests_are_computable_stable_and_acyclic() {
    let unbound = spec("");
    let job_digest = unbound.canonical_sha256();
    assert_eq!(job_digest, unbound.canonical_sha256());
    assert_eq!(
        job_digest,
        "0b99e76ccd3757be919a7bcaf146d55f5606f5adf24963b2d2ca8fc815bd1f69"
    );

    let input = binding(job_digest.clone());
    let binding_digest = input.canonical_sha256();
    assert_eq!(binding_digest, input.canonical_sha256());
    assert_eq!(
        binding_digest,
        "1ec540bbe5f18bcdf4f2acd9917d66f2c0dc09dcb01c608dde3e6c874b4f2bfb"
    );

    let bound = spec(&binding_digest);
    assert_eq!(bound.canonical_sha256(), job_digest);
    assert_ne!(binding(job_digest + "x").canonical_sha256(), binding_digest);
}
