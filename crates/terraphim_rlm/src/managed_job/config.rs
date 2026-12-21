//! Strict local route and protected remote installation configuration.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

use super::protocol::{OutputDeclaration, WORKER_JOB_SPEC_CONTRACT};
use crate::error::{RlmError, RlmResult};

pub const LOCAL_CONFIG_CONTRACT: &str = "terraphim.rlm.managed-client-config/1";
pub const REMOTE_CONFIG_CONTRACT: &str = "terraphim.rlm.managed-worker-config/1";
/// The supervisor owns reclamation of each per-run managed scratch root.
pub const MANAGED_SCRATCH_CLEANUP_OWNER: &str = "supervisor";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum Authentication {
    IdentityFile {
        identity_file: PathBuf,
    },
    Agent {
        public_identity_file: PathBuf,
        identity_agent: PathBuf,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalManagedConfig {
    pub contract: String,
    pub executor_id: String,
    pub ssh_binary: PathBuf,
    pub ssh_binary_sha256: String,
    pub destination: String,
    pub port: u16,
    pub user: String,
    pub known_hosts: PathBuf,
    pub known_hosts_sha256: String,
    pub authentication: Authentication,
    pub remote_endpoint: PathBuf,
    pub remote_config: PathBuf,
    pub expected_hostname: String,
    pub expected_user: String,
    pub expected_uid: u32,
    pub expected_worker_id: String,
    pub expected_endpoint_revision: String,
    pub expected_endpoint_sha256: String,
    pub expected_remote_config_sha256: String,
    pub expected_worker_revision: String,
    pub expected_worker_sha256: String,
    pub operation_timeout_ms: u64,
    pub max_response_bytes: u64,
}

impl LocalManagedConfig {
    /// Load and validate a protected local managed-client configuration.
    pub fn load(path: &Path) -> RlmResult<Self> {
        verify_protected_file(path, None, false)?;
        let bytes = fs::read(path).map_err(io_error)?;
        let config: Self = serde_json::from_slice(&bytes)
            .map_err(|e| managed(format!("invalid local config: {e}")))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> RlmResult<()> {
        if self.contract != LOCAL_CONFIG_CONTRACT {
            return Err(managed("unsupported local config contract"));
        }
        validate_token(&self.executor_id, "executor_id")?;
        validate_token(&self.destination, "destination")?;
        validate_token(&self.user, "user")?;
        validate_token(&self.expected_hostname, "expected hostname")?;
        validate_token(&self.expected_user, "expected user")?;
        validate_token(&self.expected_worker_id, "expected worker id")?;
        for (value, label) in [
            (
                &self.expected_endpoint_revision,
                "expected endpoint revision",
            ),
            (&self.expected_endpoint_sha256, "expected endpoint digest"),
            (
                &self.expected_remote_config_sha256,
                "expected remote config digest",
            ),
            (&self.expected_worker_revision, "expected worker revision"),
            (&self.expected_worker_sha256, "expected worker digest"),
        ] {
            validate_token(value, label)?;
        }
        if self.port == 0 || self.operation_timeout_ms == 0 || self.max_response_bytes == 0 {
            return Err(managed(
                "port, timeout, and response bound must be non-zero",
            ));
        }
        validate_remote_path(&self.remote_endpoint)?;
        validate_remote_path(&self.remote_config)?;
        verify_protected_file(&self.ssh_binary, Some(&self.ssh_binary_sha256), true)?;
        verify_protected_file(&self.known_hosts, Some(&self.known_hosts_sha256), false)?;
        match &self.authentication {
            Authentication::IdentityFile { identity_file } => {
                verify_protected_file(identity_file, None, false)?;
            }
            Authentication::Agent {
                public_identity_file,
                identity_agent,
            } => {
                verify_protected_file(public_identity_file, None, false)?;
                if !identity_agent.is_absolute() {
                    return Err(managed("identity agent path must be absolute"));
                }
                let meta = fs::metadata(identity_agent).map_err(io_error)?;
                if !meta.file_type().is_socket() {
                    return Err(managed("identity agent must be a Unix socket"));
                }
            }
        }
        Ok(())
    }

    /// Build the complete closed SSH argv. No caller-supplied argument enters it.
    pub fn ssh_argv(&self, operation: &str) -> RlmResult<Vec<String>> {
        self.validate()?;
        if !matches!(
            operation,
            "identity" | "submit" | "status" | "cancel" | "collect"
        ) {
            return Err(managed("unsupported managed operation"));
        }
        let identity = match &self.authentication {
            Authentication::IdentityFile { identity_file } => identity_file,
            Authentication::Agent {
                public_identity_file,
                ..
            } => public_identity_file,
        };
        let agent = match &self.authentication {
            Authentication::IdentityFile { .. } => "none".to_string(),
            Authentication::Agent { identity_agent, .. } => identity_agent.display().to_string(),
        };
        let mut argv = vec![
            "-F".into(),
            "none".into(),
            "-o".into(),
            "BatchMode=yes".into(),
            "-o".into(),
            "StrictHostKeyChecking=yes".into(),
            "-o".into(),
            format!("UserKnownHostsFile={}", self.known_hosts.display()),
            "-o".into(),
            "GlobalKnownHostsFile=/dev/null".into(),
            "-o".into(),
            "KnownHostsCommand=none".into(),
            "-o".into(),
            "CheckHostIP=yes".into(),
            "-o".into(),
            "IdentitiesOnly=yes".into(),
            "-i".into(),
            identity.display().to_string(),
            "-o".into(),
            format!("IdentityAgent={agent}"),
            "-o".into(),
            "ClearAllForwardings=yes".into(),
            "-o".into(),
            "ForwardAgent=no".into(),
            "-o".into(),
            "ForwardX11=no".into(),
            "-o".into(),
            "ForwardX11Trusted=no".into(),
            "-o".into(),
            "PermitLocalCommand=no".into(),
            "-o".into(),
            "ProxyCommand=none".into(),
            "-o".into(),
            "ProxyJump=none".into(),
            "-o".into(),
            "ControlMaster=no".into(),
            "-o".into(),
            "ControlPath=none".into(),
            "-o".into(),
            "ControlPersist=no".into(),
            "-o".into(),
            "SendEnv=-*".into(),
            "-o".into(),
            "RequestTTY=no".into(),
            "-o".into(),
            "Tunnel=no".into(),
            "-p".into(),
            self.port.to_string(),
            "-l".into(),
            self.user.clone(),
            self.destination.clone(),
        ];
        argv.push(format!(
            "exec {} --config {} {}",
            self.remote_endpoint.display(),
            self.remote_config.display(),
            operation
        ));
        Ok(argv)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualifiedFile {
    pub path: PathBuf,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowedJob {
    pub job_id: String,
    #[serde(default)]
    pub permitted_data: BTreeMap<String, Vec<String>>,
    pub outputs: Vec<OutputDeclaration>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteManagedConfig {
    pub contract: String,
    pub worker_id: String,
    pub executor_id: String,
    pub runs_root: PathBuf,
    pub source_root: PathBuf,
    pub scratch_root: PathBuf,
    pub evidence_root: PathBuf,
    pub endpoint: PathBuf,
    pub endpoint_revision: String,
    pub endpoint_sha256: String,
    pub worker: PathBuf,
    pub worker_contract: String,
    pub worker_revision: String,
    pub worker_sha256: String,
    pub cargo_home: PathBuf,
    pub home: PathBuf,
    pub toolchain_dir: PathBuf,
    pub cargo: QualifiedFile,
    pub rustc: QualifiedFile,
    pub rustdoc: QualifiedFile,
    pub scratch_cleanup_owner: String,
    pub qualified_login_shell: QualifiedFile,
    #[serde(default)]
    pub qualified_startup_files: Vec<QualifiedFile>,
    pub allowed_jobs: BTreeMap<String, AllowedJob>,
    pub cancellation_grace_ms: u64,
    pub max_source_bytes: u64,
    pub max_artifact_bytes: u64,
}

impl RemoteManagedConfig {
    pub fn load(path: &Path) -> RlmResult<(Self, String)> {
        verify_protected_file(path, None, false)?;
        let bytes = fs::read(path).map_err(io_error)?;
        let digest = sha256_file_bytes(&bytes);
        let config: Self = serde_json::from_slice(&bytes)
            .map_err(|e| managed(format!("invalid remote config: {e}")))?;
        config.validate()?;
        Ok((config, digest))
    }

    pub fn validate(&self) -> RlmResult<()> {
        if self.contract != REMOTE_CONFIG_CONTRACT {
            return Err(managed("unsupported remote config contract"));
        }
        for path in [
            &self.runs_root,
            &self.source_root,
            &self.scratch_root,
            &self.evidence_root,
        ] {
            validate_absolute_path(path)?;
        }
        for path in [&self.cargo_home, &self.home, &self.toolchain_dir] {
            verify_protected_directory(path)?;
        }
        validate_remote_path(&self.endpoint)?;
        validate_remote_path(&self.worker)?;
        verify_protected_file(&self.endpoint, Some(&self.endpoint_sha256), true)?;
        verify_protected_file(&self.worker, Some(&self.worker_sha256), true)?;
        for tool in [&self.cargo, &self.rustc, &self.rustdoc] {
            verify_protected_file(&tool.path, Some(&tool.sha256), true)?;
            let expected_bin = self.toolchain_dir.join("bin");
            if tool.path.parent() != Some(expected_bin.as_path()) {
                return Err(managed("protected tool is outside toolchain bin"));
            }
        }
        if self.scratch_cleanup_owner != MANAGED_SCRATCH_CLEANUP_OWNER {
            return Err(managed("unsupported managed scratch cleanup owner"));
        }
        verify_protected_file(
            &self.qualified_login_shell.path,
            Some(&self.qualified_login_shell.sha256),
            true,
        )?;
        for startup in &self.qualified_startup_files {
            verify_protected_file(&startup.path, Some(&startup.sha256), false)?;
        }
        if self.worker_contract != WORKER_JOB_SPEC_CONTRACT {
            return Err(managed("unsupported worker contract"));
        }
        if self.cancellation_grace_ms == 0
            || self.max_source_bytes == 0
            || self.max_artifact_bytes == 0
        {
            return Err(managed("remote bounds must be non-zero"));
        }
        for (id, job) in &self.allowed_jobs {
            validate_token(id, "job id")?;
            if id != &job.job_id {
                return Err(managed("allowed-job key mismatch"));
            }
            let mut names = BTreeSet::new();
            let mut paths = BTreeSet::new();
            for output in &job.outputs {
                validate_relative_path(Path::new(&output.relative_path))?;
                if output.max_bytes == 0 || output.max_bytes > self.max_artifact_bytes {
                    return Err(managed("invalid per-output byte limit"));
                }
                if !names.insert(&output.name) {
                    return Err(managed("duplicate output name"));
                }
                if !paths.insert(&output.relative_path) {
                    return Err(managed("duplicate output relative path"));
                }
                let first = Path::new(&output.relative_path)
                    .components()
                    .next()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned());
                if SUPERVISOR_EVIDENCE_NAMES.contains(&output.name.as_str())
                    || first
                        .as_deref()
                        .is_some_and(|f| SUPERVISOR_EVIDENCE_NAMES.contains(&f))
                {
                    return Err(managed(
                        "output collides with a supervisor-owned evidence file",
                    ));
                }
            }
            // One output may not need another output's path to be a directory.
            for a in &paths {
                for b in &paths {
                    if a != b && Path::new(b.as_str()).starts_with(Path::new(a.as_str())) {
                        return Err(managed("nested output path"));
                    }
                }
            }
        }
        Ok(())
    }
}

pub fn validate_token(value: &str, label: &str) -> RlmResult<()> {
    if value.is_empty()
        || value.starts_with('-')
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
    {
        return Err(managed(format!("invalid {label}")));
    }
    Ok(())
}

/// Validate an identity that is used as exactly one filesystem component.
pub fn validate_run_id(value: &str) -> RlmResult<()> {
    if value.is_empty()
        || value.len() > 128
        || value.starts_with('-')
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(managed("invalid run_id"));
    }
    Ok(())
}

pub fn validate_remote_path(path: &Path) -> RlmResult<()> {
    validate_absolute_path(path)?;
    let text = path.to_str().ok_or_else(|| managed("path is not UTF-8"))?;
    validate_token(text, "remote path")
}

pub fn validate_absolute_path(path: &Path) -> RlmResult<()> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(managed(
            "path must be absolute and contain no parent traversal",
        ));
    }
    Ok(())
}

/// Files the supervisor writes into every evidence stage; no declared output may use them.
pub const SUPERVISOR_EVIDENCE_NAMES: [&str; 5] = [
    "stdout.log",
    "stderr.log",
    "manifest.json",
    "completion.json",
    "terminal.json",
];

impl AllowedJob {
    /// The one admission rule for a job specification, applied at submit and again before
    /// spawn: outputs must equal the protected declarations, and every supplied data item
    /// must be a permitted key with a permitted value. Permitted keys a request does not
    /// supply are optional.
    pub fn admits(
        &self,
        outputs: &[super::protocol::OutputDeclaration],
        data: &BTreeMap<String, String>,
    ) -> Result<(), &'static str> {
        if self.outputs.as_slice() != outputs {
            return Err("output declarations differ from protected config");
        }
        for (key, value) in data {
            let values = self
                .permitted_data
                .get(key)
                .ok_or("job data key not allowed")?;
            if !values.iter().any(|v| v == value) {
                return Err("job data value not allowed");
            }
        }
        Ok(())
    }
}

pub fn validate_relative_path(path: &Path) -> RlmResult<()> {
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(managed("unsafe relative path"));
    }
    Ok(())
}

fn verify_protected_directory(path: &Path) -> RlmResult<()> {
    validate_absolute_path(path)?;
    let metadata = fs::symlink_metadata(path).map_err(io_error)?;
    let uid = unsafe { libc::geteuid() };
    if !metadata.file_type().is_dir()
        || metadata.mode() & 0o022 != 0
        || (metadata.uid() != 0 && metadata.uid() != uid)
    {
        return Err(managed("protected directory has unsafe identity"));
    }
    let canonical = fs::canonicalize(path).map_err(io_error)?;
    if canonical != path {
        return Err(managed(
            "protected directory must be canonical and non-symlink",
        ));
    }
    Ok(())
}

pub fn verify_protected_file(
    path: &Path,
    expected_sha256: Option<&str>,
    executable: bool,
) -> RlmResult<()> {
    validate_absolute_path(path)?;
    let meta = fs::symlink_metadata(path).map_err(io_error)?;
    if !meta.file_type().is_file() {
        return Err(managed("protected path is not a regular file"));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(managed("protected file is group/world writable"));
    }
    if executable && meta.mode() & 0o111 == 0 {
        return Err(managed("protected executable is not executable"));
    }
    // Permit root or the invoking account to own test installations.
    let uid = unsafe { libc::geteuid() };
    if meta.uid() != 0 && meta.uid() != uid {
        return Err(managed("protected file has unexpected owner"));
    }
    if let Some(expected) = expected_sha256 {
        let observed = sha256_file(path)?;
        if observed != expected {
            return Err(RlmError::ManagedDigestMismatch {
                expected: expected.into(),
                observed,
            });
        }
    }
    Ok(())
}

pub fn sha256_file(path: &Path) -> RlmResult<String> {
    fs::read(path)
        .map(|b| sha256_file_bytes(&b))
        .map_err(io_error)
}

fn sha256_file_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn managed(message: impl Into<String>) -> RlmError {
    RlmError::ManagedProtocol {
        message: message.into(),
    }
}
fn io_error(error: std::io::Error) -> RlmError {
    RlmError::ManagedProtocol {
        message: error.to_string(),
    }
}
